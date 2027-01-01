//! The worktree's nothing-back record ([`v1::nothing_back_path`]): the builds that ran on a builder and did not come back
//! whole, but for those a newer one covers ([`Words::cover`]), as a routed run writes it and as a run here reads it, adds to it and clears it.

use std::io;
use std::path::Path;

use gate_router::{
    BuildSettings, DEFAULT_CONFIGURATION, build_settings, builds_in_place, dotnet_builds, is_usable_host, names_bin_folder, without_no_build,
};
use gate_state::{StateRoot, v1};

use super::capped_bytes;
use crate::remote::hold_records;

/// The most of a nothing-back record read: a record is a few dozen bytes a build.
const RECORD_CAP: u64 = 4096;

/// A nothing-back record found: its last build, the keys of the projects built here since that one
/// ([`super::project_key`]), and its earlier builds, newest first.
pub(crate) struct NothingBack {
    pub top: LeftBuild,
    pub built: Vec<String>,
    pub others: Vec<LeftBuild>,
}

/// A build of a nothing-back record: the builder it names, `None` when it names none that can be read and used as a host,
/// and the configuration, framework and runtime it set, none when they cannot be read. One of no configuration is
/// unknown: it may be of any.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct LeftBuild {
    pub host: Option<String>,
    pub settings: BuildSettings,
}

/// The settings a dotnet command's words build under, as the record names and judges them.
struct Words {
    /// The configuration, framework and runtime the words set ([`build_settings`]), and [`DEFAULT_CONFIGURATION`] for words
    /// that build in place ([`builds_in_place`]) and set no configuration. Without one the configuration is not known: a
    /// publish or a pack may build Release, and a property may set another.
    settings: BuildSettings,
    /// Whether the words build in place ([`builds_in_place`]).
    in_place: bool,
    /// Whether the words set none of the three.
    set_nothing: bool,
}

impl Words {
    /// The settings of `words`, judged without their `--no-build`.
    fn of(words: &[String]) -> Words {
        let in_place = builds_in_place(&without_no_build(words.to_vec()));
        let set = build_settings(words);
        Words {
            in_place,
            set_nothing: set == BuildSettings::default(),
            settings: if in_place { with_default(set) } else { set },
        }
    }

    /// Whether a build of the words builds all that `build` did: the configuration is the same, and the framework and the
    /// runtime are each the same or not set by the words, compared ignoring letter case. An unknown configuration covers
    /// nothing and is covered by nothing.
    fn cover(&self, build: &BuildSettings) -> bool {
        let same = |own: &Option<String>, other: &Option<String>| {
            own.as_ref()
                .zip(other.as_ref())
                .is_some_and(|(own, other)| own.to_lowercase() == other.to_lowercase())
        };
        let any_or_same = |own: &Option<String>, other: &Option<String>| own.is_none() || same(own, other);
        same(&self.settings.configuration, &build.configuration)
            && any_or_same(&self.settings.framework, &build.framework)
            && any_or_same(&self.settings.runtime, &build.runtime)
    }

    /// Whether a passing build here of the whole worktree under the words clears `build`: only when the words build in
    /// place, and then one they cover, and an unknown one when they set nothing.
    fn clear(&self, build: &BuildSettings) -> bool {
        self.in_place && (self.cover(build) || (self.set_nothing && build.configuration.is_none()))
    }
}

/// Whether the configuration a dotnet command of `words` runs under is known ([`Words::of`]): the words set one with
/// `-c`, or build in place and so build the default one.
pub(super) fn configuration_known(words: &[String]) -> bool {
    Words::of(words).settings.configuration.is_some()
}

/// `settings`, of words that build in place, naming [`DEFAULT_CONFIGURATION`] where they name none.
fn with_default(settings: BuildSettings) -> BuildSettings {
    BuildSettings {
        configuration: settings.configuration.or_else(|| Some(DEFAULT_CONFIGURATION.to_owned())),
        ..settings
    }
}

impl LeftBuild {
    /// Whether the build may be of a run's `configuration`: it names the same one, compared ignoring letter case, or
    /// either of the two is not known.
    fn may_be_of(&self, configuration: Option<&str>) -> bool {
        match (self.settings.configuration.as_deref(), configuration) {
            (Some(left), Some(right)) => left.to_lowercase() == right.to_lowercase(),
            _ => true,
        }
    }
}

impl NothingBack {
    /// A record that is there and says nothing that can be read: one build of no known builder and no settings.
    pub(crate) fn unreadable() -> NothingBack {
        NothingBack {
            top: LeftBuild::default(),
            built: Vec::new(),
            others: Vec::new(),
        }
    }

    /// Every build of the record, the last one first.
    fn builds(&self) -> impl Iterator<Item = &LeftBuild> {
        std::iter::once(&self.top).chain(&self.others)
    }

