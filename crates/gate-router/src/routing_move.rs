//! The text of a repo's own routing declaration, `.gate/routing.toml`, made from what the PC's routing file has for the
//! repo ([`move_lists`]): a new file, or an existing one with the keys it lacks added and the rest of its text kept. A
//! key the file declares otherwise, two lists of the PC the file has one place for, and a result [`read_lists`] refuses
//! are refused. Nothing here reads or writes a file.

use std::fmt;

use serde_json::Value;
use toml_edit::{Array, DocumentMut, Item, Table};

use crate::config::{BuilderOs, Config};
use crate::edit::EditRefusal;
use crate::escape::escaped;
use crate::like::eq_ignoring_case;
use crate::list::table_of;
use crate::routing_file::{DeclaredLists, ListKind, patterns_key, read_lists};

/// The text a new file starts with.
const HEADER: &str = "# What gate routes for this repo, and what a routed run sends and brings back.\n\n";

/// What a moved key holds, as a line says it: a list's count of entries, or `true`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MovedValue {
    /// A list of this many entries.
    Entries(usize),
    /// The answer `true`.
    True,
}

impl fmt::Display for MovedValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MovedValue::Entries(count) => write!(f, "{count}"),
            MovedValue::True => f.write_str("true"),
        }
    }
}

/// A key of the repo's own file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListKey {
    /// The kind of the key.
    pub kind: ListKind,
    /// The system of a key of the `patterns` table; `None` for a root key.
    pub os: Option<BuilderOs>,
}

impl ListKey {
    /// The key as the lines name it: `outputs`, `patterns.windows`.
    #[must_use]
    pub fn name(self) -> &'static str {
        self.os.map_or(self.kind.name(), patterns_key)
    }

    /// Whether a file that declares `lists` has the key.
    #[must_use]
    pub fn declared_in(self, lists: &DeclaredLists) -> bool {
        self.os.map_or_else(|| lists.has(self.kind), |os| lists.patterns.of(os).is_some())
    }
}

/// One key the PC's routing file has a value for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MovedKey {
    /// The key as the lines name it: `outputs`, `patterns.windows`.
    pub name: &'static str,
    /// What it holds.
    pub value: MovedValue,
    /// Whether the file declares it already, the same.
    pub present: bool,
}

/// What a move comes to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Moved {
    /// The whole new file; `None` when the file declares every key already.
    pub text: Option<String>,
    /// Every key the PC's routing file has a value for, in the order a new file holds them.
    pub keys: Vec<MovedKey>,
    /// The kinds of those keys, in [`ListKind::ALL`]'s order.
    pub kinds: Vec<ListKind>,
}

/// Why a move was refused; nothing is to be written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MoveRefusal {
    /// The PC's routing file cannot be read, or cannot be edited, as `gate remote add` says it.
    Remote(EditRefusal),
    /// A section, or the repo's `repoRouting` entry, cannot be used: why.
    Unusable(String),
    /// Two lists for the builders of one system differ: how each is named, and the system.
    ListsDiffer {
        /// The first list.
        first: String,
        /// The one that differs from it.
        second: String,
        /// The system whose builders both are for.
        os: BuilderOs,
    },
    /// The PC's routing file has nothing of the repo, named as given, that the repo's file may hold.
    Nothing(String),
    /// The file there already has this problem.
    OwnFile(String),
    /// The file there already declares this key with another value.
    Declared(&'static str),
    /// The file as it would be written has this problem.
    Result(String),
}

impl fmt::Display for MoveRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MoveRefusal::Remote(refusal) => refusal.fmt(f),
            MoveRefusal::Unusable(why) => f.write_str(why),
            MoveRefusal::ListsDiffer { first, second, os } => write!(
                f,
                "{first} and {second} differ, and the file holds one list for {}; make them equal first",
                system(*os)
            ),
            MoveRefusal::Nothing(repo) => write!(f, "remote.json has nothing of {} that its own file may hold", escaped(repo)),
            MoveRefusal::OwnFile(problem) => write!(f, "the file has a problem: {problem}"),
            MoveRefusal::Declared(key) => write!(f, "the file already declares {key}, and not as remote.json has it; make them equal first"),
            MoveRefusal::Result(problem) => write!(f, "the file would have a problem: {problem}"),
        }
    }
}

/// What the PC's routing file has for one key of the repo's file.
pub(crate) enum Held {
    List(Vec<String>),
    True,
}

