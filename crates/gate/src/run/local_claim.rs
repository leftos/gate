//! What a passing dotnet build here does to the record of its worktree's outputs ([`v1::OutputsFrom`]): the note of the
//! unfinished installs that stood as it started, the new id at its end, under the worktree's records lock alone, and the
//! noted installs its build made good.
//!
//! A build never makes a record, and an install that did not stand at its start always stays: an install opened while
//! the build ran may have moved files over what it built.

use std::io;
use std::path::Path;
use std::time::Duration;

use gate_router::{BuildSettings, build_settings, dotnet_builds, work_folder_key};
use gate_state::v1::{self, OutputsFrom, OutputsFromRead, Unfinished};
use gate_state::{KernelObject, StateRoot, key_hash};
use gate_win32::OwnedMutexGuard;

use crate::console::Console;
use crate::no_build::Worktree;
use crate::outputs::hash::sha256_of;
use crate::remote::payload::run_nonce;
use crate::remote::{COMMAND, ELSEWHERE, KeyHold, PROJECT, TREE, build_kind, hold_mutex_waiting, hold_records, settings_of, touches, words_hash};
use crate::worktree_record;

use super::Run;
use super::no_build_record::HereWords;

/// How long a passing build here waits for the worktree's records lock to give the record its new id.
const RECORDS_WAIT: Duration = Duration::from_secs(10);

/// What of the record of a worktree's outputs stood as a build here started ([`Run::with_outputs_noted`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum Noted {
    /// Nothing it may clear: no unfinished install, a work folder's key that was held, or a record that could not be
    /// opened.
    #[default]
    Nothing,
    /// The unfinished installs of these ids.
    Entries(Vec<String>),
    /// A record this gate cannot read, whose bytes have this SHA-256.
    Unreadable(String),
}

impl Noted {
    /// What stands in the record at `path`.
    fn standing(path: &Path) -> Noted {
        match v1::outputs_from_read(path) {
            OutputsFromRead::Record(record) if !record.mixed.is_empty() => Noted::Entries(record.mixed.into_iter().map(|entry| entry.id).collect()),
            OutputsFromRead::Unreadable => text_hash(path).map_or(Noted::Nothing, Noted::Unreadable),
            OutputsFromRead::Record(_) | OutputsFromRead::Missing | OutputsFromRead::Alias(_) => Noted::Nothing,
        }
    }

    /// Whether the unfinished install `entry` stood.
    fn holds(&self, entry: &Unfinished) -> bool {
        matches!(self, Noted::Entries(ids) if ids.contains(&entry.id))
    }
}

/// The SHA-256 of the bytes of the record at `path`; `None` for one that cannot be opened or read, which is never noted.
fn text_hash(path: &Path) -> Option<String> {
    let bytes = v1::outputs_from_bytes(path).ok()?;
    sha256_of(bytes.as_slice()).ok().map(|(hash, _)| hash)
}

/// What a passing dotnet build here built, and what stood as it started.
pub(super) struct LocalClaim {
    /// What its words build, as a routed run's install names it ([`build_kind`]).
    build: String,
    /// The hash of its words and folder ([`words_hash`]).
    words: String,
    settings: BuildSettings,
    noted: Noted,
}

impl LocalClaim {
    /// The claim of a passing run of `words` in `worktree`, which noted `noted` at its start; `None` for a command that is no
    /// dotnet build ([`dotnet_builds`]), a dotnet command that kept its `--no-build` among them.
    fn of(words: &[String], worktree: &Worktree, noted: Noted) -> Option<LocalClaim> {
        dotnet_builds(words).then(|| LocalClaim {
            build: build_kind(words, Path::new(&worktree.root), &worktree.prefix),
            words: words_hash(words, &worktree.prefix),
            settings: build_settings(words),
            noted,
        })
    }

    /// The configuration, framework and runtime the build's words set.
    pub(super) fn settings(&self) -> &BuildSettings {
        &self.settings
    }