    /// The first build of the record, the last one first, that a `--no-build` run here of `words` must build for,
    /// `project` the key of the one project it names ([`super::named_project_key`]): one that may be of the run's
    /// configuration, which is the default one where the words set none ([`Words::of`]). The last build does not count for a
    /// `project` built here since under the same settings ([`BuildSettings::same_as`]), the run's configuration being known.
    pub(crate) fn holding(self, words: &[String], project: Option<&str>) -> Option<LeftBuild> {
        let settings = Words::of(words).settings;
        let listed = project.is_some_and(|key| self.built.iter().any(|built| built == key));
        let built_here = listed && settings.configuration.is_some() && self.top.settings.same_as(&settings);
        let top = (!built_here).then_some(self.top);
        top.into_iter()
            .chain(self.others)
            .find(|build| build.may_be_of(settings.configuration.as_deref()))
    }

    /// Whether a build of the record may be of `configuration`, so the PC's build of it may be old.
    pub(crate) fn stands_for(&self, configuration: &str) -> bool {
        self.builds().any(|build| build.may_be_of(Some(configuration)))
    }

    /// Whether a passing build here of the whole worktree under `words` clears a build of the record ([`Words::clear`]).
    pub(crate) fn cleared_by(&self, words: &[String]) -> bool {
        let words = Words::of(words);
        self.builds().any(|build| words.clear(&build.settings))
    }
}

/// The nothing-back record at `path`, `None` when there is none; a link or junction at its name is read as itself,
/// and at most [`RECORD_CAP`] bytes of it. A build of it that holds no builder of its format, or one that is no usable
/// host, names none; a record not of its format is one that says nothing ([`NothingBack::unreadable`]).
///
/// # Errors
///
/// A record that is there but cannot be opened or read, which counts as there: a record wrongly taken as there costs
/// one build here, one wrongly taken as missing a `--no-build` run that finds no build.
pub(crate) fn read_record(path: &Path) -> io::Result<Option<NothingBack>> {
    let Some(bytes) = record_bytes(path)? else {
        return Ok(None);
    };
    // A record of another shape is still a record: only what it would say is lost.
    let Ok(mut record) = v1::nothing_back_record(&bytes) else {
        return Ok(Some(NothingBack::unreadable()));
    };
    let built = std::mem::take(&mut record.built);
    let mut builds = record.builds().into_iter().map(|build| LeftBuild {
        settings: settings_of(&build),
        host: Some(build.host).filter(|host| is_usable_host(host)),
    });
    Ok(builds.next().map(|top| NothingBack {
        top,
        built,
        others: builds.collect(),
    }))
}

/// The bytes of the nothing-back record at `path`, `None` when there is none: a link or junction at its name opened as
/// itself, and at most [`RECORD_CAP`] bytes of it read.
///
/// # Errors
///
/// A record that is there but cannot be opened or read.
fn record_bytes(path: &Path) -> io::Result<Option<Vec<u8>>> {
    capped_bytes(path, RECORD_CAP)
}

/// Empties the `built` list of the nothing-back record at `path`, its builds kept, rewriting it whole
/// ([`v1::write_nothing_back`]). No record, one whose list is empty, and one not of its format are left alone, unwritten.
///
/// # Errors
///
/// The line saying the routed build is not sent as the record cannot be read or written, and why.
pub(super) fn empty_built(path: &Path) -> Result<(), String> {
    let cannot = |error: io::Error| format!("gate: remote build not sent: cannot empty the nothing-back record's built list: {error}");
    let Some(bytes) = record_bytes(path).map_err(cannot)? else {
        return Ok(());
    };
    match v1::nothing_back_record(&bytes) {
        Ok(mut record) if !record.built.is_empty() => {
            record.built.clear();
            v1::write_nothing_back(path, &record).map_err(cannot)
        }
        _ => Ok(()),
    }
}

/// What a routed run on the builder does to the worktree's nothing-back record ([`nothing_back_step`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NothingBackStep {
    /// Nothing: a command that is no dotnet build and whose `--no-build` was kept.
    Leave,
    /// Clears it, as a passing build here of the words would: a dotnet build that brought its outputs back, its bins among
    /// them unless the PC's list leaves those out.
    Clear,
    /// Writes it: any other dotnet build, and a dotnet command whose `--no-build` the builder dropped, which built there.
    Write,
}

/// The output globs a routed run uses, those its command derives among them, and the digest of the worktree's own list that
/// gave them ([`gate_router::RemoteRun::outputs_list`]), `None` when the PC's list did.
#[derive(Clone, Copy, Debug)]
pub(crate) struct UsedOutputs<'r> {
    pub globs: &'r [String],
    pub list: Option<&'r str>,
}

