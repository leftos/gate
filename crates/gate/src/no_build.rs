//! A dotnet `--no-build` run here that would find no build: the worktree's nothing-back record a routed build left,
//! read as itself through any link at its name, and the projects with no `obj\project.assets.json` here; with the git
//! calls that find the worktree's root and its tracked projects.

use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use gate_router::{
    BuildSettings, CONFIGURATION_ELEMENTS, DotnetTarget, OUTPUT_PROPERTIES, PROJECT_EXTENSIONS, build_settings, dotnet_builds, dotnet_takes_solution,
    dotnet_target, escaped, is_usable_host, positional_target, work_folder_key,
};
use gate_state::{StateRoot, v1};
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

use crate::dotnet_projects::has_word;
use crate::remote::{git, hold_records};
use crate::run::{is_within, resolved};
use crate::worktree_record::read_regular_within;

/// The builder a drop line names when the nothing-back record names none that can be read and used.
pub(crate) const UNKNOWN_HOST: &str = "the builder";
/// The git call that lists a worktree's tracked project files, run at its root.
const PROJECT_LISTING: [&str; 6] = ["ls-files", "-z", "--", "*.csproj", "*.fsproj", "*.vbproj"];
/// The git call that gives the working folder's worktree root and its place below that root.
const WORKTREE: [&str; 3] = ["rev-parse", "--show-toplevel", "--show-prefix"];
/// The variable every git call here is given, so git says what it says in English, as [`NOT_A_REPOSITORY`] reads it.
const GIT_LOCALE: (&str, &str) = ("LC_ALL", "C");
/// The variable no git call here is given, as it would choose git's language over [`GIT_LOCALE`].
const GIT_LANGUAGE: [&str; 1] = ["LANGUAGE"];
/// The most of a nothing-back record read: a record is a few dozen bytes.
const RECORD_CAP: u64 = 4096;
/// The most of a built-here record read: an entry is a few dozen bytes, one a project built here.
const BUILT_HERE_CAP: u64 = 1 << 16;
/// The solutions a dotnet command naming nothing builds when its folder holds exactly one and no project file.
const FOLDER_SOLUTIONS: [&str; 2] = [".sln", ".slnx"];
/// The most of a solution or a worktree's build file read; a larger one cannot be told.
pub(crate) const FILE_CAP: usize = 1 << 20;
/// The files at a worktree's root whose `MSBuild` properties apply to every project in it.
pub(crate) const BUILD_FILES: [&str; 2] = ["Directory.Build.props", "Directory.Build.targets"];
/// The `MSBuild` properties that can move a project's `project.assets.json` out of its `obj` folder.
const MOVING_PROPERTIES: [&str; 4] = [
    "UseArtifactsOutput",
    "ArtifactsPath",
    "BaseIntermediateOutputPath",
    "MSBuildProjectExtensionsPath",
];
/// The output property ([`OUTPUT_PROPERTIES`]) whose name also stands inside names that move nothing, such as
/// `UseMicrosoftTestingPlatformRunner` and `PlatformTarget`.
const PLATFORM: &str = "Platform";
/// The words that count as naming [`PLATFORM`]: itself, the name the SDK makes the output folder of, and the list of a
/// project's platforms, whose build by a solution may be of one of them.
const PLATFORM_WORDS: [&str; 3] = ["platform", "platformname", "platforms"];
/// What git says of a folder in no repository.
const NOT_A_REPOSITORY: &str = "not a git repository";
/// How a git that cannot be found or started fails ([`git::Git::find`], [`git::Git::run`]).
const CANNOT_RUN_GIT: &str = "cannot run git: ";

/// A nothing-back record found: the builder it names, `None` when it names none that can be read and used as a host,
/// the configuration, framework and runtime of the build that left it, none when it cannot be read, and the keys of the
/// projects built here since the last build on a builder ([`project_key`]), none when it cannot be read.
pub(crate) struct NothingBack {
    pub host: Option<String>,
    pub settings: BuildSettings,
    pub built: Vec<String>,
}

/// The git worktree the gate runs in: its root as git gives it, and the gate's folder below it, empty at the root.
pub(crate) struct Worktree {
    pub root: String,
    pub prefix: String,
}

/// Why the gate's git worktree could not be found.
pub(crate) enum Unfound {
    /// git cannot be found or started: the line saying so.
    NoGit(String),
    /// Anything else: the line saying what failed.
    Failed(String),
}

impl Unfound {
    /// What failed, as a line's end says it.
    pub(crate) fn text(&self) -> &str {
        match self {
            Unfound::NoGit(text) | Unfound::Failed(text) => text,
        }
    }
}

/// Why a dotnet `--no-build` run here drops the word, `None` when it keeps it: the record's reason when there is a
/// `record`, naming its builder or [`UNKNOWN_HOST`]; else the reason naming the project `without_assets` finds, which
/// is asked only when there is no record.
pub(crate) fn drop_reason(record: Option<NothingBack>, without_assets: impl FnOnce() -> Option<String>) -> Option<String> {
    match record {
        Some(record) => {
            let host = record.host.as_deref().unwrap_or(UNKNOWN_HOST);
            Some(format!("the last build ran on {host} and brought nothing back"))
        }
        None => without_assets().map(|project| format!(r"{project} has no obj\project.assets.json here")),
    }
}