    /// Whether the build was one of the whole worktree, in place.
    pub(super) fn is_whole(&self) -> bool {
        self.build == TREE
    }

    /// Whether the build noted nothing at its start, so it has nothing to clear.
    pub(super) fn noted_nothing(&self) -> bool {
        self.noted == Noted::Nothing
    }

    /// Whether the build may drop the unfinished install `entry`: one it noted ([`Noted::holds`]) and made good
    /// ([`LocalClaim::covers`]).
    fn clears(&self, entry: &Unfinished) -> bool {
        self.noted.holds(entry) && self.covers(entry)
    }

    /// Whether the build made the unfinished install `entry` good: it ran the same words in the same folder; or it built
    /// the whole worktree in place under the same configuration, framework and runtime, or whatever the settings for an
    /// install of a command that is no dotnet build in place, whose entry nothing else here would clear; or it built the same
    /// project in place under the same settings.
    fn covers(&self, entry: &Unfinished) -> bool {
        let hashed = entry.build.strip_prefix(ELSEWHERE).or_else(|| entry.build.strip_prefix(COMMAND));
        if hashed == Some(self.words.as_str()) {
            return true;
        }
        let same_settings = self.settings.same_as(&settings_of(entry));
        if self.is_whole() {
            return same_settings || entry.build.starts_with(COMMAND);
        }
        same_settings && entry.build.starts_with(PROJECT) && entry.build == self.build
    }

    /// Whether the record at `path` holds what the build did not note and what may have left the bins of its configuration
    /// half installed: an unfinished install ([`touches`]), or a record this gate cannot read. The build then says
    /// nothing of itself in the built-here and nothing-back records.
    pub(super) fn overtaken(&self, path: &Path) -> bool {
        match v1::outputs_from_read(path) {
            OutputsFromRead::Record(record) => record
                .mixed
                .iter()
                .any(|entry| !self.noted.holds(entry) && touches(entry, self.settings.configuration.as_deref())),
            OutputsFromRead::Unreadable => !self.noted_unreadable(path),
            OutputsFromRead::Missing | OutputsFromRead::Alias(_) => false,
        }
    }

    /// Whether the record at `path` is the one this gate could not read as the build started.
    fn noted_unreadable(&self, path: &Path) -> bool {
        matches!(&self.noted, Noted::Unreadable(hash) if text_hash(path).as_ref() == Some(hash))
    }

    /// The record at `path` once the build's noted installs are dropped from it ([`LocalClaim::clears`]), its id and whole
    /// set as they stand, or a fresh one in place of one that could not be read at the start and is still the same, for a
    /// build of the whole worktree alone; `None` when nothing changes.
    fn left(&self, path: &Path) -> Option<OutputsFrom> {
        match v1::outputs_from_read(path) {
            OutputsFromRead::Record(mut record) => {
                let stood = record.mixed.len();
                record.mixed.retain(|entry| !self.clears(entry));
                (record.mixed.len() < stood).then_some(record)
            }
            OutputsFromRead::Unreadable if self.is_whole() && self.noted_unreadable(path) => Some(with_new_id(Vec::new())),
            OutputsFromRead::Unreadable | OutputsFromRead::Missing | OutputsFromRead::Alias(_) => None,
        }
    }

    /// Drops the installs the build made good from the record of the worktree whose own work-folder key is `folder`
    /// ([`LocalClaim::left`]), in one hold of its records lock. The caller holds every work folder's key, and the record's
    /// id moved since the build.
    ///
    /// # Errors
    ///
    /// The line saying why the record stays: its lock is not had, or it cannot be written.
    pub(super) fn drop_covered(&self, (state, state_dir): (&StateRoot, &Path), folder: &str) -> Result<(), String> {
        if self.noted_nothing() {
            return Ok(());
        }
        let _records = hold_records(state, folder)?;
        let path = v1::outputs_from_path(state_dir, folder);
        self.left(&path)
            .map_or(Ok(()), |record| written(&path, &record).map_err(|why| format!("gate: {why}")))
    }
}

