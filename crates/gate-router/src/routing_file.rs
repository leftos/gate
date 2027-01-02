//! The repo's own routing declaration, `.gate/routing.toml`, read from its bytes ([`read_lists`]): the input globs a
//! routed run of the repo sends, the output and failure output globs it brings back, and its rules for a command
//! ([`DeclaredRules`]), each in place of what `remote.json` has for the repo. A key acts only once `remote.json`'s
//! `repoRouting` names the repo and the key's kind ([`Config::repo_kinds`]). Nothing here reads a file; the caller hands
//! over its bytes.
//!
//! The file holds the keys [`ListKind`] names: `sendBuild` and `requireSiblings` booleans, `patterns` a table of a list for each
//! system's builders ([`PerSystem`]), every other an array; a list holds at most [`MOST_GLOBS`]
//! entries; an empty array declares none, and a file without a key leaves `remote.json`'s value of that kind in place.
//! Any other key is a problem. An entry of `noOutputs` and of `patterns` is judged as one of `noOutputs` and of `repos` in `remote.json` is.
//! A glob of the other lists is first judged so too, then
//! refused when it could reach outside the worktree, when it names a `.gate` or `.claude` folder, or when it is too wide:
//! an input or carried folder glob that could reach every folder of the root, an output glob with no name of its own ([`refusal`]). Only a
//! glob that names `.gate` or `.claude` is refused for it: a wildcard may still reach one nested below the root's first
//! folder. The reader stops at the first problem it finds: the count of entries is checked against the cap before any
//! entry, then the entries in file order.
//!
//! Of a carried sibling's file the input globs alone are read for ([`sibling_inputs`]): a run brings back nothing of a
//! sibling by its globs, and its command is the worktree's. A commit's stage reads the worktree's own file the same way ([`stage_inputs`]).

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::config::{BuilderOs, Config, FolderGlob, judge_folder, judge_glob};
use crate::decide::{Facts, LocalReason, Place, fold_lines};
use crate::escape::escaped;
use crate::key::repo_name;
use crate::like::{Pattern, eq_ignoring_case};
use crate::list::{not_a_key, pattern_of, read_entries, table_of};

/// The file's name in `.gate`.
pub const ROUTING_NAME: &str = "routing.toml";
/// The most entries the file may declare under one key.
pub const MOST_GLOBS: usize = 64;
/// The file's keys, as a problem names them.
const KEYS: &str = "inputs, outputs, failureOutputs, noOutputs, carriedFolders, sendBuild, patterns, requireSiblings";
/// The keys of the file's `patterns` table, as a problem names them.
const SYSTEMS: &str = "windows, macos";
/// Why an item of a `repoRouting` entry names no kind.
const NOT_A_KIND: &str = "is not a kind (inputs, outputs, failureOutputs, noOutputs, carriedFolders, sendBuild, patterns, requireSiblings)";

/// A kind of setting the file may declare: a key of it, and an item of a `repoRouting` entry that lets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListKind {
    /// The globs of the ignored files a run sends.
    Inputs,
    /// The globs of the files a run brings back.
    Outputs,
    /// The globs of the files a failed run brings back.
    FailureOutputs,
    /// The patterns of the commands that bring nothing back.
    NoOutputs,
    /// The globs of the folders a run carries whole when a word names a path in one.
    CarriedFolders,
    /// Whether a run may send the PC's build.
    SendBuild,
    /// The patterns of the commands that route, by the system of the builders they route to.
    Patterns,
    /// Whether a run routes only with every declared sibling beside the worktree.
    RequireSiblings,
}

impl ListKind {
    /// Every kind, in the order the lines name them.
    pub const ALL: [ListKind; 8] = [
        ListKind::Inputs,
        ListKind::Outputs,
        ListKind::FailureOutputs,
        ListKind::NoOutputs,
        ListKind::CarriedFolders,
        ListKind::SendBuild,
        ListKind::Patterns,
        ListKind::RequireSiblings,
    ];

