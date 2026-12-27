//! The dropped `--no-build`, and the built-here and nothing-back records.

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
use crate::no_build::{self, NothingBack, Unfound, Worktree};
use crate::remote::{RemoteOutcome, git, hold_records};
use crate::worktree_record;

use super::report::dropped_line;
use super::{KeyTake, Run, Untaken, unicode_words};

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
         (a passing local build of the project clears the record) and run it again"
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
    /// nothing back: it writes the record when none stands, and never rewrites or clears one. A dotnet build ([`dotnet_builds`])
    /// that passed with its outputs brought back ([`brought_everything_back`]) clears the record, as a passing build here
    /// of its words would ([`Run::clear_nothing_back`]); any other dotnet build writes it, an unknown counting as not
    /// brought back. The record names the builder and the configuration, framework and runtime the words set
    /// ([`build_settings`]), but for the configuration only when the record it replaces names the same one, compared
    /// ignoring letter case with one naming none differing from one naming a value: a record holds the last build's
    /// alone, so a build here of another configuration must not leave a standing record that a later `--no-build` run
    /// of the older configuration would keep its word by. One that cannot be written, or whose presence cannot be read,
    /// is said. The command's
    /// `words`, `None` when one is not valid Unicode ([`unicode_words`]), are the caller's, so one reading of them serves
    /// this record and the stale line.
    pub(super) fn leave_nothing_back(&self, remote: &RemoteRun, outcome: &RemoteOutcome, words: Option<&[String]>, console: &mut Console) {
        let Some(words) = words else {
            return;
        };
        let step = nothing_back_step(outcome, words);
        match step {
            NothingBackStep::Leave => return,
            NothingBackStep::Clear => return self.clear_nothing_back(HereWords::routed(remote, words.to_vec()), console),
            NothingBackStep::Write | NothingBackStep::WriteUnlessStanding => {}
        }
        // The worktree's record, whichever of its work folders the run ran in, read and written under its records lock.
        let base = self.base_key(remote);
        let _records = match hold_records(&self.root.root, base) {
            Ok(held) => held,
            Err(line) => return console.err(&line),
        };
        let path = v1::nothing_back_path(&self.root.path, base);
        if step == NothingBackStep::WriteUnlessStanding && record_stands(&path, console) {
            return;
        }
        write_nothing_back(&path, &remote.builder.alias, words, console);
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
    /// ([`without_no_build`]) when the worktree has a nothing-back record or a project without
    /// `obj\project.assets.json` ([`Run::no_build_reason`]), else the words as given. `root` is asked once the words have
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
    /// when the worktree's built-here record says the last build of what the words build ran here under their settings
    /// ([`no_build::last_build_ran_here`], the rule a routed run is kept here by); else dropped when the worktree has a
    /// nothing-back record that does not list the project the words name as built here
    /// ([`no_build::named_project_key`]) under the configuration, framework and runtime the words set
    /// ([`BuildSettings::same_as`]), or a project it builds has no `obj\project.assets.json`
    /// ([`Run::without_assets`]), asked only without such a record ([`no_build::drop_reason`]). A record that names a
    /// configuration other than the one the words set (compared as the send veto compares them, ignoring letter case) is
    /// set aside as no record: it says nothing of this build, so the obj check decides. A record naming no configuration
    /// stands for every run, and words setting no `-c` keep the old rule, dropped by any record that stands. A record
    /// that cannot be read counts as there, said.
    fn no_build_reason(&self, root: &str, words: &[String], console: &mut impl Say) -> Option<String> {
        if no_build::last_build_ran_here(&self.root.path, root, words).is_some() {
            return None;
        }
        let path = v1::nothing_back_path(&self.root.path, &work_folder_key(root));
        let record = no_build::read_record(&path).unwrap_or_else(|error| {
            console.say(&format!("gate: cannot read {}: {error}", path.display()));
            Some(NothingBack {
                host: None,
                settings: BuildSettings::default(),
                built: Vec::new(),
            })
        });
        let settings = build_settings(words);
        let record = record.filter(|record| {
            let built = no_build::named_project_key(words, Path::new(root)).is_some_and(|key| record.built.contains(&key));
            let same_settings = built && record.settings.same_as(&settings);
            let other_configuration = matches!(
                (&record.settings.configuration, &settings.configuration),
                (Some(left), Some(right)) if left.to_lowercase() != right.to_lowercase()
            );
            !(same_settings || other_configuration)
        });
        no_build::drop_reason(record, || self.without_assets(Path::new(root), words, console))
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
    fn worktree(&self, quiet_without_git: bool, console: &mut Console) -> Option<Worktree> {
        match no_build::worktree(git::limit(&self.request.test_seams)) {
            Ok(worktree) => worktree,
            Err(Unfound::NoGit(_)) if quiet_without_git => None,
            Err(error) => {
                console.err(&format!("gate: cannot find the command's git worktree: {}", error.text()));
                None
            }
        }
    }

    /// Updates the worktree's built-here and nothing-back records after a run here that passed, once its slot is
    /// released: a dotnet build in place writes the built-here entries of the projects it built
    /// ([`Run::built_here_entry`], [`Run::record_built_here`]); a dotnet build of the whole worktree clears the
    /// nothing-back record ([`Run::clear_nothing_back`]), and a build of one project adds that project to the record's
    /// `built` list ([`Run::record_change`], [`Run::add_project`]) when its built-here entry was written, under the locks
    /// that write took. A project that is not added is said. The record is cleared only while this gate holds the work
    /// folder's key and every later work folder's, to the end of the removal, so a routed run of the worktree in flight
    /// keeps it ([`Run::clear_after_build_here`]).
    pub(super) fn settle_nothing_back(&self, mut here: HereWords, console: &mut Console) {
        let settings = build_settings(&here.words);
        // The locks stay held until the add below, so no routed run empties the list between the entry's write and it.
        let recorded = self
            .built_here_entry(&mut here, console)
            .map(|(folder, projects)| self.record_built_here(&folder, &projects, &settings, console));
        match self.record_change(here, console) {
            Some(RecordChange::Clear {
                path,
                folder,
                settings: cleared,
            }) => self.clear_after_build_here(recorded.as_ref(), (&path, &folder), &cleared, console),
            Some(RecordChange::Add { path, folder, project }) => {
                if let Some((_, entry)) = &recorded
                    && let Err(line) = self.add_project(entry, (&path, &folder), &project, &settings)
                {
                    console.err(&line);
                }
            }
            None => {}
        }
    }

    /// Removes the nothing-back record at `path` of the work-folder key `folder` for a passing build of the whole worktree
    /// here under `settings`, only while this gate holds that key and every later work folder's, so that no routed run of
    /// the worktree can write the record before the removal is done. `recorded` holds the built-here entries' locks and
    /// what that write found: a routed run in flight then, or locks it could not take, keep the record. A build with no
    /// built-here entry takes the locks here. A kept record is said in the log.
    fn clear_after_build_here(
        &self,
        recorded: Option<&(Vec<OwnedMutexGuard>, EntryWrite)>,
        (path, folder): (&Path, &str),
        settings: &BuildSettings,
        console: &mut Console,
    ) {
        let mut _locks = None;
        let kept = match recorded {
            Some((_, EntryWrite::InFlight(_))) => Some(ROUTED_IN_FLIGHT.to_owned()),
            Some((_, EntryWrite::Unlocked(why))) => Some(why.clone()),
            Some((_, EntryWrite::Written | EntryWrite::Failed)) => None,
            None => match self.every_key_free(folder, console) {
                Ok(locks) => {
                    _locks = Some(locks);
                    None
                }
                Err((Untaken::Held(_), _)) => Some(ROUTED_IN_FLIGHT.to_owned()),
                Err((untaken, _)) => Some(untaken.why()),
            },
        };
        match kept {
            Some(why) => console.note(&format!("gate: nothing-back record kept: {why}")),
            None => remove_nothing_back(&self.root.root, (path, folder), settings, console),
        }
    }

    /// The lock of the work-folder key `folder`, taken with a brief retry ([`KeyTake::Brief`]), and those of every later
    /// work folder of the worktree ([`Run::later_lanes_free`]).
    ///
    /// # Errors
    ///
    /// Why a lock is not held, with that folder's key.
    fn every_key_free(&self, folder: &str, console: &mut Console) -> Result<Vec<OwnedMutexGuard>, (Untaken, String)> {
        let held = self
            .try_folder_key(folder, KeyTake::Brief, console)
            .map_err(|untaken| (untaken, folder.to_owned()))?;
        let mut locks = self.later_lanes_free(folder)?;
        locks.push(held);
        Ok(locks)
    }

    /// Adds the key `project` of a build here under `settings` to the nothing-back record at `path` of the work-folder key
    /// `folder` when `entry` says its built-here entry was written ([`no_build::add_built`]). One not written as a routed
    /// run was in flight adds nothing, which is a miss only for a record that would have taken the key
    /// ([`no_build::would_add`]); one whose write failed adds nothing, its own line said already.
    ///
    /// # Errors
    ///
    /// The line saying why the key was not added.
    fn add_project(&self, entry: &EntryWrite, (path, folder): (&Path, &str), project: &str, settings: &BuildSettings) -> Result<(), String> {
        let why = match entry {
            EntryWrite::Failed | EntryWrite::Unlocked(_) => return Ok(()),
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

    /// The work-folder key and the built-here entries ([`v1::built_here_path`]) a passing run here of `here`'s words
    /// writes: for an SDK dotnet build other than `msbuild` ([`sdk_build_target`]) that builds in place
    /// ([`builds_in_place`]), the keys of the projects inside the worktree it builds ([`no_build::built_projects`]).
    /// `here`'s worktree is looked up when it has none and the words may have an entry, git that cannot be found or
    /// started counting as none, unsaid, and kept for the nothing-back record's update. `None` for any other words.
    fn built_here_entry(&self, here: &mut HereWords, console: &mut Console) -> Option<(String, Vec<String>)> {
        let target = sdk_build_target(&here.words).filter(|_| builds_in_place(&here.words))?;
        if target == BuildTarget::Other && !no_build::names_project(&here.words) {
            return None;
        }
        if here.worktree.is_none() {
            here.worktree = self.worktree(true, console);
        }
        let worktree = here.worktree.as_ref()?;
        let (_, projects) = no_build::built_projects(&here.words, Path::new(&worktree.root))?;
        Some((work_folder_key(&worktree.root), projects))
    }

    /// Writes the entries of `projects` under `settings` into the built-here record of the work-folder key `folder`
    /// ([`no_build::record_built_here`]) and removes its outputs-from record ([`v1::outputs_from_path`]), since the PC's
    /// outputs no longer are what a builder last sent, both under the key lock a routed run of the worktree holds. The
    /// lock is taken with a brief retry ([`KeyTake::Brief`]), as a local write holds it for milliseconds: a lock still
    /// held after it writes no entry, saying so in the log, and is then taken once more with a wait bounded hard at the
    /// key-wait bound ([`KeyTake::Bounded`]), said in the log first, for the outputs-from record alone, which a routed
    /// run's pull writes under that lock. A lock not taken either way, for any reason, still removes the outputs-from
    /// record, without it, saying so in the log. A record trimmed to fit its cap is said in the log; a record that
    /// cannot be written or removed, or a lock that cannot be opened or taken, is said.
    ///
    /// Returns the locks it holds, the later work folders' among them when the entries were written, for the caller's own
    /// writes, and whether the entries were written ([`EntryWrite`]): a lock taken only after the wait writes none, since
    /// which build is newer, this one or the holder's, is not known.
    fn record_built_here(
        &self,
        folder: &str,
        projects: &[String],
        settings: &BuildSettings,
        console: &mut Console,
    ) -> (Vec<OwnedMutexGuard>, EntryWrite) {
        let outputs_from = v1::outputs_from_path(&self.root.path, folder);
        // A routed run in a later work folder of the worktree is as much in flight as one in its own.
        let free = self.every_key_free(folder, console);
        let mut without_key = None;
        let (locks, entry) = match free {
            Ok(locks) => (locks, self.write_entries(folder, projects, settings, console)),
            Err((Untaken::Held(_), held_folder)) => {
                console.note(&format!("gate: built-here record not written: work folder {held_folder} is held"));
                console.note(&format!("gate: waiting for the work folder's key to remove {}", outputs_from.display()));
                match self.try_folder_key(folder, KeyTake::Bounded, console).map_err(Untaken::why) {
                    Ok(held) => (vec![held], EntryWrite::InFlight(NEWER_UNKNOWN.to_owned())),
                    Err(why) => {
                        without_key = Some(why.clone());
                        (Vec::new(), EntryWrite::InFlight(why))
                    }
                }
            }
            Err((untaken, _)) => {
                let why = untaken.why();
                console.err(&format!(
                    "gate: cannot write {}: {why}",
                    v1::built_here_path(&self.root.path, folder).display()
                ));
                without_key = Some(why.clone());
                (Vec::new(), EntryWrite::Unlocked(why))
            }
        };
        let removed = remove_record(&outputs_from, console);
        if removed && let Some(why) = without_key {
            console.note(&format!("gate: removed {} without the work folder's key: {why}", outputs_from.display()));
        }
        (locks, entry)
    }

    /// Writes the entries of [`Run::record_built_here`] under the records lock, the work folders' locks held by the
    /// caller; a record trimmed to fit its cap is said in the log, one that cannot be written is said.
    fn write_entries(&self, folder: &str, projects: &[String], settings: &BuildSettings, console: &mut Console) -> EntryWrite {
        let path = v1::built_here_path(&self.root.path, folder);
        match hold_records(&self.root.root, folder).and_then(|_records| no_build::record_built_here(&path, projects, settings)) {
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

    /// Removes the worktree's nothing-back record after a routed run that brought its outputs back
    /// ([`Run::leave_nothing_back`]), when the words it ran are a dotnet build of the whole worktree that rebuilt what the
    /// record stands for ([`Run::record_change`]); a build of one project there adds nothing. A record that cannot be
    /// removed is said.
    fn clear_nothing_back(&self, here: HereWords, console: &mut Console) {
        if let Some(RecordChange::Clear { path, folder, settings }) = self.record_change(here, console) {
            remove_nothing_back(&self.root.root, (&path, &folder), &settings, console);
        }
    }

    /// What a passing run of `here`'s words does to its worktree's nothing-back record (`here`'s worktree, else the one
    /// git gives, git that cannot be found or started counting as none, unsaid), for words that are an SDK dotnet build
    /// other than `msbuild` ([`sdk_build_target`]). One of a solution, or of nothing run at the worktree's root, clears
    /// it when it set the configuration, framework and runtime the record's build set ([`BuildSettings::same_as`]);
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
        let settings = build_settings(&here.words);
        record
            .settings
            .same_as(&settings)
            .then_some(RecordChange::Clear { path, folder, settings })
    }
}

/// The words a run here runs, its worktree when it is already known, and why the command's `--no-build` was dropped
/// from them when it was: what plans a run here from the start ([`Run::local_words`]) and clears the worktree's
/// nothing-back record once the run passes ([`Run::clear_nothing_back`]).
pub(super) struct HereWords {
    pub(super) words: Vec<String>,
    worktree: Option<Worktree>,
    pub(super) dropped: Option<String>,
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
        }
    }
}

/// Why a build whose built-here entry was not written, the work folder's key taken only after a wait, adds nothing.
const NEWER_UNKNOWN: &str = "a routed run was in flight, so which build is newer is not known";

/// Why a passing build here leaves the nothing-back record standing for a routed run.
const ROUTED_IN_FLIGHT: &str = "a routed run of the worktree was in flight";

/// Whether a passing build here wrote its built-here entries ([`Run::record_built_here`]).
enum EntryWrite {
    /// Written, while no routed run of the worktree was in flight.
    Written,
    /// Not written, for a failure to write whose line was said, the work folders' locks held.
    Failed,
    /// Not written, as a work folder's lock could not be opened or taken, its line said and no lock held: why.
    Unlocked(String),
    /// Not written, as another run held the worktree's work folder or a later one: why the nothing-back record gets no
    /// project either.
    InFlight(String),
}

/// What a passing run does to its worktree's nothing-back record at the path each holds ([`Run::record_change`]).
enum RecordChange {
    /// Removes it when it still stands for the build's `settings` ([`remove_if_still_same`]); a run here does so only
    /// while it holds the work folder's key and every later work folder's ([`Run::clear_after_build_here`]).
    Clear {
        path: PathBuf,
        folder: String,
        settings: BuildSettings,
    },
    /// Adds the key of the project built to its `built` list, when its built-here entry was written
    /// ([`Run::add_project`]).
    Add { path: PathBuf, folder: String, project: String },
}

/// What a routed run on the builder does to the worktree's nothing-back record ([`Run::leave_nothing_back`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum NothingBackStep {
    /// Nothing: a command that is no dotnet build and whose `--no-build` was kept.
    Leave,
    /// Clears it, as a passing build here of the words would: a dotnet build that brought its outputs back.
    Clear,
    /// Writes it: any other dotnet build.
    Write,
    /// Writes it when none stands: a dotnet command whose `--no-build` the builder dropped, which built there.
    WriteUnlessStanding,
}

/// What a routed run whose client ended as `outcome`, its command's words `words`, does to the nothing-back record.
fn nothing_back_step(outcome: &RemoteOutcome, words: &[String]) -> NothingBackStep {
    if outcome.dropped_no_build {
        NothingBackStep::WriteUnlessStanding
    } else if !dotnet_builds(words) {
        NothingBackStep::Leave
    } else if brought_everything_back(outcome) {
        NothingBackStep::Clear
    } else {
        NothingBackStep::Write
    }
}

/// Removes the nothing-back record at `path` of the worktree whose own work-folder key is `folder`, under the state
/// root `state`, when it still stands for a build under `settings`, read again under the worktree's records lock
/// ([`hold_records`], [`remove_if_still_same`]): both nothing-back clears of a run here go through it. A lock that cannot
/// be taken is said and removes nothing.
pub(super) fn remove_nothing_back(state: &StateRoot, (path, folder): (&Path, &str), settings: &BuildSettings, console: &mut Console) {
    match hold_records(state, folder) {
        Ok(_records) => remove_if_still_same(path, settings, console),
        Err(line) => console.err(&line),
    }
}

/// Removes the nothing-back record at `path` when it still stands for a build under `settings`, read again under the
/// worktree's records lock the caller holds: a record another run rewrote since the clear was decided is kept. One that
/// cannot be read is said and kept.
pub(super) fn remove_if_still_same(path: &Path, settings: &BuildSettings, console: &mut Console) {
    match no_build::read_record(path) {
        Ok(Some(record)) if record.settings.same_as(settings) => {
            remove_record(path, console);
        }
        Ok(_) => {}
        Err(error) => console.err(&format!("gate: cannot read {}: {error}", path.display())),
    }
}

/// Whether the nothing-back record at `path` stands, a presence that cannot be read said and counted as standing, so
/// a dropped `--no-build` run never rewrites it.
fn record_stands(path: &Path, console: &mut Console) -> bool {
    match path.try_exists() {
        Ok(stands) => stands,
        Err(error) => {
            console.err(&format!("gate: cannot read {}: {error}", path.display()));
            true
        }
    }
}

/// Writes the nothing-back record at `path` of a routed run on the builder `host` whose dotnet command's `words` built
/// there and brought nothing back ([`Run::leave_nothing_back`]), naming the configuration only when the record it
/// replaces names the same one ([`kept_configuration`]). A record that cannot be read or written is said.
fn write_nothing_back(path: &Path, host: &str, words: &[String], console: &mut Console) {
    let settings = build_settings(words);
    let standing = match no_build::read_record(path) {
        Ok(standing) => standing,
        Err(error) => {
            console.err(&format!("gate: cannot read {}: {error}", path.display()));
            None
        }
    };
    let record = v1::NothingBackRecord {
        host: host.to_owned(),
        configuration: kept_configuration(standing.as_ref(), &settings),
        framework: settings.framework,
        runtime: settings.runtime,
        built: Vec::new(),
    };
    if let Err(error) = v1::write_nothing_back(path, &record) {
        console.err(&format!("gate: cannot write {}: {error}", path.display()));
    }
}

/// The configuration a nothing-back record of a build under `settings` names over `standing`, the record it replaces:
/// the build's, unless the standing one names another, compared ignoring letter case, one naming none differing from
/// one naming a value; then none.
fn kept_configuration(standing: Option<&NothingBack>, settings: &BuildSettings) -> Option<String> {
    let differs = |old: &Option<String>| match (old, &settings.configuration) {
        (Some(old), Some(new)) => old.to_lowercase() != new.to_lowercase(),
        (None, None) => false,
        _ => true,
    };
    match standing {
        Some(record) if differs(&record.settings.configuration) => None,
        _ => settings.configuration.clone(),
    }
}

/// Removes the nothing-back record at `path`, whether it removed a file; one that cannot be removed is said, one already
/// gone is not.
fn remove_record(path: &Path, console: &mut Console) -> bool {
    match fs::remove_file(path) {
        Ok(()) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => {
            console.err(&format!("gate: cannot remove {}: {error}", path.display()));
            false
        }
    }
}

/// Whether a routed run's `outcome` lets it clear the worktree's nothing-back record: it passed, as a run here must to
/// clear it, and its outputs are known to be brought back.
pub(super) fn brought_everything_back(outcome: &RemoteOutcome) -> bool {
    outcome.status == 0 && outcome.brought_back == Some(true)
}
