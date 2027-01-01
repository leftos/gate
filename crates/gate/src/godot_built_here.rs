//! The Godot projects of a worktree whose newest known Debug build is this PC's: a passing Debug build here marks its
//! projects in the worktree's record ([`v1::godot_built_here_path`]), a passing routed one removes the marks it saw
//! before it was sent, and the route keeps a play of a marked project here.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use gate_router::{
    BuildTarget, DEFAULT_CONFIGURATION, GodotAhead, GodotRun, build_settings, builds_in_place, godot_run, is_godot_build, sdk_build_target,
    work_folder_key,
};
use gate_state::{StateRoot, v1};

use crate::no_build::{self, project_key};
use crate::remote::{hold_records, payload};

/// The file that makes a folder a Godot project's.
const PROJECT_FILE: &str = "project.godot";
/// Where Godot puts a project's Debug build, below its folder, and loads it from.
const DEBUG_BIN: &str = ".godot/mono/temp/bin/Debug";

/// The marks a routed build saw before it was sent: each of its projects that had one, by its key, with the mark's nonce.
#[derive(Debug, Default)]
pub(crate) struct Seen(BTreeMap<String, String>);

/// Whether the command `words` may make the Debug build of a Godot project: Godot's own build, or a dotnet build in place
/// that sets no configuration or Debug. Asked before the worktree is looked for.
pub(crate) fn may_build_debug(words: &[String]) -> bool {
    is_godot_build(words) || dotnet_builds_debug(words)
}

/// Whether `words` are a dotnet build the built-here record takes, its configuration unset or Debug.
fn dotnet_builds_debug(words: &[String]) -> bool {
    let target = sdk_build_target(words).filter(|_| builds_in_place(words));
    let takes = target.is_some_and(|target| target != BuildTarget::Other || no_build::names_project(words));
    takes
        && build_settings(words)
            .configuration
            .is_none_or(|set| set.eq_ignore_ascii_case(DEFAULT_CONFIGURATION))
}

/// The keys ([`project_key`]) of the Godot projects, each a folder holding a [`PROJECT_FILE`], whose Debug build the
/// command `words` makes in the worktree at `root`, run in its folder `prefix`; none for any other command.
pub(crate) fn debug_built(words: &[String], root: &str, prefix: &str) -> Vec<String> {
    let root = Path::new(root);
    let mut projects = match godot_run(words, prefix) {
        Some(GodotRun::Build { folder }) => project_key(&folder, root, root).into_iter().collect(),
        None if dotnet_builds_debug(words) => no_build::built_projects(words, root).map_or_default(|(_, projects)| projects),
        Some(GodotRun::Play { .. }) | None => Vec::new(),
    };
    projects.retain(|project| root.join(project).join(PROJECT_FILE).is_file());
    projects
}

/// Marks each of `projects` ([`debug_built`]) with a nonce of its own in the record of the worktree whose own work-folder
/// key is `base`, under the state root `state`; no project writes nothing.
///
/// # Errors
///
/// The line saying why the record cannot be read or written; one that cannot be read is left as it is, since it may hold
/// another project's mark.
pub(crate) fn mark(state: &StateRoot, dir: &Path, base: &str, projects: &[String]) -> Result<(), String> {
    if projects.is_empty() {
        return Ok(());
    }
    let path = v1::godot_built_here_path(dir, base);
    let _records = hold_records(state, base)?;
    let mut record = read(&path)?;
    for project in projects {
        record.projects.insert(project.clone(), payload::run_nonce());
    }
    write(&path, &record)
}

/// The marks of `projects` ([`debug_built`]) now, in the record of the worktree of `base`: what a routed build that passes
/// may remove.
///
/// # Errors
///
/// The line saying why the record cannot be read.
pub(crate) fn seen(dir: &Path, base: &str, projects: &[String]) -> Result<Seen, String> {
    if projects.is_empty() {
        return Ok(Seen::default());
    }
    let mut record = read(&v1::godot_built_here_path(dir, base))?;
    record.projects.retain(|project, _| projects.contains(project));
    Ok(Seen(record.projects))
}

/// Removes each mark of `seen` that still stands as it was seen from the record of the worktree of `base`, and the file
/// with its last mark: a mark made since is a newer build here.
///
/// # Errors
///
/// The line saying why the record cannot be read, written or removed.
pub(crate) fn clear(state: &StateRoot, dir: &Path, base: &str, Seen(seen): &Seen) -> Result<(), String> {
    if seen.is_empty() {
        return Ok(());
    }
    let path = v1::godot_built_here_path(dir, base);
    let _records = hold_records(state, base)?;
    let mut record = read(&path)?;
    record.projects.retain(|project, nonce| seen.get(project) != Some(nonce));
    if !record.projects.is_empty() {
        return write(&path, &record);
    }
    match fs::remove_file(&path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(format!("gate: cannot remove {}: {error}", path.display())),
        _ => Ok(()),
    }
}

/// Why the Debug build on this PC of the Godot project in `folder` of the worktree at `root` is taken for newer than a
/// builder's, by the worktree's record under the state root `dir`, read without its lock; `None` when it has no mark, or
/// this PC holds no such build. A record that cannot be read counts as a mark.
pub(crate) fn ahead(dir: &Path, root: &str, folder: &str) -> Option<GodotAhead> {
    let tree = Path::new(root);
    let project = project_key(folder, tree, tree)?;
    if !tree.join(&project).join(DEBUG_BIN).is_dir() {
        return None;
    }
    let path = v1::godot_built_here_path(dir, &work_folder_key(root));
    match v1::read_godot_built_here(&path) {
        Ok(record) => record.projects.contains_key(&project).then_some(GodotAhead::Marked { project }),
        Err(_) => Some(GodotAhead::Unreadable {
            file: path.to_string_lossy().into_owned(),
            project,
        }),
    }
}

/// The record at `path`, or the line saying why it cannot be read.
fn read(path: &Path) -> Result<v1::GodotBuiltHere, String> {
    v1::read_godot_built_here(path).map_err(|error| format!("gate: cannot read {}: {error}", path.display()))
}

/// Writes `record` at `path`, or the line saying why it cannot be written.
fn write(path: &Path, record: &v1::GodotBuiltHere) -> Result<(), String> {
    v1::write_godot_built_here(path, record).map_err(|error| format!("gate: cannot write {}: {error}", path.display()))
}