/// A record of a new id that names no whole set, with the installs `mixed` unfinished.
fn with_new_id(mixed: Vec<Unfinished>) -> OutputsFrom {
    OutputsFrom {
        id: run_nonce(),
        whole: None,
        mixed,
    }
}

/// Writes `record` at `path`; else why it cannot be written.
fn written(path: &Path, record: &OutputsFrom) -> Result<(), String> {
    v1::write_outputs_from(path, record).map_err(|error| format!("cannot write {}: {error}", path.display()))
}

/// Gives the record of the outputs of the worktree whose own work-folder key is `folder` a new id and no whole set, its
/// unfinished installs kept, for a passing build here: a routed run in flight then claims nothing over the build, and the
/// next one asks for every output. It holds the worktree's records lock alone, so it never waits for a work folder's
/// key. A bare builder's alias becomes a record; none is made where there is none, and one this gate cannot read stays.
///
/// # Errors
///
/// Why the record stays as it was, as [`stays_line`] says it.
pub(super) fn move_id((state, state_dir): (&StateRoot, &Path), folder: &str) -> Result<(), String> {
    let _records = records_held(state, folder)?;
    let path = v1::outputs_from_path(state_dir, folder);
    match v1::outputs_from_read(&path) {
        OutputsFromRead::Record(record) => written(&path, &with_new_id(record.mixed)),
        OutputsFromRead::Alias(_) => written(&path, &with_new_id(Vec::new())),
        OutputsFromRead::Missing => Ok(()),
        OutputsFromRead::Unreadable => match v1::outputs_from_bytes(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(format!("cannot read {}: {error}", path.display())),
            Ok(_) | Err(_) => Ok(()),
        },
    }
}

/// The records lock of the worktree whose own work-folder key is `folder`, as [`hold_records`] takes it; else why it is
/// not held, as [`stays_line`] says it.
fn records_held(state: &StateRoot, folder: &str) -> Result<OwnedMutexGuard, String> {
    let name = state.object_name(KernelObject::Records { hash: key_hash(folder) });
    match hold_mutex_waiting(&name, None, RECORDS_WAIT) {
        Ok(KeyHold::Held(held)) => Ok(held),
        Ok(KeyHold::Busy | KeyHold::Interrupted) => Err(format!("its lock was not free in {} s", RECORDS_WAIT.as_secs())),
        Err(line) => Err(line.strip_prefix("gate: ").unwrap_or(&line).to_owned()),
    }
}

/// The line a passing build here says when the record of its worktree's outputs got no new id, and `why`.
pub(super) fn stays_line(why: &str) -> String {
    format!("gate: the outputs-from record stays as it was: {why}; the next --no-build run may trust files this build replaced")
}