/// One key of the repo's file with what the PC's routing file has for it.
pub(crate) struct Key {
    pub(crate) key: ListKey,
    pub(crate) held: Held,
}

impl Key {
    fn value(&self) -> MovedValue {
        match &self.held {
            Held::List(entries) => MovedValue::Entries(entries.len()),
            Held::True => MovedValue::True,
        }
    }

    /// Whether the file whose table is `declared` has this key with the same value; `None` when it lacks it.
    fn declared_same(&self, declared: &toml::Table) -> Option<bool> {
        let value = declared.get(self.key.kind.name())?;
        let value = self.key.os.map_or(Some(value), |os| value.get(system(os)))?;
        Some(match &self.held {
            Held::True => value.as_bool() == Some(true),
            Held::List(entries) => value
                .as_array()
                .is_some_and(|items| items.iter().map(toml::Value::as_str).eq(entries.iter().map(|entry| Some(entry.as_str())))),
        })
    }

    /// The value as the file is written: a list one entry a line.
    fn item(&self) -> Item {
        let Held::List(entries) = &self.held else {
            return toml_edit::value(true);
        };
        let mut array = Array::new();
        for entry in entries {
            array.push_formatted(toml_edit::Value::from(entry.as_str()).decorated("\n    ", ""));
        }
        if !entries.is_empty() {
            array.set_trailing_comma(true);
            array.set_trailing("\n");
        }
        toml_edit::value(array)
    }
}

/// The key of `patterns` for the builders that run `os`.
pub(crate) fn system(os: BuilderOs) -> &'static str {
    match os {
        BuilderOs::Windows => "windows",
        BuilderOs::Macos => "macos",
    }
}

/// The routing declaration of `repo` holding what the PC's routing file, whose text is `remote_json`, has for it: made
/// new, or `own`, the bytes of the one there already, with the keys it lacks added. Section and repo names match in any
/// letter case.
///
/// # Errors
///
/// [`MoveRefusal`]: a routing file that cannot be read or holds comments, a section of it that cannot be used, two lists
/// of one system that differ, nothing to move, an `own` that has a problem or declares a key otherwise, or a result
/// [`read_lists`] refuses.
pub fn move_lists(remote_json: &str, repo: &str, own: Option<&[u8]>) -> Result<Moved, MoveRefusal> {
    let held = held_keys(remote_json, repo)?;
    let declared = own.map_or_else(|| Ok(toml::Table::new()), declared_table).map_err(MoveRefusal::OwnFile)?;
    let mut keys = Vec::new();
    let mut missing = Vec::new();
    for key in &held {
        let same = key.declared_same(&declared);
        match same {
            Some(false) => return Err(MoveRefusal::Declared(key.key.name())),
            Some(true) => {}
            None => missing.push(key),
        }
        keys.push(MovedKey {
            name: key.key.name(),
            value: key.value(),
            present: same.is_some(),
        });
    }
    let text = if missing.is_empty() { None } else { Some(written(own, &missing)?) };
    let has = |kind: &ListKind| held.iter().any(|held| held.key.kind == *kind);
    let kinds = ListKind::ALL.into_iter().filter(has).collect();
    Ok(Moved { text, keys, kinds })
}

/// The table of the file whose bytes are `own`, or its first problem, [`read_lists`]'s included.
pub(crate) fn declared_table(own: &[u8]) -> Result<toml::Table, String> {
    read_lists(own)?;
    table_of(own)
}

/// The keys of `repo`'s own file that the routing file whose text is `remote_json` has a value for, in the order a new file
/// holds them; none is an empty list, and two lists of one system that differ are one key.
///
/// # Errors
///
/// [`MoveRefusal`]: a routing file that cannot be read or holds comments, or a section of it that cannot be used.
pub fn remote_keys(remote_json: &str, repo: &str) -> Result<Vec<ListKey>, MoveRefusal> {
    let (file, config) = parsed(remote_json)?;
    let mut keys: Vec<ListKey> = root_keys(&file, &config, repo)?.iter().map(|held| held.key).collect();
    for os in [BuilderOs::Windows, BuilderOs::Macos] {
        if !matches!(patterns_for(&file, &config, os, repo), Ok(None)) {
            keys.push(ListKey {
                kind: ListKind::Patterns,
                os: Some(os),
            });
        }
    }
    Ok(keys)
}