    /// The kind's key in the file, which is its name in `repoRouting` and the section of `remote.json` it replaces, but for
    /// [`ListKind::Patterns`], which replaces the `repos` lists.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            ListKind::Inputs => "inputs",
            ListKind::Outputs => "outputs",
            ListKind::FailureOutputs => "failureOutputs",
            ListKind::NoOutputs => "noOutputs",
            ListKind::CarriedFolders => "carriedFolders",
            ListKind::SendBuild => "sendBuild",
            ListKind::Patterns => "patterns",
            ListKind::RequireSiblings => "requireSiblings",
        }
    }

    /// The kind named `name` exactly; `None` when it names none.
    #[must_use]
    pub fn named(name: &str) -> Option<ListKind> {
        ListKind::ALL.into_iter().find(|kind| kind.name() == name)
    }
}

/// One value for each [`ListKind`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PerKind<T> {
    /// The value of [`ListKind::Inputs`].
    pub inputs: T,
    /// The value of [`ListKind::Outputs`].
    pub outputs: T,
    /// The value of [`ListKind::FailureOutputs`].
    pub failure_outputs: T,
    /// The value of [`ListKind::NoOutputs`].
    pub no_outputs: T,
    /// The value of [`ListKind::CarriedFolders`].
    pub carried_folders: T,
    /// The value of [`ListKind::SendBuild`].
    pub send_build: T,
    /// The value of [`ListKind::Patterns`].
    pub patterns: T,
    /// The value of [`ListKind::RequireSiblings`].
    pub require_siblings: T,
}

impl<T> PerKind<T> {
    /// The value of `kind`.
    pub fn get(&self, kind: ListKind) -> &T {
        match kind {
            ListKind::Inputs => &self.inputs,
            ListKind::Outputs => &self.outputs,
            ListKind::FailureOutputs => &self.failure_outputs,
            ListKind::NoOutputs => &self.no_outputs,
            ListKind::CarriedFolders => &self.carried_folders,
            ListKind::SendBuild => &self.send_build,
            ListKind::Patterns => &self.patterns,
            ListKind::RequireSiblings => &self.require_siblings,
        }
    }

    /// The value of `kind`, to change.
    pub fn get_mut(&mut self, kind: ListKind) -> &mut T {
        match kind {
            ListKind::Inputs => &mut self.inputs,
            ListKind::Outputs => &mut self.outputs,
            ListKind::FailureOutputs => &mut self.failure_outputs,
            ListKind::NoOutputs => &mut self.no_outputs,
            ListKind::CarriedFolders => &mut self.carried_folders,
            ListKind::SendBuild => &mut self.send_build,
            ListKind::Patterns => &mut self.patterns,
            ListKind::RequireSiblings => &mut self.require_siblings,
        }
    }
}

/// One value for each system a builder runs: the file's `patterns` table has a key of each name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PerSystem<T> {
    /// The value for the Windows builders, `host` among them.
    pub windows: T,
    /// The value for the macOS builders.
    pub macos: T,
}

impl<T> PerSystem<T> {
    /// The value for the builders that run `os`.
    pub fn of(&self, os: BuilderOs) -> &T {
        match os {
            BuilderOs::Windows => &self.windows,
            BuilderOs::Macos => &self.macos,
        }
    }
}

/// How the lines name the file's list of patterns for the builders that run `os`.
#[must_use]
pub fn patterns_key(os: BuilderOs) -> &'static str {
    match os {
        BuilderOs::Windows => "patterns.windows",
        BuilderOs::Macos => "patterns.macos",
    }
}

/// Which kinds `remote.json` lets a repo's own file declare.
pub type Kinds = PerKind<bool>;

impl Kinds {
    /// Whether any kind is let.
    #[must_use]
    pub fn any(self) -> bool {
        ListKind::ALL.into_iter().any(|kind| *self.get(kind))
    }
}

/// What a file declares, each list in file order; `None` for a key it does not have.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeclaredLists {
    /// The input globs, as written.
    pub inputs: Option<Vec<String>>,
    /// The output globs, as written.
    pub outputs: Option<Vec<String>>,
    /// The failure output globs, as written.
    pub failure_outputs: Option<Vec<String>>,
    /// The keys beside the lists of files.
    pub rules: DeclaredRules,
    /// The patterns of the commands that route, a list for each system the file has a key of.
    pub patterns: PerSystem<Option<Vec<Pattern>>>,
    /// Whether a run routes only with every declared sibling beside the worktree.
    pub require_siblings: Option<bool>,
}