impl Run<'_> {
    /// `here`, with what of the record of its worktree's outputs stands as its command is about to start here noted, for a
    /// dotnet build alone ([`Run::outputs_standing`]). Its worktree is the one `here` names, else the one the run's durations
    /// placed it in ([`RunDurations::worktree_root`](crate::durations::RunDurations::worktree_root)), else looked up as
    /// [`Run::local_claim`] does and kept in `here`: a run under its parent's slot and one of `--slot none` have no
    /// durations. Nothing is noted outside a worktree.
    pub(super) fn with_outputs_noted(&self, mut here: HereWords, console: &mut Console) -> HereWords {
        if !dotnet_builds(&here.words) {
            return here;
        }
        let placed = self.durations.as_ref().and_then(|durations| durations.worktree_root());
        if here.worktree.is_none() && placed.is_none() {
            here.worktree = self.worktree(true, console);
        }
        let root = here.worktree.as_ref().map(|worktree| worktree.root.as_str()).or(placed);
        if let Some(folder) = root.map(work_folder_key) {
            here.noted = self.outputs_standing(&folder);
        }
        here
    }

    /// What stands in the record of the outputs of the worktree whose own work-folder key is `folder`. The record is read
    /// first, so a run with nothing to note takes no key; then every work folder's key is tried once, and the
    /// record read again while all are held, so each install it names ended with its run. A key another run holds, or that
    /// cannot be taken, notes nothing, which clears nothing: the build's end tries the keys again and says what fails.
    fn outputs_standing(&self, folder: &str) -> Noted {
        let path = v1::outputs_from_path(&self.root.path, folder);
        if Noted::standing(&path) == Noted::Nothing {
            return Noted::Nothing;
        }
        // Taken first and let go last, as every take of the work folders is.
        let Ok(Some(_own)) = worktree_record::try_hold_key(&self.root.root, folder) else {
            return Noted::Nothing;
        };
        let Ok(_later) = self.later_lanes_free(folder) else {
            return Noted::Nothing;
        };
        Noted::standing(&path)
    }

    /// What the passing run here of `here`'s words claims, and the own work-folder key of its worktree: `None` for words that
    /// are no dotnet build, and outside a worktree. `here`'s worktree is looked up when it has none, git that cannot be
    /// found or started counting as none, unsaid, and kept for the records' updates.
    pub(super) fn local_claim(&self, here: &mut HereWords, console: &mut Console) -> Option<(String, LocalClaim)> {
        if here.worktree.is_none() && dotnet_builds(&here.words) {
            here.worktree = self.worktree(true, console);
        }
        let worktree = here.worktree.as_ref()?;
        let claim = LocalClaim::of(&here.words, worktree, std::mem::take(&mut here.noted))?;
        Some((work_folder_key(&worktree.root), claim))
    }

    /// Ends what the passing build here of `claim` does to the record of its worktree's outputs while it holds every work
    /// folder's key: a new id the record did not get ([`move_id`]), `unmoved` saying why, is tried once more, and once the
    /// id moved the installs the build made good are dropped ([`LocalClaim::drop_covered`]), which is said when it fails. Why
    /// the record still has its old id, when it does.
    pub(super) fn settle_outputs_from(&self, folder: &str, claim: &LocalClaim, unmoved: Option<String>, console: &mut Console) -> Option<String> {
        let at = (&self.root.root, self.root.path.as_path());
        let still = unmoved.and_then(|_| move_id(at, folder).err());
        if still.is_none()
            && let Err(line) = claim.drop_covered(at, folder)
        {
            console.err(&line);
        }
        still
    }
}

#[cfg(test)]
mod tests {
    use gate_router::BuildSettings;
    use gate_state::v1::Unfinished;

    use super::{LocalClaim, Noted};
    use crate::no_build::Worktree;

    /// The hash of the words the builds of these cases ran.
    const OWN: &str = "aa";

    /// The settings a build and an entry may have: the build's own, and others.
    const SETTINGS: [Option<&str>; 2] = [Some("Release"), Some("Debug")];

    fn settings(configuration: Option<&str>) -> BuildSettings {
        BuildSettings {
            configuration: configuration.map(str::to_owned),
            ..BuildSettings::default()
        }
    }

    /// The claim of a `-c Release` build of `build` that noted the entry `1`.
    fn claim(build: &str) -> LocalClaim {
        LocalClaim {
            build: build.to_owned(),
            words: OWN.to_owned(),
            settings: settings(SETTINGS[0]),
            noted: Noted::Entries(vec!["1".to_owned()]),
        }
    }

    /// The unfinished install `id` of `build` under `-c <configuration>`, or under no settings.
    fn entry(id: &str, build: &str, configuration: Option<&str>) -> Unfinished {
        Unfinished {
            id: id.to_owned(),
            host: "builder".to_owned(),
            build: build.to_owned(),
            configuration: configuration.map(str::to_owned),
            framework: None,
            runtime: None,
        }
    }

