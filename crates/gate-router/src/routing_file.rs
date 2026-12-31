//! The repo's own routing declaration, `.gate/routing.toml`, read from its bytes ([`read_inputs`]): the input globs a
//! routed run of the repo sends, in place of the ones `remote.json` lists for it. The file acts only once `remote.json`'s
//! `repoRouting` names the repo and the kind `inputs` ([`Config::repo_inputs_allowed`]). Nothing here reads a file; the
//! caller hands over its bytes.
//!
//! The file holds one key, `inputs`, an array of at most [`MOST_INPUTS`] globs; an empty array declares none, and a file
//! without the key leaves `remote.json`'s list in place. Any other key is a problem. A glob is first judged as an `inputs`
//! entry of `remote.json` is, then refused when it could reach outside the worktree, when it names a `.gate` or
//! `.claude` folder, or when it could reach every folder of the root ([`refusal`]). Only a glob that names `.gate` or
//! `.claude` is refused for it: a wildcard after the first name may still reach one nested below the root's first folder.
//! The reader stops at the first problem it finds: the count of entries is checked
//! against the cap before any entry, then the entries in file order.

use serde_json::Value;

use crate::config::{Config, judge_glob};
use crate::decide::{Facts, LocalReason, Place, fold_lines};
use crate::escape::escaped;
use crate::key::repo_name;
use crate::like::eq_ignoring_case;
use crate::list::{not_a_key, read_entries, table_of};

/// The file's name in `.gate`.
pub const ROUTING_NAME: &str = "routing.toml";
/// The most input globs the file may declare.
pub const MOST_INPUTS: usize = 64;
/// The file's one key, and the one kind of list a `repoRouting` entry consents to.
const INPUTS: &str = "inputs";

/// `remote.json`'s `repoRouting` table: each repo name with whether its own file may declare its input globs, or why its
/// entry cannot be used; or why the whole table cannot be.
pub(crate) type RepoRouting = Result<Vec<(String, Result<bool, String>)>, String>;

/// The list the file of one tree declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredInputs {
    /// How the lines name the file: `.gate/routing.toml` for the worktree's own, else its full path.
    pub file: String,
    /// Its input globs, in file order.
    pub globs: Vec<String>,
}

/// The input globs of one tree and where they are listed.
pub(crate) struct TreeInputs {
    /// The globs a routed run sends of the tree.
    pub(crate) globs: Vec<String>,
    /// How the lines name the tree's routing declaration when it gave the globs ([`DeclaredInputs::file`]); `None` when
    /// they are `remote.json`'s.
    pub(crate) file: Option<String>,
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

/// Whether the `repoRouting` entry `kinds` of `repo` names the kind `inputs`; else why it cannot be used: no array, or an
/// item that is no kind.
fn judge_kinds(repo: &str, kinds: &Value) -> Result<bool, String> {
    let Value::Array(kinds) = kinds else {
        return Err(format!("repoRouting.{repo:?} is not an array of strings"));
    };
    for (index, kind) in kinds.iter().enumerate() {
        judge_kind(kind).map_err(|reason| format!("repoRouting.{repo:?}[{index}] {reason}"))?;
    }
    Ok(!kinds.is_empty())
}

/// Whether the item `kind` of a `repoRouting` entry is a kind; else why it is none.
pub(crate) fn judge_kind(kind: &Value) -> Result<(), &'static str> {
    match kind.as_str() {
        Some(INPUTS) => Ok(()),
        Some(text) if !text.is_empty() => Err("is not a kind (inputs)"),
        _ => Err("is not a non-empty string"),
    }
}

/// The input globs the routing declaration whose bytes are `bytes` declares, in file order, as written, a leading byte
/// order mark skipped; `None` when it has no `inputs` key.
///
/// # Errors
///
/// The file's first problem, such as `inputs[1] starts with /: "/data/**"`: bytes that are not UTF-8 or not TOML, a key
/// other than `inputs`, an `inputs` that is not an array, more than [`MOST_INPUTS`] entries, or an entry that is not a
/// string, is empty or is no glob the file may declare.
pub fn read_inputs(bytes: &[u8]) -> Result<Option<Vec<String>>, String> {
    let mut inputs = None;
    for (name, value) in table_of(bytes)? {
        if name != INPUTS {
            return Err(not_a_key(&name, INPUTS));
        }
        inputs = Some(read_entries(value, INPUTS, MOST_INPUTS, &glob_of)?);
    }
    Ok(inputs)
}