impl DeclaredLists {
    /// Whether the file has the key of `kind`; of `patterns`, whether it has a list in it.
    #[must_use]
    pub fn has(&self, kind: ListKind) -> bool {
        match kind {
            ListKind::Inputs => self.inputs.is_some(),
            ListKind::Outputs => self.outputs.is_some(),
            ListKind::FailureOutputs => self.failure_outputs.is_some(),
            ListKind::NoOutputs => self.rules.no_outputs.is_some(),
            ListKind::CarriedFolders => self.rules.carried_folders.is_some(),
            ListKind::SendBuild => self.rules.send_build.is_some(),
            ListKind::Patterns => self.patterns.windows.is_some() || self.patterns.macos.is_some(),
            ListKind::RequireSiblings => self.require_siblings.is_some(),
        }
    }
}

/// What a file says of a run's command beside the globs of its files; `None` for a key it does not have.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeclaredRules {
    /// The patterns of the commands that bring nothing back.
    pub no_outputs: Option<Vec<Pattern>>,
    /// The globs of the folders a run carries whole when a word names a path in one.
    pub carried_folders: Option<Vec<FolderGlob>>,
    /// Whether a run may send the PC's build.
    pub send_build: Option<bool>,
}

impl DeclaredRules {
    /// These rules without those of a kind `kinds` does not let.
    fn let_by(self, kinds: Kinds) -> DeclaredRules {
        DeclaredRules {
            no_outputs: self.no_outputs.filter(|_| kinds.no_outputs),
            carried_folders: self.carried_folders.filter(|_| kinds.carried_folders),
            send_build: self.send_build.filter(|_| kinds.send_build),
        }
    }

    /// The patterns of the commands of `repo` that bring nothing back: these rules', else [`Config::no_outputs`]'s.
    pub(crate) fn no_outputs<'a>(&'a self, config: &'a Config, repo: &str) -> Result<&'a [Pattern], &'a str> {
        self.no_outputs.as_deref().map_or_else(|| config.no_outputs(repo), Ok)
    }

    /// The globs of the folders a run of `repo` carries whole: these rules', else [`Config::carried_folders`]'s.
    pub(crate) fn carried_folders<'a>(&'a self, config: &'a Config, repo: &str) -> Result<&'a [FolderGlob], &'a str> {
        self.carried_folders.as_deref().map_or_else(|| config.carried_folders(repo), Ok)
    }

    /// Whether a run of `repo` may send the PC's build: these rules' answer, else [`Config::send_build_allowed`]'s, where
    /// a `sendBuild` that cannot be used lets none.
    pub(crate) fn send_build_allowed(&self, config: &Config, repo: &str) -> bool {
        self.send_build.unwrap_or_else(|| config.send_build_allowed(repo) == Ok(true))
    }
}

/// `remote.json`'s `repoRouting` table: each repo name with the kinds of list its own file may declare, or why its entry
/// cannot be used; or why the whole table cannot be.
pub(crate) type RepoRouting = Result<Vec<(String, Result<Kinds, String>)>, String>;

/// The file of one tree as it reads; one that is not there declares no list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeclaredFile {
    /// How the lines name the file: `.gate/routing.toml` for the worktree's own, else its full path.
    pub file: String,
    /// What it declares, whether `remote.json` lets it or not.
    pub lists: DeclaredLists,
    /// The log lines that say where it was read from, when there is something to say.
    pub source: Vec<String>,
}