    /// Asserts whether the build `build` clears a noted entry of `entry` under its own settings, and under others; and that an
    /// entry it did not note stays either way.
    fn assert_clears(build: &str, of: &str, (same, other): (bool, bool)) {
        let claim = claim(build);
        for (configuration, cleared) in SETTINGS.into_iter().zip([same, other]) {
            assert_eq!(
                claim.clears(&entry("1", of, configuration)),
                cleared,
                "{build} over {of} {configuration:?}"
            );
            assert!(
                !claim.clears(&entry("2", of, configuration)),
                "{build} over an unnoted {of} {configuration:?}"
            );
        }
    }

    #[test]
    fn a_whole_tree_build_clears_a_tree_entry_of_its_settings() {
        assert_clears("tree", "tree", (true, false));
    }

    #[test]
    fn a_whole_tree_build_clears_a_project_entry_of_its_settings() {
        assert_clears("tree", "project a", (true, false));
    }

    #[test]
    fn a_whole_tree_build_clears_an_elsewhere_entry_of_its_settings_or_its_words() {
        assert_clears("tree", "elsewhere bb", (true, false));
        assert_clears("tree", "elsewhere aa", (true, true));
    }

    #[test]
    fn a_whole_tree_build_clears_every_command_entry() {
        assert_clears("tree", "command bb", (true, true));
        assert!(claim("tree").clears(&entry("1", "command bb", None)), "a script sets none");
    }

    #[test]
    fn a_project_build_leaves_a_tree_entry() {
        assert_clears("project a", "tree", (false, false));
    }

    #[test]
    fn a_project_build_clears_the_entry_of_its_own_project_and_settings() {
        assert_clears("project a", "project a", (true, false));
        assert_clears("project a", "project b", (false, false));
    }

    #[test]
    fn a_project_build_clears_an_elsewhere_entry_of_its_words_alone() {
        assert_clears("project a", "elsewhere aa", (true, true));
        assert_clears("project a", "elsewhere bb", (false, false));
    }

    #[test]
    fn a_project_build_leaves_another_command_s_entry() {
        assert_clears("project a", "command bb", (false, false));
    }

    #[test]
    fn a_build_in_place_that_names_neither_leaves_tree_and_project_entries() {
        assert_clears("command aa", "tree", (false, false));
        assert_clears("command aa", "project a", (false, false));
    }

    #[test]
    fn a_build_in_place_that_names_neither_clears_the_entries_of_its_words() {
        for (of, cleared) in [
            ("elsewhere aa", true),
            ("elsewhere bb", false),
            ("command aa", true),
            ("command bb", false),
        ] {
            assert_clears("command aa", of, (cleared, cleared));
        }
    }

    #[test]
    fn a_build_that_is_not_in_place_leaves_tree_project_and_command_entries() {
        for of in ["tree", "project a", "command bb"] {
            assert_clears("elsewhere aa", of, (false, false));
        }
    }

    #[test]
    fn a_build_that_is_not_in_place_clears_the_elsewhere_entry_of_its_words_alone() {
        assert_clears("elsewhere aa", "elsewhere aa", (true, true));
        assert_clears("elsewhere aa", "elsewhere bb", (false, false));
    }

    /// A failed run never comes this far, whatever it ran.
    #[test]
    fn a_command_that_is_no_dotnet_build_claims_nothing() {
        let worktree = Worktree {
            root: "X:/app".to_owned(),
            prefix: String::new(),
        };
        for (text, claims) in [
            ("dotnet build App.sln", true),
            ("dotnet build App.sln -o out", true),
            ("dotnet test App.sln --no-build", false),
            ("dotnet --version", false),
            ("tool.exe build App.sln", false),
        ] {
            let words: Vec<String> = text.split(' ').map(str::to_owned).collect();
            assert_eq!(LocalClaim::of(&words, &worktree, Noted::Nothing).is_some(), claims, "{text}");
        }
    }

    #[test]
    fn no_configuration_and_debug_named_are_not_the_same_settings() {
        let plain = LocalClaim {
            settings: settings(None),
            ..claim("tree")
        };

        assert!(plain.clears(&entry("1", "tree", None)));
        assert!(!plain.clears(&entry("1", "tree", Some("Debug"))));
    }
}
