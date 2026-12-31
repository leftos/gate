//! The snapshot's tree: its listing, its toolchain manifest and its project files' pins.

use std::path::{Path, PathBuf};

use gate_inputs::lfs::{Blob, Small, is_attributes, is_small_blob};
use gate_router::{Config, escaped};

use super::phases::skipped_listing;
use super::run_call::git_end;
use super::{Attempt, End};
use crate::remote::git::{Git, GitError};
use crate::remote::snapshot::Snapshot;
use crate::remote::toolchain::{self, Manifest, Pin, Version};
use crate::route;

/// What the snapshot's tree gives the parity check, read before the preflight: the git that listed it, the worktree it
/// was asked in, the names of its files and submodules, and its `.gate/toolchain.toml`, `None` when it has none or is
/// a sibling's, which is not read, `Err` with why when it cannot be read or is no regular file, and the Godot versions
/// its project files pin, with a line per file left unread. A sibling's tree gives no manifest and no pins: only the
/// main repository's say what the run needs.
pub(super) struct Tree {
    pub(super) git: Git,
    pub(super) folder: PathBuf,
    pub(super) names: Vec<String>,
    /// The manifest; for a main repository whose tree has none, its copy in the declarations folder this PC's routing
    /// file names, if any ([`Attempt::declared_manifest`]).
    pub(super) manifest: Option<Result<Manifest, String>>,
    /// The full path of the manifest when it is that copy; `None` for the tree's own.
    pub(super) manifest_file: Option<String>,
    /// The `Godot.NET.Sdk` versions its `*.csproj` files name, each version once, in the order the tree lists them.
    pub(super) godot_pins: Vec<Pin>,
    /// One line per project file whose pin could not be read, in the same order.
    pub(super) godot_skips: Vec<String>,
    /// The rust version the main repository's own toolchain file pins ([`Attempt::rust_pin`]); `None` for a sibling's.
    pub(super) rust_pin: Option<Version>,
    /// The main repository's blobs the LFS listing reads, from the same listing; none for a sibling's.
    pub(super) small: Small,
    /// The `/`-separated paths of the main repository's `.gitattributes` files, at any depth, from the same listing;
    /// none for a sibling's.
    pub(super) attributes: Vec<String>,
}

/// The repo's toolchain manifest, as its path at the repo root is spelled.
const MANIFEST_PATH: &str = ".gate/toolchain.toml";
/// The manifest's name in a declarations folder.
const MANIFEST_NAME: &str = "toolchain.toml";

/// One entry of the snapshot's tree as `git ls-tree -l -z` lists one: the mode, the object type (`blob`, `tree` or
/// `commit`), the object id, the size of a blob (`None` for any other entry, which git gives `-`) and the path.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub(super) mode: String,
    pub(super) kind: String,
    pub(super) oid: String,
    pub(super) size: Option<u64>,
    pub(super) path: String,
}

/// The entries of a `git ls-tree -l -z` listing, each `<mode> <type> <oid> <size>\t<path>` ended by a NUL, the size
/// padded with spaces and `-` for an entry that is no blob; `None` when an entry is not of that form.
pub(super) fn entries_of(listing: &str) -> Option<Vec<Entry>> {
    listing
        .split('\0')
        .filter(|record| !record.is_empty())
        .map(|record| {
            let (meta, path) = record.split_once('\t')?;
            let mut parts = meta.split_ascii_whitespace();
            let (mode, kind, oid, size) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
            let size = match size {
                "-" => None,
                size => Some(size.parse().ok()?),
            };
            parts.next().is_none().then(|| Entry {
                mode: mode.to_owned(),
                kind: kind.to_owned(),
                oid: oid.to_owned(),
                size,
                path: path.to_owned(),
            })
        })
        .collect()
}