impl DeclaredFile {
    /// The lines the log gets for the file of a tree whose repo may declare `kinds`, in the order of [`ListKind::ALL`]:
    /// one for each key it declares, saying that the run takes it or that `remote.json` does not let it. A tree the run
    /// brings nothing back of by its globs, `brings_back` false, has its input globs' line alone: a sibling's, and a
    /// warm-up's own.
    #[must_use]
    pub fn lines(&self, kinds: Kinds, brings_back: bool) -> Vec<String> {
        let file = escaped(&self.file);
        let declared = |kind: &ListKind| self.lists.has(*kind) && (brings_back || *kind == ListKind::Inputs);
        let line = |kind: ListKind| {
            let name = kind.name();
            match (kinds.get(kind), kind) {
                (false, _) => {
                    format!("gate: {file} declares {name}, which remote.json's repoRouting does not let it set; remote.json's list is used")
                }
                (true, ListKind::Outputs | ListKind::FailureOutputs) => {
                    format!("gate: {name} from {file} (a builder with an entry of its own keeps its list)")
                }
                (true, _) => format!("gate: {name} from {file}"),
            }
        };
        ListKind::ALL.into_iter().filter(declared).map(line).collect()
    }
}

/// The input globs of one tree and where they are listed.
pub(crate) struct TreeInputs {
    /// The globs a routed run sends of the tree.
    pub(crate) globs: Vec<String>,
    /// How the lines name the tree's routing declaration when it gave the globs ([`DeclaredFile::file`]); `None` when
    /// they are `remote.json`'s.
    pub(crate) file: Option<String>,
}

/// What governs a run of a worktree: its input globs, and what its own file says a run brings back and does.
pub(crate) struct OwnLists {
    /// The input globs.
    pub(crate) inputs: TreeInputs,
    /// The output globs the file declares and `remote.json` lets it; `None` when it gives none.
    pub(crate) outputs: Option<Vec<String>>,
    /// The failure output globs, as [`OwnLists::outputs`].
    pub(crate) failure_outputs: Option<Vec<String>>,
    /// The rules the file declares, each only when `remote.json` lets it.
    pub(crate) rules: DeclaredRules,
}

/// The output globs of a run and, when the worktree's own file gave them, the digest of its list.
pub(crate) struct ListedOutputs {
    /// The output globs.
    pub(crate) globs: Vec<String>,
    /// The digest of the list the file declares ([`list_digest`]); `None` for the routing file's list or a default one.
    pub(crate) list: Option<String>,
}

impl ListedOutputs {
    /// The globs `globs` that the worktree's own file declares.
    pub(crate) fn declared(globs: &[String]) -> ListedOutputs {
        ListedOutputs {
            globs: globs.to_vec(),
            list: Some(list_digest(globs)),
        }
    }

    /// The globs `globs` of any other list.
    pub(crate) fn unlisted(globs: Vec<String>) -> ListedOutputs {
        ListedOutputs { globs, list: None }
    }
}

/// The digest a run under the declared list `globs` carries: the lower-case hex SHA-256 of its globs as written, sorted and
/// without repeats, joined by a newline, so the order and a glob written twice change nothing.
fn list_digest(globs: &[String]) -> String {
    let mut sorted: Vec<&str> = globs.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    sorted.dedup();
    let mut hex = String::with_capacity(64);
    hex.extend(Sha256::digest(sorted.join("\n")).iter().map(|byte| format!("{byte:02x}")));
    hex
}

/// Why the file of one tree cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutingProblem {
    /// How the lines name the file: `.gate/routing.toml` for the worktree's own, else its full path.
    pub file: String,
    /// The file's first problem.
    pub problem: String,
}

impl From<RoutingProblem> for LocalReason {
    fn from(RoutingProblem { file, problem }: RoutingProblem) -> LocalReason {
        LocalReason::RepoRoutingDeclaration {
            file: escaped(&file),
            problem: escaped(&fold_lines(&problem)),
        }
    }
}

/// The `repoRouting` table `value`, in file order; an empty one when the key is missing. An entry that cannot be used
/// consents to nothing for its repo alone. A problem writes the repo name quoted and escaped, so no control character in
/// it reaches the console.
pub(crate) fn read_consent(value: Option<&Value>) -> RepoRouting {
    let table = match value {
        None => return Ok(Vec::new()),
        Some(Value::Object(table)) => table,
        Some(_) => return Err("repoRouting must be a JSON object".to_owned()),
    };
    Ok(table.iter().map(|(repo, kinds)| (repo.clone(), judge_kinds(repo, kinds))).collect())
}