impl UsedOutputs<'_> {
    /// Whether the run leaves the bins it builds on the builder by the worktree's own list: no glob names a `bin` folder
    /// ([`names_bin_folder`]). The PC's list is never judged so.
    fn leave_bins(self) -> bool {
        self.list.is_some() && !self.globs.iter().any(|glob| names_bin_folder(glob))
    }
}

/// What a routed run of the command `words` under `outputs` does to the nothing-back record, `dropped` when the builder
/// dropped its `--no-build` and `brought_back` when it passed and brought everything back, which are not its bins when the
/// outputs leave them ([`UsedOutputs::leave_bins`]): judged as the run's install lets the worktree go and again at the
/// run's end.
pub(crate) fn nothing_back_step(dropped: bool, brought_back: bool, words: &[String], outputs: UsedOutputs<'_>) -> NothingBackStep {
    if dropped {
        NothingBackStep::Write
    } else if !dotnet_builds(words) {
        NothingBackStep::Leave
    } else if brought_back && !outputs.leave_bins() {
        NothingBackStep::Clear
    } else {
        NothingBackStep::Write
    }
}

/// A command that ran on the builder `host`, as its nothing-back record is written: its `words`, and its worktree's own
/// work-folder key `base`, whose record stands in the state folder `state_dir` of the state root `state`.
pub(crate) struct RoutedCommand<'r> {
    pub state: &'r StateRoot,
    pub state_dir: &'r Path,
    pub base: &'r str,
    pub host: &'r str,
    pub words: &'r [String],
}

impl RoutedCommand<'_> {
    /// Writes the worktree's nothing-back record as `step` says ([`RoutedCommand::leave_nothing_back_held`]) under its
    /// records lock ([`hold_records`]), taken only for a step that writes. The lines to say: a lock that cannot be taken,
    /// and a record that cannot be read or written.
    pub(crate) fn leave_nothing_back(&self, step: NothingBackStep) -> Vec<String> {
        if step != NothingBackStep::Write {
            return Vec::new();
        }
        match hold_records(self.state, self.base) {
            Ok(_records) => self.leave_nothing_back_held(step).1,
            Err(line) => vec![line],
        }
    }

    /// Writes the command's build into the worktree's nothing-back record ([`write_build`]) for
    /// [`NothingBackStep::Write`], for a caller that holds its records lock; the other steps write nothing. Written twice
    /// for one command, the record is as it was written once. Whether the record was written, and the lines to say: a
    /// record that cannot be read or written.
    pub(crate) fn leave_nothing_back_held(&self, step: NothingBackStep) -> (bool, Vec<String>) {
        let mut said = Vec::new();
        let path = v1::nothing_back_path(self.state_dir, self.base);
        let written = step == NothingBackStep::Write && write_build(&path, self.host, self.words, &mut said);
        (written, said)
    }
}

/// Writes the build on the builder `host` of the dotnet command `words` as the last one of the nothing-back record at
/// `path`, under the settings the words build under ([`Words::of`]), nothing built here since. The builds that stood follow
/// it in their order, but for those it covers ([`Words::cover`]) and, when it is unknown itself, an unknown one, so at most
/// one is. A record that cannot be read or is not of its format counts as one unknown build of `host`, and so do the builds
/// that stood where the record would pass [`RECORD_CAP`] bytes with them, so the new one still stands for every
/// configuration. Whether it was written; a record that cannot be read or written is added to `said`.
fn write_build(path: &Path, host: &str, words: &[String], said: &mut Vec<String>) -> bool {
    let words = Words::of(words);
    let own = v1::NothingBackBuild {
        host: host.to_owned(),
        configuration: words.settings.configuration.clone(),
        framework: words.settings.framework.clone(),
        runtime: words.settings.runtime.clone(),
    };
    let unknown = || {
        vec![v1::NothingBackBuild {
            host: host.to_owned(),
            ..v1::NothingBackBuild::default()
        }]
    };
    let mut others = match record_bytes(path) {
        Ok(None) => Vec::new(),
        Ok(Some(bytes)) => v1::nothing_back_record(&bytes).map_or_else(|_| unknown(), v1::NothingBackRecord::builds),
        Err(error) => {
            said.push(format!("gate: cannot read {}: {error}", path.display()));
            unknown()
        }
    };
    let both_unknown = |build: &v1::NothingBackBuild| own.configuration.is_none() && build.configuration.is_none();
    others.retain(|build| !words.cover(&settings_of(build)) && !both_unknown(build));
    let whole = v1::NothingBackRecord::of(own.clone(), others);
    let written = v1::nothing_back_text(&whole).and_then(|text| {
        let record = if over_cap(&text) {
            v1::NothingBackRecord::of(own, unknown())
        } else {
            whole
        };
        v1::write_nothing_back(path, &record)
    });
    if let Err(error) = &written {
        said.push(format!("gate: cannot write {}: {error}", path.display()));
    }
    written.is_ok()
}