/// The blobs of the snapshot's tree `entries` the LFS listing reads ([`is_small_blob`]), and whether the tree
/// holds a `.gitattributes` file at any depth.
pub(super) fn small_blobs_of(entries: &[Entry]) -> Small {
    let blobs = entries
        .iter()
        .filter(|entry| entry.size.is_some_and(|size| is_small_blob(&entry.mode, &entry.kind, size)))
        .map(|entry| Blob {
            path: entry.path.clone(),
            id: entry.oid.clone(),
        })
        .collect();
    let attributes = entries.iter().any(|entry| entry.kind == "blob" && is_attributes(&entry.path));
    Small { blobs, attributes }
}

/// The entry among `entries` that is the repo's manifest, its path matched ignoring ASCII case: the one spelled exactly
/// when it is a regular file, else the only match when it is one. `Err` with why for a match that is a submodule, a
/// symbolic link, a folder or another kind of entry, and for two matches that differ only in letter case. `None`
/// when nothing matches.
pub(super) fn manifest_entry(entries: &[Entry]) -> Option<Result<&Entry, String>> {
    let matches: Vec<&Entry> = entries.iter().filter(|entry| entry.path.eq_ignore_ascii_case(MANIFEST_PATH)).collect();
    if let Some(exact) = matches
        .iter()
        .copied()
        .find(|entry| entry.path == MANIFEST_PATH && regular(entry).is_ok())
    {
        return Some(Ok(exact));
    }
    match matches.as_slice() {
        [] => None,
        [only] => Some(regular(only)),
        [first, second, ..] => Some(Err(format!("{} and {} differ only in letter case", first.path, second.path))),
    }
}

/// This PC's routing file, through which the declarations folder is found: `None` when there is none, and when it
/// cannot be used, the line saying why pushed onto `lines`.
fn declarations_config(lines: &mut Vec<String>) -> Option<Config> {
    match route::remote_json_path(std::env::var_os("LOCALAPPDATA").as_deref()).map(|path| route::read_remote_json(&path)) {
        None => None,
        Some(Ok(config)) => config,
        Some(Err(problem)) => {
            lines.push(format!(
                "gate: ignored {}: {}; reading no declarations folder",
                problem.path.display(),
                escaped(&problem.reason)
            ));
            None
        }
    }
}

/// Whether the snapshot's `entries` hold a `.gate` (in any letter case) that is not a folder: the repo's own answer
/// that it has no manifest, so no declarations folder is read for one.
fn gate_is_no_folder(entries: &[Entry]) -> bool {
    entries
        .iter()
        .any(|entry| entry.path.eq_ignore_ascii_case(".gate") && entry.kind != "tree")
}

/// `entry` when it is a regular file, a blob of mode 100644 or 100755; else `Err` with what it is.
fn regular(entry: &Entry) -> Result<&Entry, String> {
    let path = &entry.path;
    match (entry.mode.as_str(), entry.kind.as_str()) {
        ("100644" | "100755", "blob") => Ok(entry),
        ("160000", _) => Err(format!("{path} is a submodule, not a file")),
        ("120000", _) => Err(format!("{path} is a symbolic link, not a file")),
        (_, "tree") => Err(format!("{path} is a folder, not a file")),
        (mode, _) => Err(format!("{path} is not a regular file (mode {mode})")),
    }
}

/// The most project files a tree's Godot pins are read from: files past it are not read, and one line names how many
/// were left.
pub(super) const CSPROJ_FILES: usize = 64;

/// The most bytes of one project file read for its Godot pin.
pub(super) const CSPROJ_BYTES: usize = 256 * 1024;

/// The most bytes one project file's frame takes in a `git cat-file --batch` answer beside its own text: the object id,
/// the type, the size and the line ends, with room to spare.
const CSPROJ_FRAME: usize = 128;

/// The most bytes one `git cat-file --batch` read of the project files can write: [`CSPROJ_FILES`] files of at most
/// [`CSPROJ_BYTES`] each, every frame within [`CSPROJ_FRAME`].
const CSPROJ_READ: usize = CSPROJ_FILES * (CSPROJ_BYTES + CSPROJ_FRAME);