/// The routing file whose text is `remote_json`, as its value and as it reads.
fn parsed(remote_json: &str) -> Result<(Value, Config), MoveRefusal> {
    let config = Config::parse(remote_json).map_err(|reason| MoveRefusal::Remote(EditRefusal::Unusable(reason)))?;
    let body = remote_json.strip_prefix('\u{feff}').unwrap_or(remote_json);
    let file = serde_json::from_str(body).map_err(|_| MoveRefusal::Remote(EditRefusal::Comments))?;
    Ok((file, config))
}

/// What the routing file has for each root key of `repo`'s own file.
fn root_keys(file: &Value, config: &Config, repo: &str) -> Result<Vec<Key>, MoveRefusal> {
    let unusable = |why: &str| MoveRefusal::Unusable(why.to_owned());
    config.repo_kinds(repo).map_err(unusable)?;
    let mut keys = Vec::new();
    for kind in ListKind::ALL {
        let held = held_at_root(file, config, kind, repo).map_err(unusable)?;
        keys.extend(held.map(|held| Key {
            key: ListKey { kind, os: None },
            held,
        }));
    }
    Ok(keys)
}

/// What the routing file whose text is `remote_json` has for each key of `repo`'s own file, in the order a new one
/// holds them: the root keys, then the lists of `patterns`.
fn held_keys(remote_json: &str, repo: &str) -> Result<Vec<Key>, MoveRefusal> {
    let (file, config) = parsed(remote_json)?;
    let mut keys = root_keys(&file, &config, repo)?;
    for os in [BuilderOs::Windows, BuilderOs::Macos] {
        let list = patterns_for(&file, &config, os, repo)?;
        keys.extend(list.map(|entries| Key {
            key: ListKey {
                kind: ListKind::Patterns,
                os: Some(os),
            },
            held: Held::List(entries),
        }));
    }
    if keys.is_empty() {
        return Err(MoveRefusal::Nothing(repo.to_owned()));
    }
    Ok(keys)
}

/// What the routing file has for `repo` in the top-level section the root key `kind` replaces; none for `patterns`, which
/// is no root key. `Err` with why the section cannot be used.
fn held_at_root<'c>(file: &Value, config: &'c Config, kind: ListKind, repo: &str) -> Result<Option<Held>, &'c str> {
    match kind {
        ListKind::Patterns => return Ok(None),
        ListKind::SendBuild => return Ok(config.send_build_allowed(repo)?.then_some(Held::True)),
        ListKind::RequireSiblings => return Ok(config.siblings_required(repo)?.then_some(Held::True)),
        ListKind::NoOutputs => {
            config.no_outputs(repo)?;
        }
        ListKind::CarriedFolders => {
            config.carried_folders(repo)?;
        }
        ListKind::Inputs | ListKind::Outputs | ListKind::FailureOutputs => {}
    }
    Ok(list_in(file, kind.name(), repo).map(Held::List))
}

/// The one list of patterns the routing file has for `repo` on the builders that run `os`, routed or not: the top-level
/// `repos`' for Windows and each `builders` entry's own, all equal; `None` when none names the repo.
fn patterns_for(file: &Value, config: &Config, os: BuilderOs, repo: &str) -> Result<Option<Vec<String>>, MoveRefusal> {
    let label = |prefix: &str| format!("{prefix}repos.{}", escaped(repo));
    let top = (os == BuilderOs::Windows).then_some(file);
    let top = top.and_then(|file| list_in(file, "repos", repo)).map(|list| (label(""), list));
    let entries = lookup(file, "builders").and_then(Value::as_array).into_iter().flatten();
    let listed = config
        .builder_entries()
        .zip(entries)
        .enumerate()
        .filter(|(_, (builder, _))| builder.os == os)
        .filter_map(|(index, (_, entry))| Some((label(&format!("builders[{index}].")), list_in(entry, "repos", repo)?)));
    let mut lists = top.into_iter().chain(listed);
    let Some((first, list)) = lists.next() else {
        return Ok(None);
    };
    match lists.find(|(_, other)| *other != list) {
        Some((second, _)) => Err(MoveRefusal::ListsDiffer { first, second, os }),
        None => Ok(Some(list)),
    }
}