/// Whether the routing declaration whose bytes are `bytes` can be read whole: UTF-8 text that is TOML, whatever problem
/// [`read_inputs`] finds in what it declares.
#[must_use]
pub fn reads_whole(bytes: &[u8]) -> bool {
    table_of(bytes).is_ok()
}

/// The glob the non-empty entry `text` at `index` gives; `Err` with its problem when the file may not declare it.
fn glob_of(index: usize, text: &str) -> Result<String, String> {
    let why = judge_glob(INPUTS, text).err().or_else(|| refusal(text));
    why.map_or_else(|| Ok(text.to_owned()), |why| Err(format!("{INPUTS}[{index}] {why}: {text:?}")))
}

/// Why the file may not declare the glob `text`, though `remote.json` may list it; `None` when it may.
fn refusal(text: &str) -> Option<&'static str> {
    let names: Vec<&str> = text.split('/').collect();
    let any_is = |refused: [&str; 2]| names.iter().any(|name| refused.iter().any(|refused| name.eq_ignore_ascii_case(refused)));
    let drive = matches!(text.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic());
    [
        (text.contains('\\'), "holds a \\, where names are separated by /"),
        (text.starts_with('/'), "starts with /"),
        (drive, "starts with a drive letter"),
        (any_is([".", ".."]), "holds a . or .. name"),
        (any_is([".gate", ".claude"]), "holds a .gate or .claude name"),
        (names[0].contains(['*', '?']), "holds a wildcard in its first name"),
    ]
    .into_iter()
    .find_map(|(refused, why)| refused.then_some(why))
}

/// The line the log gets for a tree whose input globs came from its routing declaration, which the lines name `file`.
#[must_use]
pub fn inputs_line(file: &str) -> String {
    format!("gate: inputs from {}", escaped(file))
}

/// The input globs a routed run sends of the tree at `root`, a worktree of `repo`: the ones its own file declares, once
/// `config` lets that repo's file declare them, in place of the ones `config` lists for the repo; those when the file is
/// missing or declares no list, and for a repo without that consent, whose file is not asked for.
///
/// # Errors
///
/// The reason to keep the run here, when a file that may declare them cannot be read or has a problem.
pub(crate) fn tree_inputs(config: &Config, facts: &dyn Facts, root: &str, repo: &str) -> Result<TreeInputs, LocalReason> {
    let listed = || TreeInputs {
        globs: config.inputs(repo),
        file: None,
    };
    if config.repo_inputs_allowed(repo) != Ok(true) {
        return Ok(listed());
    }
    match facts.declared_inputs(root, repo) {
        Ok(declared) => Ok(declared.map_or_else(listed, |DeclaredInputs { file, globs }| TreeInputs { globs, file: Some(file) })),
        Err(RoutingProblem { file, problem }) => Err(LocalReason::RepoRoutingDeclaration {
            file: escaped(&file),
            problem: escaped(&fold_lines(&problem)),
        }),
    }
}

/// How the lines name the routing declaration whose list governs the worktree at `place` in place of the `inputs` that
/// `config` lists for `repo` ([`tree_inputs`]). `None` when `config`'s list governs, when the file has a problem, or
/// when the worktree is not one of `repo`: its main checkout's [`repo_name`] is compared with `repo` in any letter case.
#[must_use]
pub fn shadowing_file(repo: &str, config: &Config, place: &Place, facts: &dyn Facts) -> Option<String> {
    let own = repo_name(&place.checkout);
    if !eq_ignoring_case(&own, repo) {
        return None;
    }
    tree_inputs(config, facts, &place.root, &own).ok()?.file
}