/// The most bytes one `git cat-file --batch-check` answer for the project files can write: [`CSPROJ_FILES`] lines of an
/// object size and a line end, with room to spare.
const CSPROJ_SIZES: usize = CSPROJ_FILES * 64;

/// What the name of a project file ends in.
const CSPROJ_SUFFIX: &str = ".csproj";

/// Whether `path` names a project file: its last characters [`CSPROJ_SUFFIX`], in any ASCII letter case, at whatever
/// depth of the tree it lies.
fn is_csproj(path: &str) -> bool {
    path.get(path.len().saturating_sub(CSPROJ_SUFFIX.len())..)
        .is_some_and(|tail| tail.eq_ignore_ascii_case(CSPROJ_SUFFIX))
}

/// The project files among a tree's `entries` whose Godot pins are read, with the line naming the files left past
/// [`CSPROJ_FILES`], `None` when none were left: the first [`CSPROJ_FILES`] entries whose path ends in `.csproj`, in
/// the listing's order, a folder named like a project file left out as no file at all.
fn csproj_files(entries: &[Entry]) -> (Vec<&Entry>, Option<String>) {
    let mut files: Vec<&Entry> = entries.iter().filter(|entry| entry.kind != "tree" && is_csproj(&entry.path)).collect();
    let left = files.len().saturating_sub(CSPROJ_FILES);
    files.truncate(CSPROJ_FILES);
    let line = (left > 0).then(|| format!("gate: {left} more project files not read for a Godot pin; not checking them"));
    (files, line)
}

/// Why the project file `entry` is no file the run can read, worded as [`regular`] words the same kinds without the
/// path the skip line names already; `None` when it is a regular file.
fn unreadable_csproj(entry: &Entry) -> Option<String> {
    match (entry.mode.as_str(), entry.kind.as_str()) {
        ("100644" | "100755", "blob") => None,
        ("160000", _) => Some("it is a submodule, not a file".to_owned()),
        ("120000", _) => Some("it is a symbolic link, not a file".to_owned()),
        (_, "tree") => Some("it is a folder, not a file".to_owned()),
        (mode, _) => Some(format!("it is not a regular file (mode {mode})")),
    }
}

/// The line said for a project file whose Godot pin cannot be read, the file and why both escaped as other lines escape
/// theirs.
fn godot_skip_line(file: &str, why: &str) -> String {
    format!("gate: cannot read the Godot pin of {}: {}; not checking it", escaped(file), escaped(why))
}

/// Why a project file is left unread: its text is past [`CSPROJ_BYTES`].
fn oversized_reason() -> String {
    format!("its text is more than {} KiB", CSPROJ_BYTES / 1024)
}

/// The run's failure for a git answer no project file's pin can be read from, `why` naming what it answered.
fn csproj_end(why: &str) -> End {
    End::Failed(format!("gate: cannot read the Godot pin of the project files: {}", escaped(why)))
}

/// The size of each blob of `files`, from the `git cat-file --batch-check=%(objectsize)` answer `answer`, one line for
/// each in their order; `Err` with what it answered when it names no size for one of them.
fn sizes_of(answer: &[u8], files: &[&Entry]) -> Result<Vec<u64>, String> {
    let answer = String::from_utf8_lossy(answer);
    let lines: Vec<&str> = answer.lines().collect();
    if lines.len() != files.len() {
        return Err(format!("it answered {} line(s) for {} project file(s)", lines.len(), files.len()));
    }
    lines
        .iter()
        .zip(files)
        .map(|(line, file)| {
            line.trim()
                .parse::<u64>()
                .map_err(|_| format!("it answered '{}' for {}", line.trim(), file.path))
        })
        .collect()
}