/// The kinds the `repoRouting` entry `kinds` of `repo` names; else why it cannot be used: no array, or an item
/// that is no kind.
fn judge_kinds(repo: &str, kinds: &Value) -> Result<Kinds, String> {
    let Value::Array(items) = kinds else {
        return Err(format!("repoRouting.{repo:?} is not an array of strings"));
    };
    let mut named = Kinds::default();
    for (index, item) in items.iter().enumerate() {
        let kind = judge_kind(item).map_err(|reason| format!("repoRouting.{repo:?}[{index}] {reason}"))?;
        *named.get_mut(kind) = true;
    }
    Ok(named)
}

/// The kind the item `kind` of a `repoRouting` entry names; else why it names none.
pub(crate) fn judge_kind(kind: &Value) -> Result<ListKind, &'static str> {
    match kind.as_str() {
        Some(text) if !text.is_empty() => ListKind::named(text).ok_or(NOT_A_KIND),
        _ => Err("is not a non-empty string"),
    }
}

/// What the routing declaration whose bytes are `bytes` declares, a leading byte order mark skipped.
///
/// # Errors
///
/// The file's first problem, such as `inputs[1] starts with /: "/data/**"`: bytes that are not UTF-8 or not TOML, a key
/// that is no [`ListKind`], a `sendBuild` or a `requireSiblings` that is not a boolean, a `patterns` that is not a table of
/// [`PerSystem`]'s keys, a list that is not an array, more than [`MOST_GLOBS`]
/// entries in one, or an entry that is not a string, is empty or is none the file may declare there.
pub fn read_lists(bytes: &[u8]) -> Result<DeclaredLists, String> {
    let mut lists = DeclaredLists::default();
    for (name, value) in table_of(bytes)? {
        let kind = ListKind::named(&name).ok_or_else(|| not_a_key(&name, KEYS))?;
        let globs = |value| read_entries(value, kind.name(), MOST_GLOBS, &|index, text| glob_of(kind, index, text)).map(Some);
        match kind {
            ListKind::Inputs => lists.inputs = globs(value)?,
            ListKind::Outputs => lists.outputs = globs(value)?,
            ListKind::FailureOutputs => lists.failure_outputs = globs(value)?,
            ListKind::NoOutputs => lists.rules.no_outputs = Some(read_command_patterns(value, kind.name())?),
            ListKind::CarriedFolders => lists.rules.carried_folders = Some(read_folders(value)?),
            ListKind::SendBuild => lists.rules.send_build = Some(read_boolean(&value, kind)?),
            ListKind::Patterns => lists.patterns = read_patterns(value)?,
            ListKind::RequireSiblings => lists.require_siblings = Some(read_boolean(&value, kind)?),
        }
    }
    Ok(lists)
}

/// The command patterns the `key` value `value` declares, each judged as one of `remote.json`'s is, or its first
/// problem.
fn read_command_patterns(value: toml::Value, key: &str) -> Result<Vec<Pattern>, String> {
    read_entries(value, key, MOST_GLOBS, &|index, text| pattern_of(key, index, text))
}

/// The folder globs the `carriedFolders` value `value` declares, each judged as one of `remote.json`'s is and then
/// refused as an input glob is ([`refusal`]), or its first problem.
fn read_folders(value: toml::Value) -> Result<Vec<FolderGlob>, String> {
    let key = ListKind::CarriedFolders.name();
    let judged = |text: &str| {
        let folder = judge_folder(text)?;
        refusal(ListKind::CarriedFolders, text).map_or(Ok(folder), Err)
    };
    let folder = |index, text: &str| judged(text).map_err(|why| format!("{key}[{index}] {why}: {text:?}"));
    read_entries(value, key, MOST_GLOBS, &folder)
}

/// The patterns the `patterns` value `value` declares for each system, or its first problem.
fn read_patterns(value: toml::Value) -> Result<PerSystem<Option<Vec<Pattern>>>, String> {
    let key = ListKind::Patterns.name();
    let table = match value {
        toml::Value::Table(table) => table,
        other => return Err(format!("{key} is not a table (TOML {})", other.type_str())),
    };
    let mut patterns = PerSystem::default();
    for (name, value) in table {
        let (list, os) = match name.as_str() {
            "windows" => (&mut patterns.windows, BuilderOs::Windows),
            "macos" => (&mut patterns.macos, BuilderOs::Macos),
            _ => return Err(format!("{key}.{}", not_a_key(&name, SYSTEMS))),
        };
        *list = Some(read_command_patterns(value, patterns_key(os))?);
    }
    Ok(patterns)
}

