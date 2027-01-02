//! A repo's own routing declaration as `gate remote` reads and writes it ([`Worktree`], [`Target`]), in the worktree the gate
//! is run in or in the repo's declarations folder, and `gate remote add|remove` of a list in it ([`edit`]).
//!
//! Such an edit is made where the list governs: in the file, when `repoRouting` lets it declare the kind. A file that lacks a
//! list `remote.json` has for the repo is refused, since one made there would stand in place of the whole of it. `remote.json`
//! is not written, and the file only while both are what the edit was made from.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use gate_args::{RemoteRequest, TestSeams};
use gate_router::routing_file::{ROUTING_NAME, read_lists};
use gate_router::{BuilderOs, Config, Facts, ListEdit, ListKey, edit_own_list, escaped, repo_name};

use crate::remote_cmd::{unchanged, verb_of};
use crate::resolve::Environment;
use crate::route::{self, Machine, RepoRead, Source};

/// The line of a dry run that would change something.
pub(crate) const DRY_RUN: &str = "remote: dry run; nothing written";

/// Makes `request`'s edit in the repo's own routing declaration when its list is there by the routing file at `path`: the
/// stdout lines, or the one refusal line, nothing written. `None` for an edit of the routing file itself, one that cannot
/// be read included, which that edit then says.
pub(crate) fn edit(request: &RemoteRequest, path: &Path, environment: &Environment) -> Option<Result<Vec<String>, String>> {
    let (text, config) = read_remote(path).ok()?;
    let key = key_of(request, &config)?;
    let edit = FileEdit {
        request,
        key,
        path,
        text: &text,
        config: &config,
    };
    Some(edit.make(environment))
}

/// The list of the repo's own file that `request` edits by `config`; `None` when it edits `remote.json`.
fn key_of(request: &RemoteRequest, config: &Config) -> Option<ListKey> {
    let os = match &request.builder {
        None => BuilderOs::Windows,
        Some(host) if request.section == "repos" => config.builder_entries().find(|entry| entry.alias.eq_ignore_ascii_case(host))?.os,
        Some(_) => return None,
    };
    let key = ListKey::of_section(&request.section, os)?;
    let consented = config.repo_kinds(&request.repo).is_ok_and(|kinds| *kinds.get(key.kind));
    consented.then_some(key)
}

/// An edit of one list of the repo's own file.
struct FileEdit<'e> {
    request: &'e RemoteRequest,
    key: ListKey,
    /// Where `remote.json` is.
    path: &'e Path,
    /// The text of `remote.json`.
    text: &'e str,
    config: &'e Config,
}

impl FileEdit<'_> {
    /// Makes the edit: the stdout lines; else the one refusal line.
    fn make(&self, environment: &Environment) -> Result<Vec<String>, String> {
        let (request, key) = (self.request, self.key.name());
        let asked = escaped(&request.repo);
        if request.tag.is_some() {
            return Err(format!(
                "remote: --tag names a backup of remote.json, and this edit is of {asked}'s .gate/routing.toml, which git keeps; nothing written"
            ));
        }
        let worktree = Worktree::of(&request.repo, environment, self.config)?
            .ok_or_else(|| format!("remote: {asked}'s {key} is in its .gate/routing.toml; run this in a worktree of {asked}"))?;
        let found = worktree.declaration()?;
        let said = &found.target.said;
        if self.would_replace(found.bytes.as_deref()) {
            let repo = &worktree.repo;
            return Err(format!(
                "remote: remote.json lists {repo}'s {key} and {said} does not, so a list there would replace it; take {said} from the branch that \
                 has it, or, when none has, run gate remote move {repo} here first; nothing written"
            ));
        }
        let ListEdit { text, lines } = edit_own_list(found.bytes.as_deref(), self.key, verb_of(request.verb), &request.patterns)
            .map_err(|why| format!("remote: refused: {why}; nothing written"))?;
        let mut lines: Vec<String> = lines.iter().map(|line| format!("remote: {said}: {key}: {line}")).collect();
        match text {
            None => {}
            Some(_) if request.dry_run => lines.push(DRY_RUN.to_owned()),
            Some(text) => lines.extend(self.write(&worktree, &found, &text)?),
        }
        Ok(lines)
    }

    /// Whether the list, made in the file whose bytes are `own`, would stand in place of one `remote.json` has; not for a file
    /// with a problem, which the edit refuses by name.
    fn would_replace(&self, own: Option<&[u8]>) -> bool {
        let lacks = own.is_none_or(|own| read_lists(own).is_ok_and(|lists| !self.key.declared_in(&lists)));
        lacks && self.key.listed_in(self.config, &self.request.repo)
    }

    /// Writes `text` in place of the declaration `found`: the lines that say so.
    fn write(&self, worktree: &Worktree<'_>, found: &Declaration, text: &str) -> Result<Vec<String>, String> {
        worktree.unchanged(found)?;
        unchanged(self.path, self.text.as_bytes(), |path| fs::read(path))?;
        let target = &found.target;
        target.write(text)?;
        let mut lines = vec![format!("remote: wrote {}", target.path.display())];
        if target.in_worktree {
            lines.push(format!(
                "remote: commit {}; another worktree of {} gets the change once it has the commit",
                target.said, worktree.repo
            ));
        }
        Ok(lines)
    }
}