/// Whether a record of `text` passes the [`RECORD_CAP`] bytes that are read of one.
fn over_cap(text: &str) -> bool {
    u64::try_from(text.len()).unwrap_or(u64::MAX) > RECORD_CAP
}

/// What a passing build of the whole worktree leaves of its nothing-back record ([`clearing`]).
pub(crate) enum Clearing {
    /// The record as it is, or none where there is none.
    Same,
    /// No record: the build cleared every build it held.
    Nothing,
    /// This record, of the builds it did not clear.
    Less(v1::NothingBackRecord),
}

/// What a passing build of the whole worktree under `words` leaves of the nothing-back record at `path`: every build of
/// the record but those it clears ([`Words::clear`]), the newest left as its last. The projects built here since stay
/// listed only while the last build does. A record not of its format holds one unknown build.
///
/// # Errors
///
/// A record that is there but cannot be opened or read.
pub(crate) fn clearing(path: &Path, words: &[String]) -> io::Result<Clearing> {
    let Some(bytes) = record_bytes(path)? else {
        return Ok(Clearing::Same);
    };
    let mut record = v1::nothing_back_record(&bytes).unwrap_or_default();
    let built = std::mem::take(&mut record.built);
    let words = Words::of(words);
    let cleared = |build: &v1::NothingBackBuild| words.clear(&settings_of(build));
    let builds = record.builds();
    if !builds.iter().any(cleared) {
        return Ok(Clearing::Same);
    }
    let top_stays = builds.first().is_some_and(|top| !cleared(top));
    let mut left = builds.into_iter().filter(|build| !cleared(build));
    let Some(top) = left.next() else {
        return Ok(Clearing::Nothing);
    };
    let mut less = v1::NothingBackRecord::of(top, left.collect());
    if top_stays {
        less.built = built;
    }
    Ok(Clearing::Less(less))
}

/// The configuration, framework and runtime `build` set.
fn settings_of(build: &v1::NothingBackBuild) -> BuildSettings {
    BuildSettings {
        configuration: build.configuration.clone(),
        framework: build.framework.clone(),
        runtime: build.runtime.clone(),
    }
}

/// The nothing-back record at `path` when the project key `key` ([`super::project_key`]) of a build under `settings` may be
/// added to its `built` list: the record's last build set the same settings ([`BuildSettings::same_as`]), no configuration
/// being the default one, as such a build builds in place ([`with_default`]), and the list lacks the key. `None` for a
/// key it lists already, no record, and a record not of its format, which stands as it is.
///
/// # Errors
///
/// The line saying why the record cannot be read.
fn addable(path: &Path, key: &str, settings: &BuildSettings) -> Result<Option<v1::NothingBackRecord>, String> {
    let settings = with_default(settings.clone());
    let bytes = record_bytes(path).map_err(|error| format!("gate: cannot read {}: {error}", path.display()))?;
    let record = bytes.and_then(|bytes| v1::nothing_back_record(&bytes).ok());
    Ok(record.filter(|record| {
        let top = BuildSettings {
            configuration: record.configuration.clone(),
            framework: record.framework.clone(),
            runtime: record.runtime.clone(),
        };
        top.same_as(&settings) && !record.built.iter().any(|built| built == key)
    }))
}

/// Whether [`add_built`] would add `key` to the record at `path`, its cap aside ([`addable`]): asked for a build whose
/// project is not added, so a miss is said only when there is one.
///
/// # Errors
///
/// The line saying why the record cannot be read.
pub(crate) fn would_add(path: &Path, key: &str, settings: &BuildSettings) -> Result<bool, String> {
    addable(path, key, settings).map(|record| record.is_some())
}

/// Adds the project key `key` ([`super::project_key`]) to the `built` list of the nothing-back record at `path` when the record
/// may take it ([`addable`]), rewriting it whole ([`v1::write_nothing_back`]); any other record is left alone. The caller
/// wrote the project's built-here entry and still holds the locks it wrote it under, so no build of the project on a
/// builder is newer; the next one empties the list ([`super::clear_for_routed_build`]).
///
/// # Errors
///
/// The line saying why the key was not added: a record that cannot be read or written, or one the key would take past
/// [`RECORD_CAP`] bytes, which is left as it is.
pub(crate) fn add_built(path: &Path, key: &str, settings: &BuildSettings) -> Result<(), String> {
    let Some(mut record) = addable(path, key, settings)? else {
        return Ok(());
    };
    record.built.push(key.to_owned());
    let cannot_write = |error: io::Error| format!("gate: cannot write {}: {error}", path.display());
    let text = v1::nothing_back_text(&record).map_err(cannot_write)?;
    if over_cap(&text) {
        return Err(format!("gate: cannot add to {}: the record is full", path.display()));
    }
    v1::write_nothing_back(path, &record).map_err(cannot_write)
}