/// The answer the value `value` of the key `kind` declares, or its problem.
fn read_boolean(value: &toml::Value, kind: ListKind) -> Result<bool, String> {
    let not_boolean = || format!("{} is not a boolean (TOML {})", kind.name(), value.type_str());
    value.as_bool().ok_or_else(not_boolean)
}

/// Whether the routing declaration whose bytes are `bytes` can be read whole: UTF-8 text that is TOML, whatever problem
/// [`read_lists`] finds in what it declares.
#[must_use]
pub fn reads_whole(bytes: &[u8]) -> bool {
    table_of(bytes).is_ok()
}

/// The glob the non-empty entry `text` at `index` of the list `kind` gives; `Err` with its problem when the file may not
/// declare it.
fn glob_of(kind: ListKind, index: usize, text: &str) -> Result<String, String> {
    let key = kind.name();
    let why = judge_glob(key, text).err().or_else(|| refusal(kind, text));
    why.map_or_else(|| Ok(text.to_owned()), |why| Err(format!("{key}[{index}] {why}: {text:?}")))
}

/// Why the file may not declare the glob `text` in its list `kind`, though `remote.json` may list it; `None` when it may.
fn refusal(kind: ListKind, text: &str) -> Option<&'static str> {
    let names: Vec<&str> = text.split('/').collect();
    let any_is = |refused: [&str; 2]| names.iter().any(|name| refused.iter().any(|refused| name.eq_ignore_ascii_case(refused)));
    let drive = matches!(text.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic());
    [
        (text.contains('\\'), "holds a \\, where names are separated by /"),
        (text.starts_with('/'), "starts with /"),
        (drive, "starts with a drive letter"),
        (any_is([".", ".."]), "holds a . or .. name"),
        (any_is([".gate", ".claude"]), "holds a .gate or .claude name"),
        too_wide(kind, &names),
    ]
    .into_iter()
    .find_map(|(refused, why)| refused.then_some(why))
}

/// Whether a glob of the list `kind` whose names are `names` is too wide for the file to declare, and how that is said:
/// an input or carried folder glob with a wildcard in its first name, an output glob none of whose names is written out.
fn too_wide(kind: ListKind, names: &[&str]) -> (bool, &'static str) {
    let wild = |name: &str| name.contains(['*', '?']);
    match kind {
        ListKind::Inputs | ListKind::CarriedFolders => (wild(names[0]), "holds a wildcard in its first name"),
        _ => (names.iter().all(|name| name.is_empty() || wild(name)), "holds a wildcard in every name"),
    }
}

/// The file of the worktree at `root`, a worktree of `repo`, when `config` lets it declare any kind: `read`, the decision's
/// one reading of it, else read now; `None`, the file not asked for, when `config` lets it declare none.
///
/// # Errors
///
/// The reason to keep the run here, when a file that may declare a kind cannot be read or has a problem, whichever key
/// has it.
pub(crate) fn own_file(
    config: &Config,
    facts: &dyn Facts,
    (root, repo): (&str, &str),
    read: Option<DeclaredFile>,
) -> Result<Option<DeclaredFile>, LocalReason> {
    if read.is_some() || !consented(config, repo).any() {
        return Ok(read);
    }
    Ok(Some(facts.declared_lists(root, repo)?))
}

/// What governs a run of a worktree of `repo` whose own file is `file` ([`own_file`]): its input globs ([`tree_inputs`]), and
/// the output and failure output globs and the rules the file declares, each kind only once `config` lets it.
pub(crate) fn own_lists(config: &Config, repo: &str, file: Option<&DeclaredFile>) -> OwnLists {
    let kinds = consented(config, repo);
    let lists = file.map_or_else(DeclaredLists::default, |file| file.lists.clone());
    OwnLists {
        inputs: tree_inputs(config, repo, file),
        outputs: lists.outputs.filter(|_| kinds.outputs),
        failure_outputs: lists.failure_outputs.filter(|_| kinds.failure_outputs),
        rules: lists.rules.let_by(kinds),
    }
}