/// The text of the routing file at `path` and what it says; else the refusal line, worded as `gate remote add` words it.
pub(crate) fn read_remote(path: &Path) -> Result<(String, Config), String> {
    let shown = path.display();
    let bytes = fs::read(path).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => format!("remote: no remote.json at {shown}"),
        _ => format!("remote: cannot read {shown}: {error}"),
    })?;
    let text = String::from_utf8(bytes).map_err(|_| format!("remote: refused: {shown} is not UTF-8 text; nothing written"))?;
    let config = Config::parse(&text).map_err(|reason| format!("remote: ignored {shown}: {reason}"))?;
    Ok((text, config))
}

/// What a read of the declaration gave: its bytes, or its problem, and where it was read from.
type Found = (Result<Option<Vec<u8>>, String>, Source);

/// The declaration a worktree has.
pub(crate) struct Declaration {
    /// Its bytes; `None` when there is none.
    pub(crate) bytes: Option<Vec<u8>>,
    /// Where it was read from.
    source: Source,
    /// Where it is written.
    pub(crate) target: Target,
}

/// Where the declaration is written.
pub(crate) struct Target {
    pub(crate) path: PathBuf,
    /// As the lines name it, escaped.
    pub(crate) said: String,
    /// Whether it is the worktree's own file, which is committed.
    pub(crate) in_worktree: bool,
}

impl Target {
    /// Writes `text` there, `.gate` made when missing; else the line to refuse with.
    pub(crate) fn write(&self, text: &str) -> Result<(), String> {
        if let Some(folder) = self.path.parent().filter(|_| self.in_worktree) {
            fs::create_dir_all(folder).map_err(|error| format!("remote: cannot make {}: {error}; nothing written", folder.display()))?;
        }
        gate_state::write_text_replacing_synced(&self.path, text)
            .map_err(|error| format!("remote: cannot write {}: {error}; nothing written", self.path.display()))
    }
}

/// The worktree the gate is run in, one of the repo asked about.
pub(crate) struct Worktree<'c> {
    pub(crate) root: PathBuf,
    /// The repo's name as its checkout gives it.
    pub(crate) repo: String,
    pub(crate) config: &'c Config,
}

impl<'c> Worktree<'c> {
    /// The worktree of `asked` the gate is run in, `None` in no worktree of it; else the line to refuse with.
    pub(crate) fn of(asked: &str, environment: &Environment, config: &'c Config) -> Result<Option<Worktree<'c>>, String> {
        let place = Machine::new(environment, &TestSeams::default())
            .place()
            .map_err(|why| format!("remote: cannot find the git worktree: {}", escaped(&why)))?;
        Ok(place
            .map(|place| (repo_name(&place.checkout), place.root))
            .filter(|(repo, _)| repo.eq_ignore_ascii_case(asked))
            .map(|(repo, root)| Worktree {
                root: PathBuf::from(root.replace('/', r"\")),
                repo,
                config,
            }))
    }

    /// The declaration there, as a run here reads it, and where one is written; else the line to refuse with, when it cannot
    /// be read or written.
    pub(crate) fn declaration(&self) -> Result<Declaration, String> {
        if matches!(route::read_repo_file(&self.root, ROUTING_NAME), RepoRead::GateNotFolder) {
            let gate = self.root.join(".gate");
            return Err(format!("remote: {} is not a folder; nothing written", gate.display()));
        }
        let (read, source) = self.read();
        let bytes = read.map_err(|why| format!("remote: {}: {}", escaped(&source.said(ROUTING_NAME)), escaped(&why)))?;
        let target = self.target(bytes.is_some(), &source)?;
        Ok(Declaration { bytes, source, target })
    }

    /// Refuses, with the line to say, when the declaration is not `found` any more.
    pub(crate) fn unchanged(&self, found: &Declaration) -> Result<(), String> {
        let (read, source) = self.read();
        if read.as_ref() == Ok(&found.bytes) && source == found.source {
            return Ok(());
        }
        Err("remote: changed while editing; nothing written".to_owned())
    }

    /// The declaration a run here reads now.
    fn read(&self) -> Found {
        route::read_declaration(&self.root, &self.repo, Some(self.config), ROUTING_NAME)
    }

    /// Where the declaration goes: over the one `source` names when one was `found`, else into the repo's declarations
    /// folder when it has one, else into the worktree. The line to refuse with when that folder cannot be used.
    fn target(&self, found: bool, source: &Source) -> Result<Target, String> {
        let unusable = |why: &str| format!("remote: declarations for {} not usable: {}; nothing written", self.repo, escaped(why));
        let outside = match &source.origin {
            route::Origin::Declarations(path) => Some(path.clone()),
            route::Origin::Repo if found => None,
            route::Origin::Repo => {
                if let Some(why) = route::judge_declarations(&self.repo, Some(self.config)) {
                    return Err(unusable(&why));
                }
                let folder = self.config.declarations_folder(&self.repo).map_err(unusable)?;
                folder.map(|folder| Path::new(folder).join(ROUTING_NAME))
            }
        };
        Ok(match outside {
            Some(path) => Target {
                said: escaped(&path.to_string_lossy()),
                path,
                in_worktree: false,
            },
            None => Target {
                path: self.root.join(".gate").join(ROUTING_NAME),
                said: format!(".gate/{ROUTING_NAME}"),
                in_worktree: true,
            },
        })
    }
}