/// The text of each blob of `files`, from the `git cat-file --batch` answer `answer`, one for each in their order: each
/// object's header line, then its bytes, then the line end after them; `Err` with what it answered when the answer is
/// not shaped so.
fn texts_of(answer: &[u8], files: &[&Entry]) -> Result<Vec<Vec<u8>>, String> {
    let mut texts = Vec::with_capacity(files.len());
    let mut rest = answer;
    for file in files {
        let Some(end) = rest.iter().position(|byte| *byte == b'\n') else {
            return Err(format!("it gave no header for {}", file.path));
        };
        let header = String::from_utf8_lossy(&rest[..end]);
        let Some(size) = header.rsplit(' ').next().and_then(|size| size.trim().parse::<usize>().ok()) else {
            return Err(format!("it named no size for {}: '{}'", file.path, header));
        };
        let body = &rest[end + 1..];
        if body.len() < size + 1 {
            return Err(format!("it gave {} byte(s) for {}", body.len(), file.path));
        }
        texts.push(body[..size].to_vec());
        rest = &body[size + 1..];
    }
    Ok(texts)
}

/// The project files of `files` whose blobs are read, and the line for each file no file at all, in the order of
/// `files`.
fn readable_files<'a>(files: &[&'a Entry]) -> (Vec<&'a Entry>, Vec<String>) {
    let mut readable = Vec::new();
    let mut skips = Vec::new();
    for file in files {
        match unreadable_csproj(file) {
            Some(why) => skips.push(godot_skip_line(&file.path, &why)),
            None => readable.push(*file),
        }
    }
    (readable, skips)
}

/// The project files of `files` within [`CSPROJ_BYTES`], as the sizes `sizes` gives them one for one, and the line for
/// each file left past it; `Err` when the sizes do not answer for `files` one for one.
fn within_cap<'a>(files: &[&'a Entry], sizes: Vec<u64>) -> Result<(Vec<&'a Entry>, Vec<String>), End> {
    if sizes.len() != files.len() {
        return Err(csproj_end(&format!(
            "it named the size of {} of {} project file(s)",
            sizes.len(),
            files.len()
        )));
    }
    let mut kept = Vec::new();
    let mut skips = Vec::new();
    for (file, size) in files.iter().zip(sizes) {
        if size > CSPROJ_BYTES as u64 {
            skips.push(godot_skip_line(&file.path, &oversized_reason()));
        } else {
            kept.push(*file);
        }
    }
    Ok((kept, skips))
}

/// The pins the project file texts `texts` give, one for each of `files`, and the line for each whose bytes are not
/// UTF-8; `Err` when the texts do not answer for `files` one for one.
fn pins_of(files: &[&Entry], texts: Vec<Vec<u8>>) -> Result<(Vec<Pin>, Vec<String>), End> {
    if texts.len() != files.len() {
        return Err(csproj_end(&format!("it read {} of {} project file(s)", texts.len(), files.len())));
    }
    let mut pins: Vec<Pin> = Vec::new();
    let mut skips = Vec::new();
    for (file, bytes) in files.iter().zip(texts) {
        let Ok(text) = std::str::from_utf8(&bytes) else {
            skips.push(godot_skip_line(&file.path, "not valid UTF-8"));
            continue;
        };
        for pin in toolchain::godot_sdk_pins(text) {
            if !pins.contains(&pin) {
                pins.push(pin);
            }
        }
    }
    Ok((pins, skips))
}

/// The `Godot.NET.Sdk` versions the project files among a tree's `entries` pin ([`toolchain::godot_sdk_pins`]), and the
/// line for each file left out: the files [`csproj_files`] names, `size` asked for their sizes as one
/// `cat-file --batch-check` answers them and `read` handed the ones within [`CSPROJ_BYTES`] as one `cat-file --batch`
/// reads them, so a file past that cap is left unread. The skips come in this order: a file that is no file at all,
/// then a file past [`CSPROJ_BYTES`], then a file whose text is not UTF-8, each in the tree's order, then the count of
/// the files left past [`CSPROJ_FILES`]. The same version pinned twice is one pin.
pub(super) fn csproj_pins(
    entries: &[Entry],
    size: impl FnOnce(&[&Entry]) -> Result<Vec<u64>, End>,
    read: impl FnOnce(&[&Entry]) -> Result<Vec<Vec<u8>>, End>,
) -> Result<(Vec<Pin>, Vec<String>), End> {
    let (files, capped) = csproj_files(entries);
    let (readable, mut skips) = readable_files(&files);
    let sizes = if readable.is_empty() { Vec::new() } else { size(&readable)? };
    let (kept, over) = within_cap(&readable, sizes)?;
    skips.extend(over);
    let texts = if kept.is_empty() { Vec::new() } else { read(&kept)? };
    let (pins, unread) = pins_of(&kept, texts)?;
    skips.extend(unread);
    skips.extend(capped);
    Ok((pins, skips))
}