/// The strings `scope` lists for `repo` in `section`, a section [`Config::parse`] or its getter has judged; `None` when
/// it has no such list.
fn list_in(scope: &Value, section: &str, repo: &str) -> Option<Vec<String>> {
    let items = lookup(lookup(scope, section)?, repo)?.as_array()?;
    Some(items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
}

/// The value of the object `scope`'s key `name`, matched in any letter case.
fn lookup<'v>(scope: &'v Value, name: &str) -> Option<&'v Value> {
    let (_, value) = scope.as_object()?.iter().find(|(key, _)| eq_ignoring_case(key, name))?;
    Some(value)
}

/// The text of `own`, or of a new file, with the keys `missing` added.
pub(crate) fn written(own: Option<&[u8]>, missing: &[&Key]) -> Result<String, MoveRefusal> {
    rewritten(own, |body| {
        let mut document: DocumentMut = body.parse().map_err(|error: toml_edit::TomlError| error.message().to_owned())?;
        add_keys(&mut document, missing);
        Ok(document.to_string())
    })
}

/// The text of `own`, or of a new file, as `edit` rewrites it, its byte order mark and its line ends kept: `edit` is handed
/// the text with neither, and answers with the file's problem when it cannot read it.
pub(crate) fn rewritten(own: Option<&[u8]>, edit: impl FnOnce(&str) -> Result<String, String>) -> Result<String, MoveRefusal> {
    let whole = own
        .map_or(Ok(HEADER), std::str::from_utf8)
        .map_err(|error| MoveRefusal::OwnFile(error.to_string()))?;
    let (bom, body) = whole.strip_prefix('\u{feff}').map_or(("", whole), |body| ("\u{feff}", body));
    // The writer ends its lines in LF alone, so a file in CRLF is edited in LF and turned back.
    let crlf = body.contains("\r\n");
    let edited = edit(&body.replace("\r\n", "\n")).map_err(MoveRefusal::OwnFile)?;
    let edited = if crlf { edited.replace('\n', "\r\n") } else { edited };
    let text = format!("{bom}{edited}");
    read_lists(text.as_bytes()).map_err(MoveRefusal::Result)?;
    Ok(text)
}

/// Adds `missing` to `document`: the root keys after the ones it has, and the lists of `patterns` at the end of that
/// table, made when it has none.
fn add_keys(document: &mut DocumentMut, missing: &[&Key]) {
    let (roots, patterns): (Vec<&Key>, Vec<&Key>) = missing.iter().partition(|key| key.key.os.is_none());
    let mut head = take_head(document, !roots.is_empty());
    for key in roots {
        document.insert(key.key.name(), key.item());
        if let Some(head) = head.take()
            && let Some(mut added) = document.key_mut(key.key.name())
        {
            added.leaf_decor_mut().set_prefix(head);
        }
    }
    let table_name = ListKind::Patterns.name();
    if !patterns.is_empty() && !document.contains_key(table_name) {
        let mut table = Table::new();
        table.decor_mut().set_prefix(head.unwrap_or_else(|| "\n".to_owned()));
        document.insert(table_name, Item::Table(table));
    }
    let table = document.get_mut(table_name).and_then(Item::as_table_like_mut);
    if let Some(table) = table {
        for (os, key) in patterns.iter().filter_map(|key| Some((key.key.os?, key))) {
            table.insert(system(os), key.item());
        }
    }
}

/// Takes out of `document` the text that is to stay above the first key added: all of a file with no key, and, when a
/// root key is added above a `[patterns]` table that is the file's first, the text before the table up to its last blank
/// line, the rest staying with the table. `None` when the added keys follow one the file has.
fn take_head(document: &mut DocumentMut, adds_root: bool) -> Option<String> {
    if document.is_empty() {
        let mut head = document.trailing().as_str().unwrap_or_default().to_owned();
        if !head.is_empty() && !head.ends_with('\n') {
            head.push('\n');
        }
        document.set_trailing("");
        return Some(head);
    }
    let root_is_bare = document.iter().all(|(_, item)| item.as_table().is_some_and(|table| !table.is_dotted()));
    if !adds_root || !root_is_bare {
        return None;
    }
    let decor = document.get_mut(ListKind::Patterns.name())?.as_table_mut()?.decor_mut();
    let before = decor.prefix().and_then(|prefix| prefix.as_str()).unwrap_or_default().to_owned();
    let (head, rest) = before.split_at(before.rfind("\n\n").map_or(0, |at| at + 2));
    decor.set_prefix(format!("\n{rest}"));
    Some(head.to_owned())
}
