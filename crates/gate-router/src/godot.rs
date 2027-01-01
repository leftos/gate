//! What a Godot command does with the C# build of its project: a play loads the project's Debug build as it finds it, a
//! `--build-solutions` makes it. With it, why a play stays on this PC when this PC's Debug build is the newer one.

use crate::decide::{Facts, LocalReason, Place, build_settings, sets_property};
use crate::escape::escaped;

/// The option whose next word is the project's folder.
const PATH_OPTION: &str = "--path";
/// The option that builds the project's C# solution, always its Debug configuration.
const BUILD_OPTION: &str = "--build-solutions";
/// The start of every export option.
const EXPORT_OPTIONS: &str = "--export-";
/// The words after which the command's words are the game's own.
const GAME_WORDS: [&str; 2] = ["--", "++"];

/// The `MSBuild` properties that put a Godot project's build in another folder or under another name than Godot loads,
/// beside those no build in place sets ([`builds_in_place`](crate::builds_in_place)). Its framework moves nothing, as
/// Godot's SDK leaves it out of the path unless a property here puts it in.
const MOVING_PROPERTIES: [&str; 5] = [
    "GodotProjectDir",
    "UseCurrentRuntimeIdentifier",
    "AppendTargetFrameworkToOutputPath",
    "AssemblyName",
    "TargetName",
];

/// What a Godot command does with its project's Debug build. `folder` is the project's folder, to read against the
/// worktree root: `/`-separated, its `.` and `..` resolved, `.` for the root itself, and absolute when the command names
/// it so.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GodotRun {
    /// Loads it: a scene, a script or an import, whose editor loads it too.
    Play { folder: String },
    /// Makes it.
    Build { folder: String },
}

/// What the command `words`, run in the folder `prefix` below its worktree root (empty at the root), does with a Godot
/// project's Debug build. `None` for a command that is not Godot's own, for an export, which builds assemblies of its
/// own, and for a relative project folder outside the worktree. A wrapper script's words are not read.
#[must_use]
pub fn godot_run(words: &[String], prefix: &str) -> Option<GodotRun> {
    let named = named(words)?;
    let folder = folder_of(prefix, named.path.unwrap_or_default())?;
    Some(if named.builds {
        GodotRun::Build { folder }
    } else {
        GodotRun::Play { folder }
    })
}

/// Whether `words` are a Godot command that builds its project ([`GodotRun::Build`]), wherever the project is: asked
/// before the worktree is looked for.
#[must_use]
pub fn is_godot_build(words: &[String]) -> bool {
    named(words).is_some_and(|named| named.builds)
}

/// Whether the dotnet build in place `words` leaves a Godot project's build where Godot does not load it: its runtime is
/// set, which names a folder below the configuration's, or one of [`MOVING_PROPERTIES`] is.
#[must_use]
pub fn misses_godot_s_build(words: &[String]) -> bool {
    build_settings(words).runtime.is_some() || MOVING_PROPERTIES.iter().any(|name| sets_property(words, name))
}

/// What a Godot command's own words name.
struct Named<'w> {
    /// The value of the last `--path`.
    path: Option<&'w str>,
    builds: bool,
}

/// What the words of a Godot command name, up to the game's own ([`GAME_WORDS`]); `None` for any other command and for
/// an export.
fn named(words: &[String]) -> Option<Named<'_>> {
    let (program, rest) = words.split_first()?;
    if !is_godot(program) {
        return None;
    }
    let mut named = Named { path: None, builds: false };
    let mut own = rest.iter().map(String::as_str).take_while(|word| !GAME_WORDS.contains(word));
    while let Some(word) = own.next() {
        match word {
            PATH_OPTION => named.path = own.next().or(named.path),
            BUILD_OPTION => named.builds = true,
            _ if word.starts_with(EXPORT_OPTIONS) => return None,
            _ => {}
        }
    }
    Some(named)
}

/// Whether `program`, with or without a folder, names Godot: a file stem that is `godot` or starts with `godot_`, in any
/// letter case.
fn is_godot(program: &str) -> bool {
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program).to_ascii_lowercase();
    let stem = name.rsplit_once('.').map_or(name.as_str(), |(stem, _)| stem);
    stem == "godot" || stem.starts_with("godot_")
}

/// The folder `path` names from the folder `prefix` below the worktree root, as [`GodotRun`] gives it; `None` when its
/// `..` lead above the worktree root, or above an absolute path's own.
fn folder_of(prefix: &str, path: &str) -> Option<String> {
    let path = path.replace('\\', "/");
    let has_drive = path.as_bytes().get(1) == Some(&b':');
    let lead = &path[..path.len() - path.trim_start_matches('/').len()];
    let absolute = has_drive || !lead.is_empty();
    let prefix = if absolute { String::new() } else { prefix.replace('\\', "/") };
    let mut parts: Vec<&str> = Vec::new();
    for part in prefix.split('/').chain(path.split('/')) {
        match part {
            "" | "." => {}
            ".." if parts.len() == usize::from(has_drive) => return None,
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    let folder = format!("{lead}{}", parts.join("/"));
    Some(if folder.is_empty() { ".".to_owned() } else { folder })
}

/// Why this PC's Debug build of a Godot project is taken for newer than a builder's ([`Facts::godot_built_here`]).
/// `project` is the project's folder below the worktree root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GodotAhead {
    /// Its last known Debug build ran here.
    Marked { project: String },
    /// The record `file` that would say so cannot be read.
    Unreadable { file: String, project: String },
}

impl GodotAhead {
    /// The reason a play of the project runs here, as its line says it ([`LocalReason::GodotBuiltHere`]).
    pub(crate) fn reason(&self) -> String {
        match self {
            Self::Marked { project } => {
                format!("the last Debug build of {} ran here; the builder's copy is older", escaped(project))
            }
            Self::Unreadable { file, project } => format!(
                "{} cannot be read, so which machine built {} last is not known; delete it to let the play route",
                escaped(file),
                escaped(project)
            ),
        }
    }
}

/// Keeps here the command as `given` when it is a Godot play ([`GodotRun::Play`]) of a project whose Debug build on this
/// PC is newer than a builder's ([`Facts::godot_built_here`]); every other command passes, asking nothing.
///
/// # Errors
///
/// The reason the command stays here.
pub(crate) fn stays_by_build(place: &Place, given: &[String], facts: &dyn Facts) -> Result<(), Option<LocalReason>> {
    let Some(GodotRun::Play { folder }) = godot_run(given, &place.prefix) else {
        return Ok(());
    };
    let ahead = facts.godot_built_here(place, &folder);
    ahead.map_or(Ok(()), |ahead| Err(Some(LocalReason::GodotBuiltHere(ahead))))
}