impl Tree {
    /// The `Needs` the preflight sends for the tree ([`toolchain::routed_needs`]): the tools its manifest declares, and
    /// the exact versions its project files pin of godot when the manifest does not name godot itself; a Godot command
    /// (`godot_command`) has the builder list its installs even when the repo requires no version, and the version `named`
    /// by `--godot` is the one sent when there is one.
    pub(super) fn needs(&self, named: Option<Pin>, godot_command: bool) -> Vec<(String, String)> {
        toolchain::routed_needs(self.manifest.as_ref(), &self.godot_pins, named, godot_command)
    }

    /// Whether the repo's Godot pins were read ([`toolchain::godot_pins_read`]): its manifest reads or is absent, and
    /// every project file's pin was read.
    pub(super) fn godot_pins_read(&self) -> bool {
        toolchain::godot_pins_read(self.manifest.as_ref(), &self.godot_skips)
    }
}

impl Attempt<'_, '_> {
    /// The snapshot's tree as the parity check reads it, listed before the preflight by one recursive listing that
    /// names its folders too ([`Attempt::tree_entries`]): the names of its files and submodules, and its
    /// `.gate/toolchain.toml` ([`Attempt::manifest`]), found among all its entries ([`manifest_entry`]), which name a
    /// folder at that path too. A listing past the git output cap, or one that is not UTF-8 or not of `ls-tree`'s form,
    /// is said and gives `None`, which skips the whole check.
    pub(super) fn tree(&mut self, snapshot: &Snapshot) -> Result<Option<Tree>, End> {
        self.go_on()?;
        let folder = PathBuf::from(self.call.root);
        let git = Git::find(&folder).map_err(End::Failed)?;
        let Some(entries) = self.tree_entries(&git, &snapshot.commit)? else {
            return Ok(None);
        };
        let names = entries
            .iter()
            .filter(|entry| entry.kind != "tree")
            .map(|entry| entry.path.clone())
            .collect();
        let (manifest, manifest_file) = match self.manifest(&git, &entries)? {
            Some(read) => {
                self.note_shadowed_manifest();
                (Some(read), None)
            }
            None if gate_is_no_folder(&entries) => (None, None),
            None => self.declared_manifest(),
        };
        let rust_pin = self.rust_pin(&git, &entries, manifest.as_ref())?;
        // A version `--godot` names replaces the project files' pins, so none is read and no file is said left unread.
        let (godot_pins, godot_skips) = if self.call.godot.is_some() {
            (Vec::new(), Vec::new())
        } else {
            self.godot_pins(&git, &entries)?
        };
        Ok(Some(Tree {
            git,
            folder,
            names,
            manifest,
            manifest_file,
            godot_pins,
            godot_skips,
            rust_pin,
            small: small_blobs_of(&entries),
            attributes: entries
                .iter()
                .filter(|entry| entry.kind == "blob" && is_attributes(&entry.path))
                .map(|entry| entry.path.clone())
                .collect(),
        }))
    }

    /// The names of the files and submodules of the snapshot's tree `treeish`, asked in the worktree `folder`, as its
    /// listing spells them, one per NUL; `None`, with a line naming the sibling `of`, when that listing is past the git
    /// output cap or is not UTF-8.
    pub(super) fn file_names(&mut self, folder: &Path, git: &Git, treeish: &str, of: &str) -> Result<Option<Vec<String>>, End> {
        let Some(listing) = self.listed(folder, git, &["ls-tree", "-r", "-z", "--name-only", treeish], Some(of))? else {
            return Ok(None);
        };
        Ok(Some(listing.split('\0').filter(|name| !name.is_empty()).map(str::to_owned).collect()))
    }

