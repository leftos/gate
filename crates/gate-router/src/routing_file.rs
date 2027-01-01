//! The repo's own routing declaration, `.gate/routing.toml`, read from its bytes ([`read_lists`]): the input globs a
//! routed run of the repo sends and the output and failure output globs it brings back, each list in place of the one
//! `remote.json` has for the repo. A list acts only once `remote.json`'s `repoRouting` names the repo and the list's
//! kind ([`Config::repo_kinds`]). Nothing here reads a file; the caller hands over its bytes.
//!
//! The file holds the keys `inputs`, `outputs` and `failureOutputs` ([`ListKind`]), each an array of at most
//! [`MOST_GLOBS`] globs; an empty array declares none, and a file without a key leaves `remote.json`'s list of that kind
//! in place. Any other key is a problem. A glob is first judged as an entry of the same list in `remote.json` is, then
//! refused when it could reach outside the worktree, when it names a `.gate` or `.claude` folder, or when it is too wide:
//! an input glob that could reach every folder of the root, an output glob with no name of its own ([`refusal`]). Only a
//! glob that names `.gate` or `.claude` is refused for it: a wildcard may still reach one nested below the root's first
//! folder. The reader stops at the first problem it finds: the count of entries is checked against the cap before any
//! entry, then the entries in file order.
//!
//! Of a carried sibling's file the input globs alone are read for ([`sibling_inputs`]): a run brings back nothing of a
//! sibling by its globs. A commit's stage reads the worktree's own file the same way ([`stage_inputs`]).

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::config::{Config, judge_glob};
use crate::decide::{Facts, LocalReason, Place, fold_lines};
use crate::escape::escaped;
use crate::key::repo_name;
use crate::like::eq_ignoring_case;
use crate::list::{not_a_key, read_entries, table_of};

/// The file's name in `.gate`.
pub const ROUTING_NAME: &str = "routing.toml";
/// The most globs the file may declare under one key.
pub const MOST_GLOBS: usize = 64;
/// The file's keys, as a problem names them.
const KEYS: &str = "inputs, outputs, failureOutputs";

/// A kind of list the file may declare: a key of it, and an item of a `repoRouting` entry that lets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListKind {
    /// The globs of the ignored files a run sends.
    Inputs,
    /// The globs of the files a run brings back.
    Outputs,
    /// The globs of the files a failed run brings back.
    FailureOutputs,
}

impl ListKind {
    /// Every kind, in the order the lines name them.
    pub const ALL: [ListKind; 3] = [ListKind::Inputs, ListKind::Outputs, ListKind::FailureOutputs];

    /// The kind's key in the file, which is its name in `repoRouting` and the section of `remote.json` it replaces.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            ListKind::Inputs => "inputs",
            ListKind::Outputs => "outputs",
            ListKind::FailureOutputs => "failureOutputs",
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
}

impl<T> PerKind<T> {
    /// The value of `kind`.
    pub fn get(&self, kind: ListKind) -> &T {
        match kind {
            ListKind::Inputs => &self.inputs,
            ListKind::Outputs => &self.outputs,
            ListKind::FailureOutputs => &self.failure_outputs,
        }
    }

    /// The value of `kind`, to change.
    pub fn get_mut(&mut self, kind: ListKind) -> &mut T {
        match kind {
            ListKind::Inputs => &mut self.inputs,
            ListKind::Outputs => &mut self.outputs,
            ListKind::FailureOutputs => &mut self.failure_outputs,
        }
    }
}

/// Which kinds of list `remote.json` lets a repo's own file declare.
pub type Kinds = PerKind<bool>;

impl Kinds {
    /// Whether any kind is let.
    #[must_use]
    pub fn any(self) -> bool {
        self.inputs || self.outputs || self.failure_outputs
    }
}

/// The lists a file declares, each in file order, as written; `None` for a key it does not have.
pub type DeclaredLists = PerKind<Option<Vec<String>>>;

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
}