/// The input globs of a carried sibling's tree at `root`, a worktree of `repo` ([`tree_inputs`]), whose file is asked for
/// only when `config` lets that repo's file declare its input globs; with the file, when it was asked for.
///
/// # Errors
///
/// As [`own_file`].
pub(crate) fn sibling_inputs(config: &Config, facts: &dyn Facts, root: &str, repo: &str) -> Result<(TreeInputs, Option<DeclaredFile>), LocalReason> {
    let file = if consented(config, repo).inputs {
        Some(facts.declared_lists(root, repo)?)
    } else {
        None
    };
    Ok((tree_inputs(config, repo, file.as_ref()), file))
}

/// The input globs a commit's stage sends of the worktree's own tree at `root`, a worktree of `repo`, with its file when it
/// was read: by `read`, the decision's one reading of it, else as [`sibling_inputs`] gives them, but the ones `config`
/// lists for the repo when the tree's file is bad, so that a bad file never stops a commit.
pub(crate) fn stage_inputs(
    config: &Config,
    facts: &dyn Facts,
    (root, repo): (&str, &str),
    read: Option<DeclaredFile>,
) -> (TreeInputs, Option<DeclaredFile>) {
    if read.is_some() {
        return (tree_inputs(config, repo, read.as_ref()), read);
    }
    sibling_inputs(config, facts, root, repo).unwrap_or_else(|_| (tree_inputs(config, repo, None), None))
}

/// The kinds of list `config` lets `repo`'s own file declare: none for a consent that cannot be used.
pub(crate) fn consented(config: &Config, repo: &str) -> Kinds {
    config.repo_kinds(repo).unwrap_or_default()
}

/// The input globs a routed run sends of a tree of `repo`: those its own `file` declares and `config` lets it, in place of
/// the ones `config` lists for the repo; those when it gives no list.
fn tree_inputs(config: &Config, repo: &str, file: Option<&DeclaredFile>) -> TreeInputs {
    let declared = file.and_then(|file| file.lists.inputs.as_ref().map(|globs| (globs, &file.file)));
    match declared.filter(|_| consented(config, repo).inputs) {
        Some((globs, file)) => TreeInputs {
            globs: globs.clone(),
            file: Some(file.clone()),
        },
        None => TreeInputs {
            globs: config.inputs(repo),
            file: None,
        },
    }
}

/// How the lines name the routing declaration whose list of `kind` governs the worktree at `place` in place of the one the
/// top level of `config` has for `repo` ([`own_lists`]). `None` when `config`'s list governs, when the file has a problem,
/// or when the worktree is not one of `repo`: its main checkout's [`repo_name`] is compared with `repo` in any letter case.
#[must_use]
pub fn shadowing_file(kind: ListKind, repo: &str, config: &Config, place: &Place, facts: &dyn Facts) -> Option<String> {
    shadowing(kind, (repo, config), place, facts, |lists| lists.has(kind))
}

/// How the lines name the routing declaration whose patterns for the builders that run `os` govern the worktree at `place`
/// in place of the `repos` lists such builders have in `config` for `repo`; `None` as for [`shadowing_file`].
#[must_use]
pub fn shadowing_patterns(os: BuilderOs, repo: &str, config: &Config, place: &Place, facts: &dyn Facts) -> Option<String> {
    shadowing(ListKind::Patterns, (repo, config), place, facts, |lists| lists.patterns.of(os).is_some())
}

/// How the lines name the routing declaration of the worktree at `place`, one of `repo`, when `config` lets it declare
/// `kind` and what it declares is as `declares` asks.
fn shadowing(
    kind: ListKind,
    (repo, config): (&str, &Config),
    place: &Place,
    facts: &dyn Facts,
    declares: impl FnOnce(&DeclaredLists) -> bool,
) -> Option<String> {
    let own = repo_name(&place.checkout);
    if !eq_ignoring_case(&own, repo) || !*consented(config, &own).get(kind) {
        return None;
    }
    let DeclaredFile { file, lists, .. } = facts.declared_lists(&place.root, &own).ok()?;
    declares(&lists).then_some(file)
}