    /// The entries of `git ls-tree -r -t -l -z` over the tree `treeish` ([`entries_of`]), every file, submodule and
    /// folder at any depth, each with its mode, type, object id, blob size and path from the root; `None`, with a line,
    /// when that listing is past the git output cap, is not UTF-8 or is not of that form.
    fn tree_entries(&mut self, git: &Git, treeish: &str) -> Result<Option<Vec<Entry>>, End> {
        let Some(listing) = self.listed(Path::new(self.call.root), git, &["ls-tree", "-r", "-t", "-l", "-z", treeish], None)? else {
            return Ok(None);
        };
        let Some(entries) = entries_of(&listing) else {
            self.say("gate: cannot list the snapshot's files: an entry is not of git ls-tree's form; skipping the toolchain check".to_owned());
            return Ok(None);
        };
        Ok(Some(entries))
    }

    /// What one listing of `args` in the worktree `folder` answered as text; `None`, with a line, when it is past the
    /// git output cap or is not UTF-8, either of which skips the whole toolchain check, or for the sibling `of` its SDK
    /// check alone. Any other git failure ends the run.
    fn listed(&mut self, folder: &Path, git: &Git, args: &[&str], of: Option<&str>) -> Result<Option<String>, End> {
        self.go_on()?;
        let listing = match self.git_bytes_in(folder, git, args) {
            Ok(listing) => listing,
            Err(GitError::OverCap(why)) => {
                self.say(skipped_listing(of, &why));
                return Ok(None);
            }
            Err(error) => return Err(git_end(error)),
        };
        let Ok(listing) = String::from_utf8(listing) else {
            self.say(skipped_listing(of, "a path is not valid UTF-8"));
            return Ok(None);
        };
        Ok(Some(listing))
    }

    /// The snapshot's `.gate/toolchain.toml` among the candidate `entries` ([`manifest_entry`]), read by its object id;
    /// `None` when it has none, `Err` with why when it is no regular file, is past the git output cap or does not read.
    /// Any other git failure ends the run. `--test-remote-interrupt-at manifest` raises the console interrupt just
    /// before the read.
    fn manifest(&mut self, git: &Git, entries: &[Entry]) -> Result<Option<Result<Manifest, String>>, End> {
        let entry = match manifest_entry(entries) {
            None => return Ok(None),
            Some(Err(why)) => return Ok(Some(Err(why))),
            Some(Ok(entry)) => entry,
        };
        if let Some(interrupt) = self.call.interrupt.filter(|_| self.raises_at("manifest")) {
            interrupt.raise();
        }
        self.go_on()?;
        let read = match self.git_bytes(git, &["cat-file", "blob", &entry.oid]) {
            Ok(bytes) => toolchain::read_bytes(&bytes),
            Err(GitError::OverCap(why)) => Err(why),
            Err(error) => return Err(git_end(error)),
        };
        self.go_on()?;
        Ok(Some(read))
    }

    /// The rust version the snapshot's own toolchain file among `entries` pins ([`toolchain::rust_channel`]), read by its
    /// object id: the root's `rust-toolchain`, else its `rust-toolchain.toml`, as rustup prefers them. `None` when
    /// `manifest` names no rust with a minimum, and for a file that is not there, is no regular file, is past the git
    /// output cap or pins no plain version. Any other git failure ends the run.
    fn rust_pin(&mut self, git: &Git, entries: &[Entry], manifest: Option<&Result<Manifest, String>>) -> Result<Option<Version>, End> {
        if !manifest.is_some_and(|read| read.as_ref().is_ok_and(toolchain::wants_rust_pin)) {
            return Ok(None);
        }
        let named = |name: &str| entries.iter().find(|entry| entry.path == name);
        let (entry, legacy) = match named(toolchain::RUST_TOOLCHAIN) {
            Some(entry) => (Some(entry), true),
            None => (named(toolchain::RUST_TOOLCHAIN_TOML), false),
        };
        let Some(entry) = entry.filter(|entry| regular(entry).is_ok()) else {
            return Ok(None);
        };
        self.go_on()?;
        let pin = match self.git_bytes(git, &["cat-file", "blob", &entry.oid]) {
            Ok(bytes) => toolchain::rust_channel(&bytes, legacy),
            Err(GitError::OverCap(_)) => None,
            Err(error) => return Err(git_end(error)),
        };
        self.go_on()?;
        Ok(pin)
    }