/// The nothing-back record at `path`, `None` when there is none; a link or junction at its name is read as itself,
/// and at most [`RECORD_CAP`] bytes of it. A record that holds no builder of its format, or one that is no usable host,
/// names none; one not of its format sets none of the settings.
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
    let Ok(record) = v1::nothing_back_record(&bytes) else {
        return Ok(Some(NothingBack {
            host: None,
            settings: BuildSettings::default(),
            built: Vec::new(),
        }));
    };
    Ok(Some(NothingBack {
        host: Some(record.host.clone()).filter(|host| is_usable_host(host)),
        settings: settings_of(&record),
        built: record.built,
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

/// The bytes of the file at `path`, `None` when there is none: a link or junction at its name opened as itself, and
/// at most `cap` bytes of it read.
///
/// # Errors
///
/// A file that is there but cannot be opened or read.
fn capped_bytes(path: &Path, cap: u64) -> io::Result<Option<Vec<u8>>> {
    let file = match OpenOptions::new().read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        opened => opened?,
    };
    let mut bytes = Vec::new();
    file.take(cap).read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

/// The built-here record at `path` ([`v1::built_here_path`]), read as itself through any link at its name and at most
/// [`BUILT_HERE_CAP`] bytes of it; one that is missing, cannot be read or is not of its format reads as empty, so a
/// `--no-build` run it would have kept drops its word as it would with no record.
pub(crate) fn read_built_here(path: &Path) -> v1::BuiltHereRecord {
    match capped_bytes(path, BUILT_HERE_CAP) {
        Ok(Some(bytes)) => v1::built_here_record(&bytes).unwrap_or_default(),
        Ok(None) | Err(_) => v1::BuiltHereRecord::default(),
    }
}

/// Whether the built-here `record` has an entry of `project` ([`project_key`]) whose settings are `settings`
/// ([`BuildSettings::same_as`]): the last build of the project under them ran here.
pub(crate) fn entry_stands(record: &v1::BuiltHereRecord, project: &str, settings: &BuildSettings) -> bool {
    record.projects.get(project).is_some_and(|entry| {
        let built = BuildSettings {
            configuration: entry.configuration.clone(),
            framework: entry.framework.clone(),
            runtime: entry.runtime.clone(),
        };
        built.same_as(settings)
    })
}

/// What the dotnet command `words` builds in the worktree at `root`, read against the gate's working folder: the name a
/// line gives it and the keys ([`project_key`]) of its projects inside the worktree, each once. A command naming a
/// project ([`named_project_key`]) builds that project, named by its key; one naming a solution builds each project the
/// solution lists inside the worktree ([`solution_keys`]), named as the words name the solution; one naming
/// nothing builds the working folder's project when the folder holds exactly one project file ([`project_files`]),
/// else the projects of its one `.sln` or `.slnx` when it holds exactly one solution and no project file, named by the
/// solution file's name. `None` for any other command, a project outside the worktree, a solution that cannot be read
/// or lists no project inside the worktree, and a working folder that cannot be read or listed.
pub(crate) fn built_projects(words: &[String], root: &Path) -> Option<(String, Vec<String>)> {
    let folder = std::env::current_dir().ok()?;
    if let Some(project) = named_project(words, &folder) {
        let key = project_key(&project, &folder, root)?;
        return Some((key.clone(), vec![key]));
    }
    match dotnet_target(words) {
        Some(DotnetTarget::Solution(solution)) => {
            let projects = solution_keys(&folder.join(&solution), &folder, root)?;
            Some((solution, projects))
        }
        None if positional_target(words).is_none() => folder_projects(&folder, root, dotnet_takes_solution(words)),
        Some(DotnetTarget::Project(_)) | None => None,
    }
}

/// What a dotnet command naming nothing builds in `folder` ([`built_projects`]): its one project file's project, else
/// the projects of its one solution ([`FOLDER_SOLUTIONS`]) when it holds no project file and the command's verb takes a
/// solution (`solutions`, [`dotnet_takes_solution`]).
fn folder_projects(folder: &Path, root: &Path, solutions: bool) -> Option<(String, Vec<String>)> {
    match project_files(folder).ok()?.as_slice() {
        [_] => {
            let key = project_key("", folder, root)?;
            Some((key.clone(), vec![key]))
        }
        [] if solutions => {
            let [solution] = <[PathBuf; 1]>::try_from(files_ending(folder, &FOLDER_SOLUTIONS).ok()?).ok()?;
            let name = solution.file_name()?.to_string_lossy().into_owned();
            Some((name, solution_keys(&solution, folder, root)?))
        }
        _ => None,
    }
}

/// The keys ([`project_key`]) of the projects the solution at `solution` lists inside the worktree at `root`, read
/// against `folder`, sorted and each once: every entry resolved against the folder its entries are relative to, a `..`
/// part included ([`solution_entries`]), kept when it lands inside the worktree. `None` when the solution cannot be
/// read or lists none inside.
fn solution_keys(solution: &Path, folder: &Path, root: &Path) -> Option<Vec<String>> {
    let bytes = read_regular(solution).ok()?;
    let (base, entries) = solution_entries(solution, &String::from_utf8_lossy(&bytes));
    let mut keys: Vec<String> = entries
        .iter()
        .filter_map(|entry| project_key(&base.join(entry).to_string_lossy(), folder, root))
        .collect();
    keys.sort();
    keys.dedup();
    (!keys.is_empty()).then_some(keys)
}

/// The name of what the dotnet command `words` builds ([`built_projects`]) when the worktree at `root`'s built-here
/// record, under the state root `state`, has an entry of each of its projects under the settings the words set
/// ([`entry_stands`]): the last build of each ran here. `None` when an entry is missing or of other settings, and for
/// words whose projects cannot be told, which no build here records. The one rule a routed run is sent with the PC's
/// build or kept here by, and a run here keeps its `--no-build` by.
pub(crate) fn last_build_ran_here(state: &Path, root: &str, words: &[String]) -> Option<String> {
    let (name, projects) = built_projects(words, Path::new(root))?;
    let record = read_built_here(&v1::built_here_path(state, &work_folder_key(root)));
    let settings = build_settings(words);
    projects.iter().all(|project| entry_stands(&record, project, &settings)).then_some(name)
}

/// Writes an entry of each of `projects` ([`project_key`]) into the built-here record at `path` under `settings`, in
/// place of any entry it had, each with the `seq` one more than the largest the record held, and rewrites the record
/// whole ([`v1::write_built_here`]); a record that reads as empty ([`read_built_here`]) is written over. A record that
/// would pass [`BUILT_HERE_CAP`] bytes drops its other entries oldest first ([`trimmed_to_cap`]). The entry count left
/// when entries were dropped, `None` when none were.
///
/// # Errors
///
/// The line saying why the record cannot be written: the written entries alone pass the cap, or the write fails.
pub(crate) fn record_built_here(path: &Path, projects: &[String], settings: &BuildSettings) -> Result<Option<usize>, String> {
    record_built_here_capped(path, projects, settings, BUILT_HERE_CAP)
}

/// [`record_built_here`] against the cap `cap` in bytes.
fn record_built_here_capped(path: &Path, projects: &[String], settings: &BuildSettings, cap: u64) -> Result<Option<usize>, String> {
    let mut record = read_built_here(path);
    let seq = record.projects.values().map(|entry| entry.seq).max().unwrap_or(0).saturating_add(1);
    for project in projects {
        let entry = v1::BuiltHereSettings {
            configuration: settings.configuration.clone(),
            framework: settings.framework.clone(),
            runtime: settings.runtime.clone(),
            seq,
        };
        record.projects.insert(project.clone(), entry);
    }
    let cannot_write = |error: io::Error| format!("gate: cannot write {}: {error}", path.display());
    let trimmed = match trimmed_to_cap(&mut record, projects, cap).map_err(cannot_write)? {
        Trim::Fits => None,
        Trim::Trimmed(left) => Some(left),
        Trim::Over => return Err(format!("gate: built-here record not written: entry over {cap} bytes")),
    };
    v1::write_built_here(path, &record).map_err(cannot_write)?;
    Ok(trimmed)
}

/// What [`trimmed_to_cap`] did to a built-here record.
enum Trim {
    /// It fit as it was.
    Fits,
    /// Entries were dropped, leaving this many.
    Trimmed(usize),
    /// The written entries alone pass the cap.
    Over,
}

/// Drops the entries of `record` but those of `written`, in ascending `seq` and then key order, until its text
/// ([`v1::built_here_text`]) is at most `cap` bytes.
///
/// # Errors
///
/// A record that cannot be serialized.
fn trimmed_to_cap(record: &mut v1::BuiltHereRecord, written: &[String], cap: u64) -> io::Result<Trim> {
    let fits =
        |record: &v1::BuiltHereRecord| -> io::Result<bool> { Ok(u64::try_from(v1::built_here_text(record)?.len()).unwrap_or(u64::MAX) <= cap) };
    if fits(record)? {
        return Ok(Trim::Fits);
    }
    let mut oldest: Vec<(u64, String)> = record
        .projects
        .iter()
        .filter(|(key, _)| !written.contains(key))
        .map(|(key, entry)| (entry.seq, key.clone()))
        .collect();
    oldest.sort();
    for (_, key) in oldest {
        record.projects.remove(&key);
        if fits(record)? {
            return Ok(Trim::Trimmed(record.projects.len()));
        }
    }
    Ok(Trim::Over)
}

/// Readies the records of the worktree whose own work-folder key is `base`, under the state root `state`, for a build on
/// the builder, whose caller holds the worktree's records lock and makes its run call after: the nothing-back record's
/// `built` list is emptied ([`empty_built`]), then the built-here record removed ([`clear_built_here`]), as each would name
/// projects whose newest build is on the builder. The list goes first, so one that cannot be emptied leaves both.
///
/// # Errors
///
/// The line saying the routed build is not sent, and why: a record that cannot be emptied or removed.
pub(crate) fn clear_for_routed_build(state: &Path, base: &str) -> Result<(), String> {
    empty_built(&v1::nothing_back_path(state, base))?;
    clear_built_here(&v1::built_here_path(state, base))
}

/// Empties the `built` list of the nothing-back record at `path`, its builder and settings kept, rewriting it whole
/// ([`v1::write_nothing_back`]). No record, one whose list is empty, and one not of its format are left alone, unwritten.
///
/// # Errors
///
/// The line saying the routed build is not sent as the record cannot be read or written, and why.
fn empty_built(path: &Path) -> Result<(), String> {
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

/// Removes the built-here record at `path` for a build on the builder ([`remove_built_here`]).
///
/// # Errors
///
/// The line saying the routed build is not sent as the record cannot be removed, and why: its entries would outlast a
/// build on the builder.
fn clear_built_here(path: &Path) -> Result<(), String> {
    remove_built_here(path).map_err(|error| format!("gate: remote build not sent: cannot remove the built-here record: {error}"))
}

/// Removes the built-here record at `path`, whose caller holds the worktree's records lock; one that is not there is left
/// so.
///
/// # Errors
///
/// A record that cannot be removed.
pub(crate) fn remove_built_here(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// What a routed run on the builder does to the worktree's nothing-back record ([`nothing_back_step`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NothingBackStep {
    /// Nothing: a command that is no dotnet build and whose `--no-build` was kept.
    Leave,
    /// Clears it, as a passing build here of the words would: a dotnet build that brought its outputs back.
    Clear,
    /// Writes it: any other dotnet build.
    Write,
    /// Writes it when none stands: a dotnet command whose `--no-build` the builder dropped, which built there.
    WriteUnlessStanding,
}

/// What a routed run of the command `words` does to the nothing-back record, `dropped` when the builder dropped its
/// `--no-build` and `brought_back` when it passed and brought everything back: judged as the run's install lets the
/// worktree go and again at the run's end.
pub(crate) fn nothing_back_step(dropped: bool, brought_back: bool, words: &[String]) -> NothingBackStep {
    if dropped {
        NothingBackStep::WriteUnlessStanding
    } else if !dotnet_builds(words) {
        NothingBackStep::Leave
    } else if brought_back {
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
        if matches!(step, NothingBackStep::Leave | NothingBackStep::Clear) {
            return Vec::new();
        }
        match hold_records(self.state, self.base) {
            Ok(_records) => self.leave_nothing_back_held(step).1,
            Err(line) => vec![line],
        }
    }

    /// Writes the worktree's nothing-back record when `step` says so, for a caller that holds its records lock: over any
    /// record for [`NothingBackStep::Write`], and only when none stands for [`NothingBackStep::WriteUnlessStanding`]; the
    /// other steps write nothing. Written twice for one command, the record is as it was written once. Whether a record
    /// then stands for the command, one written or one kept that speaks for it ([`speaks_for`]), and the lines to say: a
    /// record that cannot be read or written.
    pub(crate) fn leave_nothing_back_held(&self, step: NothingBackStep) -> (bool, Vec<String>) {
        let mut said = Vec::new();
        if matches!(step, NothingBackStep::Leave | NothingBackStep::Clear) {
            return (false, said);
        }
        let path = v1::nothing_back_path(self.state_dir, self.base);
        let kept = step == NothingBackStep::WriteUnlessStanding && record_stands(&path, &mut said);
        let stands = if kept {
            speaks_for(&path, self.words)
        } else {
            write_nothing_back(&path, self.host, self.words, &mut said)
        };
        (stands, said)
    }
}

/// Whether the nothing-back record that stands at `path` speaks for a build of the command `words` too: it names no
/// configuration, cannot be read, or names the build's own, whatever the letter case. A later `--no-build` run of the
/// build's configuration sets a record of another one aside.
fn speaks_for(path: &Path, words: &[String]) -> bool {
    let standing = read_record(path).ok().flatten().and_then(|record| record.settings.configuration);
    let own = build_settings(words).configuration;
    standing.is_none_or(|standing| own.is_some_and(|own| own.to_lowercase() == standing.to_lowercase()))
}

/// Whether the nothing-back record at `path` stands, a presence that cannot be read added to `said` and counted as
/// standing, so a dropped `--no-build` run never rewrites it.
fn record_stands(path: &Path, said: &mut Vec<String>) -> bool {
    match path.try_exists() {
        Ok(stands) => stands,
        Err(error) => {
            said.push(format!("gate: cannot read {}: {error}", path.display()));
            true
        }
    }
}

/// Writes the nothing-back record at `path` of a routed run on the builder `host` whose dotnet command's `words` built
/// there and brought nothing back, naming the configuration only when the record it replaces names the same one
/// ([`kept_configuration`]). Whether it was written; a record that cannot be read or written is added to `said`.
fn write_nothing_back(path: &Path, host: &str, words: &[String], said: &mut Vec<String>) -> bool {
    let settings = build_settings(words);
    let standing = match read_record(path) {
        Ok(standing) => standing,
        Err(error) => {
            said.push(format!("gate: cannot read {}: {error}", path.display()));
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
    let written = v1::write_nothing_back(path, &record);
    if let Err(error) = &written {
        said.push(format!("gate: cannot write {}: {error}", path.display()));
    }
    written.is_ok()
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

/// The configuration, framework and runtime `record`'s build set.
fn settings_of(record: &v1::NothingBackRecord) -> BuildSettings {
    BuildSettings {
        configuration: record.configuration.clone(),
        framework: record.framework.clone(),
        runtime: record.runtime.clone(),
    }
}

/// The nothing-back record at `path` when the project key `key` ([`project_key`]) of a build under `settings` may be added
/// to its `built` list: the record's build set the same settings ([`BuildSettings::same_as`]) and it does not list the
/// key. `None` for a key it lists already, no record, and a record not of its format, which stands as it is.
///
/// # Errors
///
/// The line saying why the record cannot be read.
fn addable(path: &Path, key: &str, settings: &BuildSettings) -> Result<Option<v1::NothingBackRecord>, String> {
    let bytes = record_bytes(path).map_err(|error| format!("gate: cannot read {}: {error}", path.display()))?;
    let record = bytes.and_then(|bytes| v1::nothing_back_record(&bytes).ok());
    Ok(record.filter(|record| settings_of(record).same_as(settings) && !record.built.iter().any(|built| built == key)))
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

/// Adds the project key `key` ([`project_key`]) to the `built` list of the nothing-back record at `path` when the record
/// may take it ([`addable`]), rewriting it whole ([`v1::write_nothing_back`]); any other record is left alone. The caller
/// wrote the project's built-here entry and still holds the locks it wrote it under, so no build of the project on a
/// builder is newer; the next one empties the list ([`clear_for_routed_build`]).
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
    if u64::try_from(text.len()).unwrap_or(u64::MAX) > RECORD_CAP {
        return Err(format!("gate: cannot add to {}: the record is full", path.display()));
    }
    v1::write_nothing_back(path, &record).map_err(cannot_write)
}

/// The key of the project a dotnet command names (`project`, as [`DotnetTarget::Project`] holds it) in the worktree at
/// `root`, read against the working folder `folder`: the project's folder (the parent of a project file, else `project`
/// itself) made relative to `root`, `.` and `..` resolved by name, `/`-separated and lower-cased, `.` for the root
/// itself. `None` for a project outside the worktree.
pub(crate) fn project_key(project: &str, folder: &Path, root: &Path) -> Option<String> {
    let named = Path::new(project);
    let project_folder = if is_project_file(project) {
        named.parent().unwrap_or_else(|| Path::new(""))
    } else {
        named
    };
    let spelled = |path: &Path| path.to_string_lossy().replace('\\', "/").trim_end_matches('/').to_lowercase();
    let full = spelled(&lexical(&folder.join(project_folder)));
    let root = spelled(&lexical(root));
    if full == root {
        return Some(".".to_owned());
    }
    full.strip_prefix(&root)?.strip_prefix('/').map(str::to_owned)
}

/// The key ([`project_key`]) of the one project the dotnet command `words` names in the worktree at `root`, read
/// against the gate's working folder: the project file or `--project` value [`dotnet_target`] gives, else its first
/// positional word ([`positional_target`]) when that names a folder on disk. `None` when it names none, names a
/// solution or a folder that is not there, or the working folder cannot be read, so it counts as no project built here.
pub(crate) fn named_project_key(words: &[String], root: &Path) -> Option<String> {
    let folder = std::env::current_dir().ok()?;
    project_key(&named_project(words, &folder)?, &folder, root)
}

/// Whether the dotnet command `words` names one project, as [`named_project_key`] reads it against the gate's working
/// folder, whatever worktree it is in: asked before the worktree is looked for.
pub(crate) fn names_project(words: &[String]) -> bool {
    std::env::current_dir().is_ok_and(|folder| named_project(words, &folder).is_some())
}

/// The one project the dotnet command `words` names, read against `folder`: the project file or `--project` value
/// [`dotnet_target`] gives, else its first positional word ([`positional_target`]) when that names a folder on disk.
fn named_project(words: &[String], folder: &Path) -> Option<String> {
    match dotnet_target(words) {
        Some(DotnetTarget::Project(project)) => Some(project),
        Some(DotnetTarget::Solution(_)) => None,
        None => positional_target(words).filter(|word| folder.join(word).is_dir()),
    }
}

/// The bytes of the regular file at `path`, opened as itself: a link, a junction, a folder or a file larger than
/// [`FILE_CAP`] cannot be read.
///
/// # Errors
///
/// A file that is missing (`NotFound`), cannot be opened or read, is not a regular file or is too large.
pub(crate) fn read_regular(path: &Path) -> io::Result<Vec<u8>> {
    read_regular_within(path, FILE_CAP).map_err(|error| match error.kind() {
        io::ErrorKind::FileTooLarge => io::Error::other("it is larger than 1 MiB"),
        _ => error,
    })
}

/// Whether the worktree at `root` has a `Directory.Build.props` or `Directory.Build.targets` naming one of
/// [`MOVING_PROPERTIES`], ignoring letter case: its projects' assets files may stand anywhere.
///
/// # Errors
///
/// Such a file that is there but cannot be read ([`read_regular`]): `cannot read <path>: <error>`, the path escaped.
pub(crate) fn moves_intermediates(root: &Path) -> Result<bool, String> {
    build_files_name(root, &MOVING_PROPERTIES)
}

/// The folder `folder` (`/`-separated, empty at the root, a trailing `/` or none) below the worktree root `root`.
pub(crate) fn below_root(root: &Path, folder: &str) -> PathBuf {
    folder
        .split('/')
        .filter(|segment| !segment.is_empty())
        .fold(root.to_path_buf(), |path, segment| path.join(segment))
}

/// Whether a build file of the project in `folder` below the worktree root `root` (`/`-separated and `/`-ended, empty at
/// the root) names one of the properties that move a project's build output ([`OUTPUT_PROPERTIES`]), ignoring letter
/// case, as text anywhere in it (`IntermediateOutputPath` names `OutputPath` too) but for `Platform`, named only by a
/// whole word ([`PLATFORM_WORDS`]), or, when `default_configuration`
/// (the command sets no configuration, so it builds `Debug`), sets the `Configuration` property
/// ([`CONFIGURATION_ELEMENTS`]): the project file `file`, or each project file `folder` holds when none is named, then
/// each folder's [`BUILD_FILES`] from `folder` up to `root`. The PC's build of the project may then stand outside its
/// `bin\{configuration}` folder, so no routed run sends it.
///
/// # Errors
///
/// Such a file that is there but cannot be read ([`read_regular`]), or a project folder that cannot be listed:
/// `cannot read <path>: <error>`, the path escaped.
pub(crate) fn moves_output(root: &Path, folder: &str, file: Option<&str>, default_configuration: bool) -> Result<bool, String> {
    let mut names = OUTPUT_PROPERTIES.to_vec();
    if default_configuration {
        names.extend(CONFIGURATION_ELEMENTS);
    }
    let project = below_root(root, folder);
    let cannot = |path: &Path, error: io::Error| format!("cannot read {}: {error}", escaped(&path.to_string_lossy()));
    let files = match file {
        Some(file) => vec![project.join(file)],
        None => project_files(&project).map_err(|error| cannot(&project, error))?,
    };
    for path in &files {
        if names_any(path, &names).map_err(|error| cannot(path, error))? {
            return Ok(true);
        }
    }
    let mut at = project.as_path();
    loop {
        if build_files_name(at, &names)? {
            return Ok(true);
        }
        if at == root {
            return Ok(false);
        }
        match at.parent() {
            Some(parent) => at = parent,
            None => return Ok(false),
        }
    }
}

/// The files in `folder` whose name ends in a project extension ([`PROJECT_EXTENSIONS`]), ignoring letter case.
pub(crate) fn project_files(folder: &Path) -> io::Result<Vec<PathBuf>> {
    files_ending(folder, &PROJECT_EXTENSIONS)
}

/// The files in `folder` whose name ends in one of `extensions` (each with its `.`), ignoring letter case.
fn files_ending(folder: &Path, extensions: &[&str]) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        let named = path.extension().is_some_and(|extension| {
            extensions
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known.trim_start_matches('.')))
        });
        if named && path.is_file() {
            files.push(path);
        }
    }
    Ok(files)
}

/// Whether the file at `path` names one of `properties` ([`names`]): `false` when it is missing; else why it cannot be
/// read ([`read_regular`]).
fn names_any(path: &Path, properties: &[&str]) -> io::Result<bool> {
    match read_regular(path) {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes).to_lowercase();
            Ok(properties.iter().any(|property| names(&text, property)))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Whether the lower-cased `text` names `property`: [`PLATFORM`] by one of [`PLATFORM_WORDS`] as a whole word
/// ([`has_word`]), every other property as text anywhere in it.
fn names(text: &str, property: &str) -> bool {
    if property == PLATFORM {
        PLATFORM_WORDS.iter().any(|word| has_word(text, word))
    } else {
        text.contains(&property.to_lowercase())
    }
}

/// Whether either of the folder `root`'s [`BUILD_FILES`] names one of `properties` ([`names`]); else, for such a file
/// that is there but cannot be read, why not.
fn build_files_name(root: &Path, properties: &[&str]) -> Result<bool, String> {
    for name in BUILD_FILES {
        let path = root.join(name);
        if names_any(&path, properties).map_err(|error| format!("cannot read {}: {error}", escaped(&path.to_string_lossy())))? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The first project `target` names with no `obj\project.assets.json` ([`project_without_assets`]), read against the
/// working folder, `/`-separated and escaped: the project itself, or the first its solution lists inside the worktree
/// at `root`.
///
/// # Errors
///
/// A solution that cannot be read ([`read_regular`]), or a working folder that cannot be: the line's text, escaped.
pub(crate) fn named_without_assets(target: &DotnetTarget, root: &Path) -> Result<Option<String>, String> {
    let projects = match target {
        DotnetTarget::Project(project) => vec![PathBuf::from(project)],
        DotnetTarget::Solution(solution) => {
            let bytes = read_regular(Path::new(solution)).map_err(|error| format!("cannot read {}: {error}", escaped(solution)))?;
            let folder = std::env::current_dir().map_err(|error| format!("cannot read the working directory: {error}"))?;
            let resolved_root = resolved(root);
            solution_projects(Path::new(solution), &String::from_utf8_lossy(&bytes))
                .into_iter()
                .filter(|project| is_within(&resolved(&lexical(&folder.join(project))), &resolved_root))
                .collect()
        }
    };
    Ok(projects
        .into_iter()
        .find(|project| project_without_assets(project))
        .map(|project| shown(&project.to_string_lossy())))
}

/// `path` with each `.` left out and each `..` taking the part before it away, as the system reads a full path.
pub(crate) fn lexical(path: &Path) -> PathBuf {
    let mut kept = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                kept.pop();
            }
            other => kept.push(other),
        }
    }
    kept
}

/// The projects the solution at `solution` lists, each joined to the folder its entries are relative to: the `.sln`'s
/// `Project(` lines, the `.slnx`'s `<Project Path=` elements, or the `.slnf`'s `solution.projects`, which are relative
/// to the solution its `solution.path` names. An entry that is no project file (a solution folder), or one with a part
/// that is not a plain name (`..`, `.`, a root, a drive or a share), is left out, as is every entry of a `.slnf` whose
/// `solution.path` has such a part.
pub(crate) fn solution_projects(solution: &Path, text: &str) -> Vec<PathBuf> {
    let (base, entries) = solution_entries(solution, text);
    entries
        .into_iter()
        .filter(|entry| is_plain(Path::new(entry)))
        .map(|entry| base.join(entry))
        .collect()
}

/// The folder the entries of the solution at `solution` are relative to and each entry that is a project file, as
/// written: the `.sln`'s `Project(` lines, the `.slnx`'s `<Project Path=` elements, or the `.slnf`'s
/// `solution.projects` ([`solution_projects`]).
fn solution_entries(solution: &Path, text: &str) -> (PathBuf, Vec<String>) {
    let folder = solution.parent().unwrap_or_else(|| Path::new(""));
    let extension = solution.extension().map(|extension| extension.to_string_lossy().to_lowercase());
    let (base, entries) = match extension.as_deref() {
        Some("slnx") => (folder.to_owned(), slnx_entries(text)),
        Some("slnf") => slnf_entries(folder, text),
        _ => (folder.to_owned(), sln_entries(text)),
    };
    (base, entries.into_iter().filter(|entry| is_project_file(entry)).collect())
}

/// Whether every part of `path` is a plain name: no `..`, `.`, root, drive or share.
fn is_plain(path: &Path) -> bool {
    path.components().all(|part| matches!(part, Component::Normal(_)))
}

/// The path of each `Project("{type}") = "Name", "path", "{guid}"` line of a `.sln`.
pub(crate) fn sln_entries(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| line.trim_start().starts_with("Project("))
        .filter_map(|line| line.split_once('=').and_then(|(_, values)| values.split('"').nth(3)).map(str::to_owned))
        .collect()
}

/// The `Path` attribute of each `<Project ...>` element of a `.slnx`, in double or single quotes.
pub(crate) fn slnx_entries(text: &str) -> Vec<String> {
    text.split("<Project")
        .skip(1)
        .filter(|element| element.starts_with(char::is_whitespace))
        .filter_map(|element| attribute(element.split('>').next().unwrap_or(element), "Path"))
        .collect()
}

/// The value of the attribute `name` among an element's `attributes`, quoted with `"` or `'`.
fn attribute(attributes: &str, name: &str) -> Option<String> {
    let spelled = format!("{name}=");
    attributes.match_indices(&spelled).find_map(|(at, _)| {
        let after_space = attributes[..at].ends_with(char::is_whitespace);
        let value = &attributes[at + spelled.len()..];
        let quote = value.chars().next().filter(|quote| matches!(quote, '"' | '\''))?;
        after_space.then(|| value[1..].split(quote).next().map(str::to_owned)).flatten()
    })
}

/// The folder a `.slnf`'s entries are relative to, the folder of the solution its `solution.path` names, and the
/// entries of its `solution.projects`; none when it is not that JSON, or when its `solution.path` has a part that is
/// not a plain name.
fn slnf_entries(folder: &Path, text: &str) -> (PathBuf, Vec<String>) {
    let Ok(filter) = serde_json::from_str::<serde_json::Value>(text) else {
        return (folder.to_owned(), Vec::new());
    };
    let solution = &filter["solution"];
    let base = match solution["path"].as_str() {
        Some(path) if !is_plain(Path::new(path)) => return (folder.to_owned(), Vec::new()),
        Some(path) => folder.join(path).parent().map_or_else(|| folder.to_owned(), Path::to_owned),
        None => folder.to_owned(),
    };
    let entries = solution["projects"]
        .as_array()
        .map_or_default(|projects| projects.iter().filter_map(serde_json::Value::as_str).map(str::to_owned).collect());
    (base, entries)
}

/// Whether `path` ends in one of [`PROJECT_EXTENSIONS`], ignoring letter case.
fn is_project_file(path: &str) -> bool {
    let lower = path.to_lowercase();
    PROJECT_EXTENSIONS
        .iter()
        .any(|extension| lower.len() > extension.len() && lower.ends_with(extension))
}

/// The first project of a NUL-separated `git ls-files -z` listing, its paths relative to `root`, with no
/// `obj\project.assets.json` ([`project_without_assets`]), escaped: an entry with a part that is not a plain name
/// (`..`, a root or a drive) is left out.
pub(crate) fn first_without_assets(root: &Path, listing: &[u8]) -> Option<String> {
    listing
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(String::from_utf8_lossy)
        .find(|project| {
            let path = Path::new(project.as_ref());
            is_plain(path) && project_without_assets(&root.join(path))
        })
        .map(|project| escaped(&project))
}

/// Whether the project at `path`, a project file or (`--project`) its folder, is on disk and has no
/// `obj\project.assets.json` beside it: a project dotnet has not restored here. A project missing on disk has none to
/// look for.
fn project_without_assets(path: &Path) -> bool {
    let folder = if path.is_dir() {
        path
    } else if path.is_file() {
        // A project at the top of the folder it is read against has the empty folder.
        path.parent().unwrap_or_else(|| Path::new(""))
    } else {
        return false;
    };
    !folder.join("obj").join("project.assets.json").is_file()
}

/// `path` as a line shows it: each `\` written `/`, then escaped, so it cannot break or forge the line.
fn shown(path: &str) -> String {
    escaped(&path.replace('\\', "/"))
}

/// The worktree `git rev-parse --show-toplevel --show-prefix` gives for the gate's working folder, the git call limited
/// to `limit`; `None` when git says the folder is in no repository.
///
/// # Errors
///
/// A working folder that cannot be read, git that cannot be found or started ([`Unfound::NoGit`]), or git that fails
/// otherwise.
pub(crate) fn worktree(limit: Duration) -> Result<Option<Worktree>, Unfound> {
    let folder = std::env::current_dir().map_err(|error| Unfound::Failed(format!("cannot read the working directory: {error}")))?;
    let unfound = |text: String| {
        if text.starts_with(CANNOT_RUN_GIT) {
            Unfound::NoGit(text)
        } else {
            Unfound::Failed(text)
        }
    };
    let set = [(GIT_LOCALE.0, OsStr::new(GIT_LOCALE.1))];
    let output = match git::Git::find(&folder)
        .map_err(unfound)?
        .output_bytes(&in_english(&folder, &WORKTREE, limit, &set))
    {
        Ok(output) => output,
        Err(git::GitError::Failed(line)) if line.contains(NOT_A_REPOSITORY) => return Ok(None),
        Err(error) => return Err(unfound(error.into())),
    };
    let text = String::from_utf8(output).map_err(|_| Unfound::Failed("git rev-parse's output is not valid UTF-8".to_owned()))?;
    Ok(parse_worktree(&text))
}

/// The worktree `git rev-parse --show-toplevel --show-prefix` wrote: the root on its first line, the prefix on its
/// second, empty or missing at the root; `None` when the root is empty.
fn parse_worktree(text: &str) -> Option<Worktree> {
    let mut lines = text.split('\n').map(|line| line.trim_end_matches('\r'));
    let root = lines.next().filter(|root| !root.is_empty())?;
    Some(Worktree {
        root: root.to_owned(),
        prefix: lines.next().unwrap_or_default().to_owned(),
    })
}

/// The tracked project files of the worktree at `root` ([`PROJECT_LISTING`]), NUL-separated, each `/`-separated and
/// relative to the root, the git call limited to `limit`.
///
/// # Errors
///
/// git that cannot be run, fails, or writes more than its reader's cap.
pub(crate) fn project_listing(root: &Path, limit: Duration) -> Result<Vec<u8>, String> {
    let set = [(GIT_LOCALE.0, OsStr::new(GIT_LOCALE.1))];
    Ok(git::Git::find(root)?.output_bytes(&in_english(root, &PROJECT_LISTING, limit, &set))?)
}

/// A call as [`git::Call::plain`] makes it, given `set` ([`GIT_LOCALE`]) and not [`GIT_LANGUAGE`], so git speaks
/// English whatever the caller's locale.
fn in_english<'a>(folder: &'a Path, args: &'a [&'a str], limit: Duration, set: &'a [(&'a str, &'a OsStr)]) -> git::Call<'a> {
    git::Call {
        set,
        unset: &GIT_LANGUAGE,
        ..git::Call::plain(folder, args, limit)
    }
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot make its folders must fail loudly")]
#[expect(clippy::disallowed_methods, reason = "a test's one mklink takes no spawn lock")]
mod tests {
    use std::fs;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use gate_router::{BuildSettings, DotnetTarget};
    use gate_state::{StateRoot, v1};

    use super::{
        NothingBack, NothingBackStep, RoutedCommand, add_built, clear_built_here, clear_for_routed_build, drop_reason, entry_stands,
        first_without_assets, moves_intermediates, moves_output, named_without_assets, parse_worktree, project_key, read_built_here, read_record,
        record_built_here, record_built_here_capped, solution_keys, solution_projects,
    };

    /// A folder of this test process's own named `name`, empty.
    fn scratch(name: &str) -> PathBuf {
        let folder = crate::test_support::temp_dir().join(format!("gate-no-build-{name}-{}", std::process::id()));
        if folder.exists() {
            fs::remove_dir_all(&folder).expect("a folder left by an earlier run can be removed");
        }
        fs::create_dir_all(&folder).expect("the folder can be made");
        folder
    }

    /// Makes the project file `project` under `root`, restored (with an assets file) when `restored`.
    fn project(root: &Path, project: &str, restored: bool) {
        let path = root.join(project);
        let folder = path.parent().expect("a project has a folder");
        fs::create_dir_all(folder.join("obj")).expect("the project's folders can be made");
        fs::write(&path, "<Project />").expect("the project can be written");
        if restored {
            fs::write(folder.join("obj").join("project.assets.json"), "{}").expect("an assets file can be written");
        }
    }

    /// Makes `link` a junction to the folder `target`.
    fn junction(link: &Path, target: &Path) {
        let made = Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .expect("cmd.exe runs");
        assert!(made.status.success(), "a junction needs no privilege: {made:?}");
    }

    /// A routed run writes its record as its install ends and again at its own end: under the same words the second write
    /// changes nothing, over no record, one of the same configuration and one of another.
    #[test]
    fn a_nothing_back_record_written_twice_is_as_written_once() {
        let folder = scratch("written-twice");
        let state = StateRoot::new(&folder.to_string_lossy(), None);
        let path = v1::nothing_back_path(&folder, "app");
        fs::create_dir_all(path.parent().expect("the record has a folder")).expect("the record's folder can be made");
        let words = ["dotnet", "build", "-c", "Release", "-f", "net10.0"].map(str::to_owned);
        let command = RoutedCommand {
            state: &state,
            state_dir: &folder,
            base: "app",
            host: "builder",
            words: &words,
        };
        let debug = v1::NothingBackRecord {
            configuration: Some("Debug".to_owned()),
            built: vec!["one".to_owned()],
            ..release_record("mac-1")
        };
        let rows = [
            ("no record", None, Some("Release")),
            ("the same configuration", Some(release_record("mac-1")), Some("Release")),
            ("another configuration", Some(debug), None),
        ];

        for (over, standing, configuration) in rows {
            if path.exists() {
                fs::remove_file(&path).expect("the last row's record can be removed");
            }
            if let Some(standing) = standing {
                v1::write_nothing_back(&path, &standing).expect("the standing record can be written");
            }

            let said = command.leave_nothing_back(NothingBackStep::Write);
            let once = fs::read(&path).expect("the record is written");
            let said_again = command.leave_nothing_back(NothingBackStep::Write);
            let twice = fs::read(&path).expect("the record is there");

            assert_eq!((said, said_again), (Vec::new(), Vec::new()), "{over}");
            let expected = v1::NothingBackRecord {
                configuration: configuration.map(str::to_owned),
                framework: Some("net10.0".to_owned()),
                ..release_record("builder")
            };
            assert_eq!(v1::nothing_back_record(&once).expect("the record reads"), expected, "{over}");
            assert_eq!(twice, once, "{over}");
        }
        fs::remove_dir_all(&folder).expect("the folder can be removed");
    }

    /// A record that stands is kept as it is by a run whose `--no-build` was dropped, and speaks for that run only where it
    /// names no configuration or the run's own, whatever the letter case; with none standing, the run's own is written.
    #[test]
    fn a_standing_record_speaks_for_a_dropped_run_only_in_its_own_configuration() {
        let folder = scratch("standing-speaks");
        let state = StateRoot::new(&folder.to_string_lossy(), None);
        let path = v1::nothing_back_path(&folder, "app");
        fs::create_dir_all(path.parent().expect("the record has a folder")).expect("the record's folder can be made");
        let (release, unset) = (vec!["dotnet", "test", "-c", "Release"], vec!["dotnet", "test"]);
        let naming = |configuration: Option<&str>| v1::NothingBackRecord {
            configuration: configuration.map(str::to_owned),
            ..release_record("mac-1")
        };
        let mut wrong = Vec::new();
        for (name, words, standing, speaks) in [
            ("none stands", &release, None, true),
            ("the same configuration", &release, Some(naming(Some("Release"))), true),
            ("another letter case", &release, Some(naming(Some("RELEASE"))), true),
            ("none named", &release, Some(naming(None)), true),
            ("another configuration", &release, Some(naming(Some("Debug"))), false),
            ("none set over one named", &unset, Some(naming(Some("Release"))), false),
        ] {
            if path.exists() {
                fs::remove_file(&path).expect("the last row's record can be removed");
            }
            if let Some(standing) = &standing {
                v1::write_nothing_back(&path, standing).expect("the standing record can be written");
            }
            let words: Vec<String> = words.iter().map(|&word| word.to_owned()).collect();
            let command = RoutedCommand {
                state: &state,
                state_dir: &folder,
                base: "app",
                host: "builder",
                words: &words,
            };

            let (answer, said) = command.leave_nothing_back_held(NothingBackStep::WriteUnlessStanding);

            assert_eq!(said, Vec::<String>::new(), "{name}");
            let left = v1::nothing_back_record(&fs::read(&path).expect("a record stands")).expect("the record reads");
            assert_eq!(left, standing.unwrap_or_else(|| release_record("builder")), "{name}");
            if answer != speaks {
                wrong.push(name);
            }
        }
        assert_eq!(wrong, Vec::<&str>::new(), "the records whose answer is not as said");
        fs::remove_dir_all(&folder).expect("the folder can be removed");
    }

    /// A record of the builder `host` whose build set the configuration `Release`.
    fn release_record(host: &str) -> v1::NothingBackRecord {
        v1::NothingBackRecord {
            host: host.to_owned(),
            configuration: Some("Release".to_owned()),
            ..v1::NothingBackRecord::default()
        }
    }

    #[test]
    fn a_record_is_read_with_its_builder_and_settings_and_one_that_cannot_be_read_is_an_error() {
        let folder = scratch("record");
        let path = folder.join("app-1a2b3c4d.nothing-back");
        assert!(read_record(&path).expect("no record is no error").is_none(), "no record");

        v1::write_nothing_back(&path, &release_record("builder")).expect("the record can be written");
        let record = read_record(&path).expect("the record reads").expect("the record is there");
        assert_eq!(record.host.as_deref(), Some("builder"));
        assert_eq!(record.settings.configuration.as_deref(), Some("Release"));

        for (label, text) in [
            ("no host of the format", r#"{"v":1}"#),
            ("a host that is unusable", r#"{"v":1,"host":"bad host!"}"#),
        ] {
            fs::write(&path, text).expect("the record can be written");
            let record = read_record(&path).expect("the record reads").expect("the record is there");
            assert_eq!(record.host, None, "{label}");
            assert_eq!(record.settings, BuildSettings::default(), "{label}");
        }

        fs::remove_file(&path).expect("the record can be removed");
        fs::create_dir_all(&path).expect("a folder stands where the record would");
        assert!(read_record(&path).is_err(), "a record that cannot be read");
        fs::remove_dir_all(&folder).expect("the folder can be removed");
    }

    #[test]
    fn a_record_reads_its_built_list_and_one_whose_list_is_not_of_strings_cannot_be_read() {
        let folder = scratch("record-built");
        let path = folder.join("app-1a2b3c4d.nothing-back");
        let read = |text: &str| {
            fs::write(&path, text).expect("the record can be written");
            let record = read_record(&path).expect("the record reads").expect("the record is there");
            (record.host, record.built)
        };
        let builder = Some("builder".to_owned());

        assert_eq!(read(r#"{"v":1,"host":"builder"}"#), (builder.clone(), Vec::new()), "absent");
        assert_eq!(read(r#"{"v":1,"host":"builder","built":[]}"#), (builder.clone(), Vec::new()), "empty");
        assert_eq!(
            read(r#"{"v":1,"host":"builder","built":["one","tools/app"]}"#),
            (builder, vec!["one".to_owned(), "tools/app".to_owned()]),
            "two keys"
        );
        for text in [
            r#"{"v":1,"host":"builder","built":["one",7]}"#,
            r#"{"v":1,"host":"builder","built":"one"}"#,
        ] {
            assert_eq!(read(text), (None, Vec::new()), "a record that cannot be read still stands: {text}");
        }

        let two = v1::NothingBackRecord {
            built: vec!["one".to_owned(), "two".to_owned()],
            ..release_record("builder")
        };
        v1::write_nothing_back(&path, &two).expect("the record can be written");
        assert_eq!(
            fs::read_to_string(&path).expect("the record can be read"),
            r#"{"v":1,"host":"builder","configuration":"Release","built":["one","two"]}"#
        );
        v1::write_nothing_back(&path, &release_record("builder")).expect("the record can be written");
        assert_eq!(
            fs::read_to_string(&path).expect("the record can be read"),
            r#"{"v":1,"host":"builder","configuration":"Release"}"#,
            "an empty list is left out"
        );
        fs::remove_dir_all(&folder).expect("the folder can be removed");
    }

    #[test]
    fn a_key_is_added_once_under_the_record_settings_and_never_past_the_cap() {
        let folder = scratch("record-add");
        let path = folder.join("app-1a2b3c4d.nothing-back");
        let release = BuildSettings {
            configuration: Some("release".to_owned()),
            ..BuildSettings::default()
        };
        let debug = BuildSettings {
            configuration: Some("Debug".to_owned()),
            ..BuildSettings::default()
        };
        let text = || fs::read_to_string(&path).expect("the record can be read");

        assert_eq!(add_built(&path, "one", &release), Ok(()), "no record");
        assert!(!path.exists(), "no record is written for an add");
        v1::write_nothing_back(&path, &release_record("builder")).expect("the record can be written");
        let added = r#"{"v":1,"host":"builder","configuration":"Release","built":["one"]}"#;
        assert_eq!(add_built(&path, "one", &release), Ok(()));
        assert_eq!(text(), added);
        assert_eq!(add_built(&path, "one", &release), Ok(()));
        assert_eq!(text(), added, "a key already listed is not added twice");
        assert_eq!(add_built(&path, "two", &debug), Ok(()));
        assert_eq!(text(), added, "another configuration adds nothing");

        fs::write(&path, r#"{"v":1}"#).expect("the record can be written");
        assert_eq!(add_built(&path, "one", &BuildSettings::default()), Ok(()));
        assert_eq!(text(), r#"{"v":1}"#, "a record not of its format stands as it is");

        let full = v1::NothingBackRecord {
            built: vec!["x".repeat(4000)],
            ..release_record("builder")
        };
        v1::write_nothing_back(&path, &full).expect("the record can be written");
        let before = text();
        assert_eq!(
            add_built(&path, &"y".repeat(100), &release),
            Err(format!("gate: cannot add to {}: the record is full", path.display()))
        );
        assert_eq!(text(), before, "a full record is left as it is");
        fs::remove_dir_all(&folder).expect("the folder can be removed");
    }

    /// The settings `-c configuration`, `-f framework` and `-r runtime` set, each `None` for an empty one.
    fn set(configuration: &str, framework: &str, runtime: &str) -> BuildSettings {
        let value = |text: &str| Some(text.to_owned()).filter(|text| !text.is_empty());
        BuildSettings {
            configuration: value(configuration),
            framework: value(framework),
            runtime: value(runtime),
        }
    }

    #[test]
    fn a_missing_or_malformed_built_here_record_reads_as_empty() {
        let folder = scratch("built-here-read");
        let path = folder.join("app.built-here");

        assert_eq!(read_built_here(&path), v1::BuiltHereRecord::default(), "missing");
        for text in ["not json", r#"{"v":1,"projects":[]}"#, r#"{"projects":{"one":{}}}"#] {
            fs::write(&path, text).expect("the record can be written");
            assert_eq!(read_built_here(&path), v1::BuiltHereRecord::default(), "{text}");
        }
        fs::remove_dir_all(&folder).expect("the folder can be removed");
    }

    #[test]
    fn two_projects_built_here_under_different_settings_are_both_kept() {
        let folder = scratch("built-here-two");
        let path = folder.join("remote").join("app.built-here");

        assert_eq!(record_built_here(&path, &["one".to_owned()], &set("Release", "", "")), Ok(None));
        assert_eq!(record_built_here(&path, &["two".to_owned()], &set("Debug", "net10.0", "")), Ok(None));
        let record = read_built_here(&path);
        fs::remove_dir_all(&folder).expect("the folder can be removed");

        assert!(entry_stands(&record, "one", &set("release", "", "")));
        assert!(entry_stands(&record, "two", &set("Debug", "net10.0", "")));
        assert_eq!(record.projects.len(), 2, "{record:?}");
    }

    #[test]
    fn a_project_built_here_again_takes_its_new_settings_and_a_malformed_record_is_written_over() {
        let folder = scratch("built-here-again");
        let path = folder.join("app.built-here");
        fs::write(&path, "not json").expect("the record can be written");

        assert_eq!(record_built_here(&path, &["one".to_owned()], &set("Release", "", "")), Ok(None));
        assert_eq!(record_built_here(&path, &["one".to_owned()], &set("Debug", "", "")), Ok(None));
        let text = fs::read_to_string(&path).expect("the record can be read");
        fs::remove_dir_all(&folder).expect("the folder can be removed");

        assert_eq!(text, r#"{"v":1,"projects":{"one":{"configuration":"Debug","seq":2}}}"#);
    }

    #[test]
    fn clearing_removes_the_whole_record() {
        let folder = scratch("built-here-clear");
        let path = folder.join("app.built-here");
        assert_eq!(
            record_built_here(&path, &["one".to_owned(), "two".to_owned()], &set("", "", "")),
            Ok(None)
        );

        assert_eq!(clear_built_here(&path), Ok(()));
        let left = path.exists();
        assert_eq!(clear_built_here(&path), Ok(()), "no record to remove");
        fs::remove_dir_all(&folder).expect("the folder can be removed");

        assert!(!left, "every entry goes with the record");
    }

    /// The records of the work-folder key `app` under the state root `state`, the built-here one written with the entry
    /// `one`: the nothing-back record's path, not written, and the built-here record's.
    fn routed_records(state: &Path) -> (PathBuf, PathBuf) {
        let built_here = v1::built_here_path(state, "app");
        assert_eq!(record_built_here(&built_here, &["one".to_owned()], &set("Release", "", "")), Ok(None));
        (v1::nothing_back_path(state, "app"), built_here)
    }

    #[test]
    fn a_routed_build_empties_the_built_list_and_keeps_the_record_s_host_and_settings() {
        let folder = scratch("routed-empties");
        let (nothing_back, built_here) = routed_records(&folder);
        let listed = v1::NothingBackRecord {
            framework: Some("net10.0".to_owned()),
            runtime: Some("win-x64".to_owned()),
            built: vec!["one".to_owned(), "two".to_owned()],
            ..release_record("builder")
        };
        v1::write_nothing_back(&nothing_back, &listed).expect("the record can be written");

        let cleared = clear_for_routed_build(&folder, "app");
        let text = fs::read_to_string(&nothing_back).expect("the record can be read");
        let left = built_here.exists();
        fs::remove_dir_all(&folder).expect("the folder can be removed");

        assert_eq!(cleared, Ok(()));
        assert_eq!(
            text,
            r#"{"v":1,"host":"builder","configuration":"Release","framework":"net10.0","runtime":"win-x64"}"#
        );
        assert!(!left, "the built-here record goes too");
    }

    #[test]
    fn a_routed_build_writes_no_nothing_back_record_when_there_is_none() {
        let folder = scratch("routed-no-record");
        let (nothing_back, built_here) = routed_records(&folder);

        let cleared = clear_for_routed_build(&folder, "app");
        let left = [nothing_back.exists(), built_here.exists()];
        fs::remove_dir_all(&folder).expect("the folder can be removed");

        assert_eq!(cleared, Ok(()));
        assert_eq!(left, [false; 2]);
    }

    /// Each record is held open without delete sharing, so a rewrite, which moves a new file over it, would fail.
    #[test]
    fn a_routed_build_leaves_a_record_with_an_empty_list_or_not_of_its_format_unwritten() {
        let folder = scratch("routed-unwritten");
        for text in [
            r#"{"v":1,"host":"builder","configuration":"Release"}"#,
            r#"{"v":1,"built":["one"]}"#,
            "not json",
        ] {
            let (nothing_back, built_here) = routed_records(&folder);
            fs::write(&nothing_back, text).expect("the record can be written");
            let held = held_without_delete(&nothing_back);

            assert_eq!(clear_for_routed_build(&folder, "app"), Ok(()), "{text}");
            drop(held);
            assert_eq!(fs::read_to_string(&nothing_back).expect("the record can be read"), text);
            assert!(!built_here.exists(), "{text}");
        }
        fs::remove_dir_all(&folder).expect("the folder can be removed");
    }

    #[test]
    fn a_built_list_that_cannot_be_emptied_refuses_the_routed_build_and_leaves_both_records() {
        let folder = scratch("routed-unwritable");
        let (nothing_back, built_here) = routed_records(&folder);
        let text = r#"{"v":1,"host":"builder","built":["one"]}"#;
        fs::write(&nothing_back, text).expect("the record can be written");
        let held = held_without_delete(&nothing_back);

        let cleared = clear_for_routed_build(&folder, "app");
        drop(held);
        let after = fs::read_to_string(&nothing_back).expect("the record can be read");
        let left = built_here.exists();
        fs::remove_dir_all(&folder).expect("the folder can be removed");

        let line = cleared.expect_err("the record cannot be written");
        assert!(
            line.starts_with("gate: remote build not sent: cannot empty the nothing-back record's built list: "),
            "{line}"
        );
        assert_eq!(after, text);
        assert!(left, "the built-here record still stands");
    }

    /// The file at `path` held open with others let read and write it but not delete it or move a file over it.
    fn held_without_delete(path: &Path) -> fs::File {
        const FILE_SHARE_READ_WRITE: u32 = 0x1 | 0x2;
        fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ_WRITE)
            .open(path)
            .expect("the record can be held")
    }

    #[test]
    fn a_solution_s_keys_count_parent_entries_inside_the_worktree_and_drop_those_outside() {
        let root = scratch("solution-keys-parent");
        let solution = root.join("src").join("All.sln");
        fs::create_dir_all(solution.parent().expect("the solution has a folder")).expect("the folder can be made");
        let line = |name: &str, path: &str| {
            format!("Project(\"{{FAE04EC0-301F-11D3-BF4B-00C04F79EFBC}}\") = \"{name}\", \"{path}\", \"{{1}}\"\r\nEndProject\r\n")
        };
        let text = [
            line("App", r"App\App.csproj"),
            line("Lib", r"..\lib\Lib.csproj"),
            line("Out", r"..\..\Out\Out.csproj"),
        ]
        .concat();
        fs::write(&solution, text).expect("the solution can be written");

        let keys = solution_keys(&solution, &root, &root);
        fs::remove_dir_all(&root).expect("the folder can be removed");

        assert_eq!(keys, Some(vec!["lib".to_owned(), "src/app".to_owned()]));
    }

    /// The length of the text of the built-here record at `path`.
    fn record_length(path: &Path) -> u64 {
        fs::metadata(path).expect("the record is there").len()
    }

    #[test]
    fn a_record_past_its_cap_drops_the_entry_of_the_smallest_seq_not_the_smallest_key() {
        let folder = scratch("built-here-trim-seq");
        let path = folder.join("app.built-here");
        fs::write(&path, r#"{"v":1,"projects":{"aaa":{"seq":2},"bbb":{"seq":3},"zzz":{"seq":1}}}"#).expect("the record can be written");
        let cap = record_length(&path);

        let trimmed = record_built_here_capped(&path, &["new".to_owned()], &set("", "", ""), cap);
        let text = fs::read_to_string(&path).expect("the record can be read");
        fs::remove_dir_all(&folder).expect("the folder can be removed");

        assert_eq!(trimmed, Ok(Some(3)));
        assert_eq!(text, r#"{"v":1,"projects":{"aaa":{"seq":2},"bbb":{"seq":3},"new":{"seq":4}}}"#);
    }

    #[test]
    fn an_entry_written_again_takes_the_newest_seq_and_outlives_the_next_trim() {
        let folder = scratch("built-here-trim-updated");
        let path = folder.join("app.built-here");
        fs::write(&path, r#"{"v":1,"projects":{"aaa":{"seq":1},"bbb":{"seq":2}}}"#).expect("the record can be written");
        let cap = record_length(&path);

        let again = record_built_here_capped(&path, &["aaa".to_owned()], &set("", "", ""), cap);
        let trimmed = record_built_here_capped(&path, &["ccc".to_owned()], &set("", "", ""), cap);
        let text = fs::read_to_string(&path).expect("the record can be read");
        fs::remove_dir_all(&folder).expect("the folder can be removed");

        assert_eq!(again, Ok(None), "the same length, so no trim");
        assert_eq!(trimmed, Ok(Some(2)));
        assert_eq!(text, r#"{"v":1,"projects":{"aaa":{"seq":3},"ccc":{"seq":4}}}"#);
    }

    #[test]
    fn an_entry_without_a_seq_reads_as_the_oldest() {
        let folder = scratch("built-here-trim-no-seq");
        let path = folder.join("app.built-here");
        fs::write(&path, r#"{"v":1,"projects":{"aaa":{"seq":1},"zzz":{}}}"#).expect("the record can be written");
        // `,"bbb":{"seq":2}` adds 16 bytes and `,"zzz":{}` takes 9 away.
        let cap = record_length(&path) + 7;

        let trimmed = record_built_here_capped(&path, &["bbb".to_owned()], &set("", "", ""), cap);
        let text = fs::read_to_string(&path).expect("the record can be read");
        fs::remove_dir_all(&folder).expect("the folder can be removed");

        assert_eq!(trimmed, Ok(Some(2)));
        assert_eq!(text, r#"{"v":1,"projects":{"aaa":{"seq":1},"bbb":{"seq":2}}}"#);
    }

    #[test]
    fn written_entries_that_alone_pass_the_cap_write_nothing() {
        let folder = scratch("built-here-trim-over");
        let path = folder.join("app.built-here");
        fs::write(&path, r#"{"v":1,"projects":{"aaa":{"seq":1}}}"#).expect("the record can be written");

        let over = record_built_here_capped(&path, &["a-long-project-key".to_owned()], &set("", "", ""), 20);
        let text = fs::read_to_string(&path).expect("the record can be read");
        fs::remove_dir_all(&folder).expect("the folder can be removed");

        assert_eq!(over, Err("gate: built-here record not written: entry over 20 bytes".to_owned()));
        assert_eq!(text, r#"{"v":1,"projects":{"aaa":{"seq":1}}}"#, "left as it was");
    }

    #[test]
    fn the_last_build_ran_here_only_under_the_same_settings() {
        let record = v1::BuiltHereRecord {
            projects: [(
                "one".to_owned(),
                v1::BuiltHereSettings {
                    configuration: Some("Release".to_owned()),
                    framework: Some("net10.0".to_owned()),
                    runtime: Some("win-x64".to_owned()),
                    seq: 1,
                },
            )]
            .into_iter()
            .collect(),
        };
        let entry = |project: &str, settings: BuildSettings| entry_stands(&record, project, &settings);

        assert!(entry("one", set("RELEASE", "net10.0", "win-x64")));
        assert!(!entry("one", set("Debug", "net10.0", "win-x64")), "configuration");
        assert!(!entry("one", set("Release", "net9.0", "win-x64")), "framework");
        assert!(!entry("one", set("Release", "net10.0", "")), "runtime");
        assert!(!entry("two", set("Release", "net10.0", "win-x64")), "a project with no entry");
    }

    #[test]
    fn a_project_key_is_its_folder_below_the_worktree_root_lower_cased() {
        let root = Path::new(r"X:\dev\app");
        let key = |project: &str, folder: &Path| project_key(project, folder, root);

        assert_eq!(key("tools/App/App.csproj", root).as_deref(), Some("tools/app"), "a project file");
        assert_eq!(key(r"tools\App", root).as_deref(), Some("tools/app"), "its folder");
        assert_eq!(key("./a/../b", root).as_deref(), Some("b"), ". and .. resolved");
        assert_eq!(key("One/One.CsProj", root).as_deref(), Some("one"), "letter case");
        assert_eq!(key("App.fsproj", root).as_deref(), Some("."), "a project at the root");
        assert_eq!(
            key("../lib/Lib.vbproj", &root.join("sub")).as_deref(),
            Some("lib"),
            "read against the folder"
        );
        assert_eq!(
            project_key("tools/App", root, Path::new("x:/DEV/app/")).as_deref(),
            Some("tools/app"),
            "the root as git spells it"
        );
        assert_eq!(key("../other/Other.csproj", root), None, "outside the worktree");
        assert_eq!(key(r"X:\dev\app2\A.csproj", root), None, "a folder whose name starts with the root's");
        assert_eq!(key(r"Y:\app\A.csproj", root), None, "another drive");
    }

    #[test]
    fn a_junction_at_the_record_name_counts_as_a_record() {
        let folder = scratch("record-junction");
        let target = folder.join("elsewhere");
        fs::create_dir_all(&target).expect("the target can be made");
        let path = folder.join("app-1a2b3c4d.nothing-back");
        junction(&path, &target);

        assert!(!matches!(read_record(&path), Ok(None)), "a junction is not read as no record");
        fs::remove_dir(&path).expect("the junction can be removed");
        fs::remove_dir_all(&folder).expect("the folder can be removed");
    }

    #[test]
    fn the_record_reason_wins_and_the_assets_are_looked_for_only_without_a_record() {
        let mut asked = false;
        let builder = Some(NothingBack {
            host: Some("builder".to_owned()),
            settings: BuildSettings::default(),
            built: Vec::new(),
        });
        let reason = drop_reason(builder, || {
            asked = true;
            Some("app/App.csproj".to_owned())
        });
        assert_eq!(reason.as_deref(), Some("the last build ran on builder and brought nothing back"));
        assert!(!asked, "a record's reason needs no project listing");
        let unknown = NothingBack {
            host: None,
            settings: BuildSettings::default(),
            built: Vec::new(),
        };
        assert_eq!(
            drop_reason(Some(unknown), || None).as_deref(),
            Some("the last build ran on the builder and brought nothing back")
        );
        assert_eq!(
            drop_reason(None, || Some("app/App.csproj".to_owned())).as_deref(),
            Some(r"app/App.csproj has no obj\project.assets.json here")
        );
        assert_eq!(drop_reason(None, || None), None, "nothing to drop for");
    }

    #[test]
    fn the_first_listed_project_on_disk_without_an_assets_file_is_named() {
        let root = scratch("assets");
        project(&root, "a/A.csproj", true);
        project(&root, "b/c/C.fsproj", false);
        project(&root, "Root.vbproj", false);

        assert_eq!(
            first_without_assets(&root, b"a/A.csproj\0b/c/C.fsproj\0Root.vbproj\0").as_deref(),
            Some("b/c/C.fsproj")
        );
        assert_eq!(first_without_assets(&root, b"a/A.csproj\0"), None, "every project restored");
        assert_eq!(first_without_assets(&root, b""), None, "no project");
        assert_eq!(first_without_assets(&root, b"Root.vbproj\0").as_deref(), Some("Root.vbproj"));
        assert_eq!(
            first_without_assets(&root, b"gone/Gone.csproj\0a/A.csproj\0"),
            None,
            "a project missing on disk"
        );
        assert_eq!(
            first_without_assets(&root, b"../b/c/C.fsproj\0b/../b/c/C.fsproj\0"),
            None,
            "a part that is not a name"
        );
        fs::write(root.join("obj").join("project.assets.json"), "{}").expect("an assets file can be written");
        assert_eq!(first_without_assets(&root, b"Root.vbproj\0"), None, "a project at the root");
        fs::remove_dir_all(&root).expect("the folder can be removed");
    }

    #[test]
    fn a_build_file_naming_a_property_that_moves_the_assets_skips_the_check() {
        let root = scratch("moved");
        assert_eq!(moves_intermediates(&root), Ok(false), "no build file");
        fs::write(
            root.join("Directory.Build.props"),
            "<Project><PropertyGroup><Nullable>enable</Nullable></PropertyGroup></Project>",
        )
        .expect("the props file can be written");
        assert_eq!(moves_intermediates(&root), Ok(false), "a build file moving nothing");
        for property in [
            "UseArtifactsOutput",
            "artifactspath",
            "BaseIntermediateOutputPath",
            "MSBuildProjectExtensionsPath",
        ] {
            fs::write(
                root.join("Directory.Build.targets"),
                format!("<Project><PropertyGroup><{property}>x</{property}>"),
            )
            .expect("the targets file can be written");
            assert_eq!(moves_intermediates(&root), Ok(true), "{property}");
        }
        fs::remove_dir_all(&root).expect("the folder can be removed");
    }

    #[test]
    fn a_build_file_that_is_a_junction_or_too_large_cannot_be_told() {
        let root = scratch("moved-unread");
        let target = root.join("elsewhere");
        fs::create_dir_all(&target).expect("the target can be made");
        junction(&root.join("Directory.Build.props"), &target);
        let linked = moves_intermediates(&root).expect_err("a junction is not read");
        assert!(linked.starts_with("cannot read "), "{linked}");
        fs::remove_dir(root.join("Directory.Build.props")).expect("the junction can be removed");

        fs::write(root.join("Directory.Build.targets"), " ".repeat((1 << 20) + 1)).expect("a large file can be written");
        let large = moves_intermediates(&root).expect_err("a file over 1 MiB is not read");
        assert!(large.ends_with("it is larger than 1 MiB"), "{large}");
        fs::write(root.join("Directory.Build.targets"), " ".repeat(1 << 20)).expect("a file of 1 MiB can be written");
        assert_eq!(moves_intermediates(&root), Ok(false), "a file of 1 MiB is read");
        fs::remove_dir_all(&root).expect("the folder can be removed");
    }

    #[test]
    fn a_solution_lists_its_project_files_relative_to_its_folder() {
        let sln = "Project(\"{FAE04EC0}\") = \"App\", \"app\\App.csproj\", \"{1}\"\r\nEndProject\r\n\
                   Project(\"{2150E333}\") = \"docs\", \"docs\", \"{2}\"\r\nEndProject\r\n";
        assert_eq!(
            solution_projects(Path::new("src/All.sln"), sln),
            [Path::new("src").join(r"app\App.csproj")]
        );
        let slnx = "<Solution>\n  <Folder Name=\"/x/\">\n    <Project Path=\"lib/Lib.fsproj\" />\n  </Folder>\n  \
                    <Project Path=\"app/App.csproj\" Type=\"C#\" />\n  <Properties Name=\"Path=x.csproj\" />\n  \
                    <Project Type='C#' Path='one/One.csproj' />\n  <Project DisplayPath=\"no/No.csproj\" />\n</Solution>\n";
        assert_eq!(
            solution_projects(Path::new("All.slnx"), slnx),
            [
                Path::new("").join("lib/Lib.fsproj"),
                Path::new("").join("app/App.csproj"),
                Path::new("").join("one/One.csproj")
            ]
        );
        let slnf = r#"{"solution": {"path": "src\\All.sln", "projects": ["app\\App.csproj", "docs"]}}"#;
        assert_eq!(
            solution_projects(Path::new("filters/Some.slnf"), slnf),
            [Path::new("filters").join(r"src").join(r"app\App.csproj")]
        );
        assert_eq!(solution_projects(Path::new("Bad.slnf"), "not JSON"), Vec::<PathBuf>::new());
    }

    #[test]
    fn a_solution_entry_that_is_not_plain_names_is_skipped() {
        let entry = |path: &str| format!("Project(\"{{FAE04EC0}}\") = \"P\", \"{path}\", \"{{1}}\"\r\nEndProject\r\n");
        for path in [
            r"..\..\x.csproj",
            r"app\..\..\x.csproj",
            r".\x.csproj",
            r"C:\x.csproj",
            r"C:x.csproj",
            r"\x.csproj",
            r"\\server\share\x.csproj",
        ] {
            assert_eq!(solution_projects(Path::new("All.sln"), &entry(path)), Vec::<PathBuf>::new(), "{path}");
        }
        for path in [r"..\All.sln", r"C:\All.sln", r"\\server\share\All.sln"] {
            let slnf = serde_json::json!({ "solution": { "path": path, "projects": ["app\\App.csproj"] } }).to_string();
            assert_eq!(solution_projects(Path::new("Some.slnf"), &slnf), Vec::<PathBuf>::new(), "{path}");
        }
    }

    #[test]
    fn a_named_project_or_solution_is_checked_alone_and_only_inside_the_worktree() {
        let root = scratch("named");
        project(&root, "app/App.csproj", false);
        project(&root, "lib/Lib.csproj", true);
        let sln = |entry: &str| format!("Project(\"{{FAE04EC0}}\") = \"P\", \"{entry}\", \"{{1}}\"\r\nEndProject\r\n");
        fs::write(root.join("Lib.sln"), sln(r"lib\Lib.csproj")).expect("the solution can be written");
        fs::write(root.join("App.sln"), sln(r"app\App.csproj")).expect("the solution can be written");
        let inner = root.join("inner");
        fs::create_dir_all(&inner).expect("the inner worktree can be made");
        let named = |target: DotnetTarget, root: &Path| named_without_assets(&target, root).expect("the target can be checked");
        let at = |name: &str| shown(&root.join(name));

        assert_eq!(named(DotnetTarget::Project(at("lib/Lib.csproj")), &root), None);
        assert_eq!(named(DotnetTarget::Project(at("app")), &root), Some(slashed_at(&root, "app")));
        assert_eq!(
            named(DotnetTarget::Project(at("app/App.csproj")), &root),
            Some(slashed_at(&root, "app/App.csproj"))
        );
        assert_eq!(
            named(DotnetTarget::Project(at("gone/Gone.csproj")), &root),
            None,
            "a project missing on disk"
        );
        assert_eq!(named(DotnetTarget::Solution(at("Lib.sln")), &root), None);
        assert_eq!(
            named(DotnetTarget::Solution(at("App.sln")), &root),
            Some(slashed_at(&root, "app/App.csproj"))
        );
        assert_eq!(
            named(DotnetTarget::Solution(at("App.sln")), &inner),
            None,
            "a listed project outside the worktree is skipped"
        );
        assert!(
            named_without_assets(&DotnetTarget::Solution(at("Gone.sln")), &root).is_err(),
            "a solution that cannot be read"
        );
        fs::write(root.join("Large.sln"), " ".repeat((1 << 20) + 1)).expect("a large solution can be written");
        let large = named_without_assets(&DotnetTarget::Solution(at("Large.sln")), &root).expect_err("a solution over 1 MiB");
        assert!(large.ends_with("it is larger than 1 MiB"), "{large}");
        fs::remove_dir_all(&root).expect("the folder can be removed");
    }

    #[test]
    fn a_solution_named_through_another_spelling_of_the_worktree_is_checked() {
        let root = scratch("spelled");
        project(&root, "app/App.csproj", false);
        let sln = "Project(\"{FAE04EC0}\") = \"App\", \"app\\App.csproj\", \"{1}\"\r\nEndProject\r\n";
        fs::write(root.join("App.sln"), sln).expect("the solution can be written");
        let spelled = scratch("spelled-link");
        fs::remove_dir(&spelled).expect("the link's place can be cleared");
        junction(&spelled, &root);

        let found = named_without_assets(&DotnetTarget::Solution(shown(&spelled.join("App.sln"))), &root);

        fs::remove_dir(&spelled).expect("the junction can be removed");
        fs::remove_dir_all(&root).expect("the folder can be removed");
        assert_eq!(
            found,
            Ok(Some(slashed_at(&spelled, "app/App.csproj"))),
            "the worktree as git names it, the solution named through a link to it"
        );
    }

    #[test]
    fn a_path_a_line_names_has_its_control_characters_escaped() {
        let error = named_without_assets(&DotnetTarget::Solution("x\u{1b}[31m\u{7}.sln".to_owned()), Path::new("C:\\"))
            .expect_err("no such solution can be read");
        assert!(error.starts_with(r"cannot read x\u{1b}[31m\u{7}.sln: "), "{error}");
        assert!(!error.contains(['\u{1b}', '\u{7}']), "{error:?}");
    }

    /// A worktree holding the project `tests/App/App.csproj` and empty build files at the root and in `tests/`, with
    /// `text` written over the file `name` below it.
    fn output_case(case: &str, name: &str, text: &str) -> PathBuf {
        let root = scratch(case);
        project(&root, "tests/App/App.csproj", false);
        for build in ["Directory.Build.props", "tests/Directory.Build.targets"] {
            fs::write(root.join(build), "<Project />").expect("a build file can be written");
        }
        fs::write(root.join(name), text).expect("the file can be written");
        root
    }

    /// Whether the build files of the project `tests/App/App.csproj` in the worktree at `root` move its output, read of
    /// the named project file and of its folder alone.
    fn moved(root: &Path) -> (Result<bool, String>, Result<bool, String>) {
        (
            moves_output(root, "tests/App/", Some("App.csproj"), false),
            moves_output(root, "tests/App/", None, false),
        )
    }

    #[test]
    fn the_project_file_naming_an_output_property_moves_the_output() {
        let root = output_case(
            "output-project",
            "tests/App/App.csproj",
            "<Project><PropertyGroup><OutDir>x</OutDir></PropertyGroup></Project>",
        );
        assert_eq!(moved(&root), (Ok(true), Ok(true)), "the file named, and the one the folder holds");
        fs::write(root.join("tests/App/App.csproj"), "<Project />").expect("the project can be rewritten");
        assert_eq!(moved(&root), (Ok(false), Ok(false)), "nothing moves it");
        fs::remove_dir_all(&root).expect("the folder can be removed");
    }

    #[test]
    fn a_nested_directory_build_file_naming_an_output_property_moves_the_output() {
        let root = output_case(
            "output-nested",
            "tests/Directory.Build.props",
            "<Project><PropertyGroup><Platform>x64</Platform></PropertyGroup></Project>",
        );
        assert_eq!(moved(&root), (Ok(true), Ok(true)));
        fs::remove_dir_all(&root).expect("the folder can be removed");
    }

    #[test]
    fn a_platform_moves_the_output_only_as_a_whole_word() {
        let project = "tests/App/App.csproj";
        let root = output_case("output-platform", project, "<Project />");
        let moves = |properties: &str| {
            let text = format!("<Project><PropertyGroup>{properties}</PropertyGroup></Project>");
            fs::write(root.join(project), text).expect("the project can be rewritten");
            moved(&root).0
        };
        let read = [
            "<UseMicrosoftTestingPlatformRunner>true</UseMicrosoftTestingPlatformRunner>",
            "<TestingPlatformDotnetTestSupport>true</TestingPlatformDotnetTestSupport>",
            "<PlatformTarget>x64</PlatformTarget>",
            "<platform>x64</platform>",
            "<PlatformName>x64</PlatformName>",
            "<Platforms>x64;ARM64</Platforms>",
            "<DebugType Condition=\"'$(Platform)' == 'x64'\">full</DebugType>",
        ]
        .map(moves);
        fs::remove_dir_all(&root).expect("the folder can be removed");

        assert_eq!(read, [Ok(false), Ok(false), Ok(false), Ok(true), Ok(true), Ok(true), Ok(true)]);
    }

    #[test]
    fn a_build_file_setting_the_configuration_moves_only_a_build_that_sets_none() {
        let props = "Directory.Build.props";
        let root = output_case(
            "output-configuration",
            props,
            "<Project><PropertyGroup><Configuration>Release</Configuration></PropertyGroup></Project>",
        );
        let set = moves_output(&root, "tests/App/", Some("App.csproj"), true);
        let named = moves_output(&root, "tests/App/", Some("App.csproj"), false);
        let condition = "<Project><PropertyGroup Condition=\"'$(Configuration)' == 'Debug'\"><DebugType>full</DebugType></PropertyGroup></Project>";
        fs::write(root.join(props), condition).expect("the build file can be rewritten");
        let read = moves_output(&root, "tests/App/", Some("App.csproj"), true);
        fs::remove_dir_all(&root).expect("the folder can be removed");

        assert_eq!(set, Ok(true), "the build file sets the configuration a build setting none takes");
        assert_eq!(named, Ok(false), "a configuration the words set is not looked for");
        assert_eq!(read, Ok(false), "a condition only reads it");
    }

    #[test]
    fn the_root_directory_build_file_naming_an_output_property_moves_the_output() {
        let root = output_case(
            "output-root",
            "Directory.Build.props",
            "<Project><PropertyGroup><OutputPath>x</OutputPath></PropertyGroup></Project>",
        );
        assert_eq!(moved(&root), (Ok(true), Ok(true)));
        fs::remove_dir_all(&root).expect("the folder can be removed");
    }

    #[test]
    fn a_build_file_that_cannot_be_read_says_why() {
        let root = output_case("output-unreadable", "tests/Directory.Build.targets", "<Project />");
        fs::remove_file(root.join("tests/Directory.Build.targets")).expect("the file can be removed");
        fs::create_dir(root.join("tests/Directory.Build.targets")).expect("a folder can stand at its name");
        let (named, _) = moved(&root);
        fs::remove_dir_all(&root).expect("the folder can be removed");
        let why = named.expect_err("a folder at a build file's name cannot be read");
        assert!(why.starts_with("cannot read ") && why.contains("Directory.Build.targets"), "{why}");
    }

    #[test]
    fn the_worktree_is_the_root_line_and_the_prefix_line() {
        let parsed = |text: &str| parse_worktree(text).map(|worktree| (worktree.root, worktree.prefix));
        assert_eq!(parsed("C:/w\nsub/dir/\n"), Some(("C:/w".to_owned(), "sub/dir/".to_owned())));
        assert_eq!(parsed("C:/w\r\n\r\n"), Some(("C:/w".to_owned(), String::new())), "at the root");
        assert_eq!(parsed("C:/w"), Some(("C:/w".to_owned(), String::new())), "no prefix line");
        assert_eq!(parsed("\n"), None, "no root");
    }

    fn shown(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    /// `name` under `root`, `/`-separated as a drop line names it.
    fn slashed_at(root: &Path, name: &str) -> String {
        shown(&root.join(name)).replace('\\', "/")
    }
}