impl DeclaredFile {
    /// The lines the log gets for the file of a tree whose repo may declare `kinds`, in the order of [`ListKind::ALL`]:
    /// one for each list it declares, saying that the run takes it or that `remote.json` does not let it. A tree the run
    /// brings nothing back of by its globs, `brings_back` false, has its input globs' line alone: a sibling's, and a
    /// warm-up's own.
    #[must_use]
    pub fn lines(&self, kinds: Kinds, brings_back: bool) -> Vec<String> {
        let file = escaped(&self.file);
        let declared = |kind: &ListKind| self.lists.get(*kind).is_some() && (brings_back || *kind == ListKind::Inputs);
        let line = |kind: ListKind| {
            let name = kind.name();
            match (kinds.get(kind), kind) {
                (false, _) => {
                    format!("gate: {file} declares {name}, which remote.json's repoRouting does not let it set; remote.json's list is used")
                }
                (true, ListKind::Inputs) => format!("gate: {name} from {file}"),
                (true, _) => format!("gate: {name} from {file} (a builder with an entry of its own keeps its list)"),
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

/// The lists of a run's own worktree: its input globs, and what its own file says a run brings back.
pub(crate) struct OwnLists {
    /// The input globs.
    pub(crate) inputs: TreeInputs,
    /// The output globs the file declares and `remote.json` lets it; `None` when it gives none.
    pub(crate) outputs: Option<Vec<String>>,
    /// The failure output globs, as [`OwnLists::outputs`].
    pub(crate) failure_outputs: Option<Vec<String>>,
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

/// The kinds of list the `repoRouting` entry `kinds` of `repo` names; else why it cannot be used: no array, or an item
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
        Some(text) if !text.is_empty() => ListKind::named(text).ok_or("is not a kind (inputs, outputs, failureOutputs)"),
        _ => Err("is not a non-empty string"),
    }
}

/// The lists the routing declaration whose bytes are `bytes` declares, a leading byte order mark skipped.
///
/// # Errors
///
/// The file's first problem, such as `inputs[1] starts with /: "/data/**"`: bytes that are not UTF-8 or not TOML, a key
/// that is no [`ListKind`], a list that is not an array, more than [`MOST_GLOBS`] entries in one, or an entry that is not
/// a string, is empty or is no glob the file may declare there.
pub fn read_lists(bytes: &[u8]) -> Result<DeclaredLists, String> {
    let mut lists = DeclaredLists::default();
    for (name, value) in table_of(bytes)? {
        let kind = ListKind::named(&name).ok_or_else(|| not_a_key(&name, KEYS))?;
        let globs = read_entries(value, kind.name(), MOST_GLOBS, &|index, text| glob_of(kind, index, text))?;
        *lists.get_mut(kind) = Some(globs);
    }
    Ok(lists)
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
/// an input glob with a wildcard in its first name, an output glob none of whose names is written out.
fn too_wide(kind: ListKind, names: &[&str]) -> (bool, &'static str) {
    let wild = |name: &str| name.contains(['*', '?']);
    match kind {
        ListKind::Inputs => (wild(names[0]), "holds a wildcard in its first name"),
        ListKind::Outputs | ListKind::FailureOutputs => (names.iter().all(|name| name.is_empty() || wild(name)), "holds a wildcard in every name"),
    }
}

/// The lists of a run's own worktree at `root`, a worktree of `repo`: its input globs ([`tree_inputs`]), and the output
/// and failure output globs its own file declares, each kind only once `config` lets that repo's file declare it. The file
/// is not asked for when `config` lets it declare no kind.
///
/// # Errors
///
/// The reason to keep the run here, when a file that may declare a list cannot be read or has a problem, whichever list
/// has it.
pub(crate) fn own_lists(config: &Config, facts: &dyn Facts, root: &str, repo: &str) -> Result<OwnLists, LocalReason> {
    let kinds = consented(config, repo);
    let declared = if kinds.any() {
        read_tree(facts, root, repo)?
    } else {
        DeclaredFile::default()
    };
    let DeclaredFile { file, lists } = declared;
    Ok(OwnLists {
        inputs: tree_inputs(config, repo, file, lists.inputs.filter(|_| kinds.inputs)),
        outputs: lists.outputs.filter(|_| kinds.outputs),
        failure_outputs: lists.failure_outputs.filter(|_| kinds.failure_outputs),
    })
}

/// The input globs of a carried sibling's tree at `root`, a worktree of `repo` ([`tree_inputs`]), whose file is asked for
/// only when `config` lets that repo's file declare its input globs.
///
/// # Errors
///
/// As [`own_lists`].
pub(crate) fn sibling_inputs(config: &Config, facts: &dyn Facts, root: &str, repo: &str) -> Result<TreeInputs, LocalReason> {
    let declared = if consented(config, repo).inputs {
        read_tree(facts, root, repo)?
    } else {
        DeclaredFile::default()
    };
    Ok(tree_inputs(config, repo, declared.file, declared.lists.inputs))
}

/// The input globs a commit's stage sends of the worktree's own tree at `root`, a worktree of `repo`: those
/// [`sibling_inputs`] gives, but the ones `config` lists for the repo when the tree's file is bad, so that a bad file
/// never stops a commit.
pub(crate) fn stage_inputs(config: &Config, facts: &dyn Facts, root: &str, repo: &str) -> TreeInputs {
    sibling_inputs(config, facts, root, repo).unwrap_or_else(|_| tree_inputs(config, repo, String::new(), None))
}

/// The kinds of list `config` lets `repo`'s own file declare: none for a consent that cannot be used.
fn consented(config: &Config, repo: &str) -> Kinds {
    config.repo_kinds(repo).unwrap_or_default()
}

/// The routing declaration of the tree at `root`, a worktree of `repo`; else the reason to keep the run here.
fn read_tree(facts: &dyn Facts, root: &str, repo: &str) -> Result<DeclaredFile, LocalReason> {
    facts
        .declared_lists(root, repo)
        .map_err(|RoutingProblem { file, problem }| LocalReason::RepoRoutingDeclaration {
            file: escaped(&file),
            problem: escaped(&fold_lines(&problem)),
        })
}

/// The input globs a routed run sends of a tree of `repo`: those its own `file` gives, `declared`, in place of the ones
/// `config` lists for the repo; those when it gives no list.
fn tree_inputs(config: &Config, repo: &str, file: String, declared: Option<Vec<String>>) -> TreeInputs {
    match declared {
        Some(globs) => TreeInputs { globs, file: Some(file) },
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
    let own = repo_name(&place.checkout);
    if !eq_ignoring_case(&own, repo) || !*consented(config, &own).get(kind) {
        return None;
    }
    let DeclaredFile { file, lists } = facts.declared_lists(&place.root, &own).ok()?;
    lists.get(kind).is_some().then_some(file)
}