    /// The repo's copy of its manifest in the declarations folder this PC's routing file names, read for a snapshot
    /// whose tree has none ([`route::read_declarations_copy`]): as it reads, `Err` with why when it cannot be read, with
    /// its full path; `None` when there is none. Why the folder cannot be used, and where a copy was read from, go to
    /// the log alone.
    fn declared_manifest(&mut self) -> (Option<Result<Manifest, String>>, Option<String>) {
        let mut lines = Vec::new();
        let config = declarations_config(&mut lines);
        let (read, source) = route::read_declarations_copy(self.call.repo, config.as_ref(), MANIFEST_NAME);
        lines.extend(source.log_lines(self.call.repo, MANIFEST_NAME));
        for line in route::unsaid(lines) {
            self.logged_kept(line);
        }
        let read = match read {
            Ok(None) => return (None, None),
            Ok(Some(bytes)) => toolchain::read_bytes(&bytes),
            Err(why) => Err(why),
        };
        (Some(read), Some(source.said(MANIFEST_NAME)))
    }

    /// Logs that the snapshot's own manifest shadows its copy in the declarations folder this PC's routing file names,
    /// when anything is there by that name ([`route::declared_copy`]): the log alone, once a run, as routing notes the
    /// files it reads.
    fn note_shadowed_manifest(&mut self) {
        let mut lines = Vec::new();
        let config = declarations_config(&mut lines);
        if let Some(path) = route::declared_copy(self.call.repo, config.as_ref(), MANIFEST_NAME) {
            lines.push(route::shadows_line(MANIFEST_NAME, &path));
        }
        for line in route::unsaid(lines) {
            self.logged_kept(line);
        }
    }

    /// The `Godot.NET.Sdk` versions the snapshot's project files pin ([`csproj_pins`]), read in two git calls whatever
    /// their count — one `cat-file --batch-check` for their sizes, so a file past [`CSPROJ_BYTES`] is left unread, then
    /// one `cat-file --batch`, bounded by [`CSPROJ_READ`], for the rest — and the line for each file left out. A tree
    /// holding no project file asks git nothing. Any git failure ends the run.
    fn godot_pins(&mut self, git: &Git, entries: &[Entry]) -> Result<(Vec<Pin>, Vec<String>), End> {
        self.go_on()?;
        let attempt = &*self;
        let pins = csproj_pins(
            entries,
            |files| {
                let answer = attempt.blobs(git, &["cat-file", "--batch-check=%(objectsize)"], files, CSPROJ_SIZES)?;
                sizes_of(&answer, files).map_err(|why| csproj_end(&why))
            },
            |files| {
                let answer = attempt.blobs(git, &["cat-file", "--batch"], files, CSPROJ_READ)?;
                texts_of(&answer, files).map_err(|why| csproj_end(&why))
            },
        )?;
        self.go_on()?;
        Ok(pins)
    }

    /// What git writes for `args` in the worktree, its standard input fed the object ids of `files`, one to a line, and
    /// its standard output read up to `cap` bytes, as one `cat-file` call; a Ctrl+C, a failure and an answer past the
    /// cap each end the run.
    fn blobs(&self, git: &Git, args: &[&str], files: &[&Entry], cap: usize) -> Result<Vec<u8>, End> {
        let ids: String = files.iter().flat_map(|file| [file.oid.as_str(), "\n"]).collect();
        self.git_bytes_within(Path::new(self.call.root), git, args, Some(ids.as_bytes()), cap)
            .map_err(git_end)
    }
}
