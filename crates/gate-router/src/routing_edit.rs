//! An edit of one list in the text of a repo's own routing declaration, `.gate/routing.toml` ([`edit_own_list`]): entries are
//! added to the list or taken out of it, and the rest of the text is kept as it is, comments and layout included. A list
//! the file lacks is made as `gate remote move` makes it. Nothing here reads or writes a file.

use std::ops::Range;

use toml_edit::{Document, Item, Value};

use crate::config::{BuilderOs, Config};
use crate::edit::EditVerb;
use crate::escape::escaped;
use crate::routing_file::ListKind;
use crate::routing_move::{Held, Key, ListKey, MoveRefusal, declared_table, rewritten, system, written};

/// The indent of an entry on a line of its own where the list has none to go by.
const INDENT: &str = "    ";

impl ListKey {
    /// The list that stands in place of `section` of `remote.json`: for `repos` the patterns of the builders that run `os`, for
    /// another section the key of its name. `None` for a section the file has no list for.
    #[must_use]
    pub fn of_section(section: &str, os: BuilderOs) -> Option<ListKey> {
        if section == "repos" {
            return Some(ListKey {
                kind: ListKind::Patterns,
                os: Some(os),
            });
        }
        let kind = ListKind::named(section)?;
        let is_list = !matches!(kind, ListKind::Patterns | ListKind::SendBuild | ListKind::RequireSiblings);
        is_list.then_some(ListKey { kind, os: None })
    }

    /// Whether `config` lists for `repo` what a list made in the file would stand in place of: an entry, or for `outputs` a list
    /// at all, since an empty one brings nothing back where none leaves the defaults; for the patterns, a pattern of any
    /// builder of the system.
    #[must_use]
    pub fn listed_in(self, config: &Config, repo: &str) -> bool {
        match self.kind {
            ListKind::Inputs => !config.inputs(repo).is_empty(),
            ListKind::Outputs => config.own_outputs(repo).is_some(),
            ListKind::FailureOutputs => !config.failure_outputs(repo).is_empty(),
            ListKind::NoOutputs => config.no_outputs(repo).is_ok_and(|patterns| !patterns.is_empty()),
            ListKind::CarriedFolders => config.carried_folders(repo).is_ok_and(|folders| !folders.is_empty()),
            ListKind::Patterns => self.os.is_some_and(|os| config.listed_patterns(repo, os) > 0),
            ListKind::SendBuild | ListKind::RequireSiblings => false,
        }
    }

    /// The entries the file whose table is `table` has in the list; `None` when it lacks the key.
    fn entries_of(self, table: &toml::Table) -> Option<Vec<String>> {
        let value = table.get(self.kind.name())?;
        let value = self.os.map_or(Some(value), |os| value.get(system(os)))?;
        Some(value.as_array()?.iter().filter_map(toml::Value::as_str).map(str::to_owned).collect())
    }
}

/// What an edit comes to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListEdit {
    /// The whole new file; `None` when nothing changed.
    pub text: Option<String>,
    /// What happened to each entry, one line each, in the order given.
    pub lines: Vec<String>,
}

/// Adds `entries` to the list `key` of the file whose bytes are `own`, `None` for no file, or takes each out of it wherever it
/// stands. A comment after an entry on its line goes with the entry, and so do those on the lines right above it, unless another
/// entry follows on the same line or the next, which they may be of too. The key stays when its last entry goes, since a file
/// without it would let `remote.json`'s list govern again.
///
/// # Errors
///
/// [`MoveRefusal::OwnFile`] when the file has a problem, [`MoveRefusal::Result`] when the edited one would.
pub fn edit_own_list(own: Option<&[u8]>, key: ListKey, verb: EditVerb, entries: &[String]) -> Result<ListEdit, MoveRefusal> {
    let table = own.map_or_else(|| Ok(toml::Table::new()), declared_table).map_err(MoveRefusal::OwnFile)?;
    let held = key.entries_of(&table);
    let has_key = held.is_some();
    let (lines, changes) = changes_of(held.unwrap_or_default(), verb, entries);
    let text = if changes.is_empty() {
        None
    } else if has_key {
        let change = |body: String, entry: &String| changed(&body, key, verb, entry);
        Some(rewritten(own, |body| changes.iter().try_fold(body.to_owned(), change))?)
    } else {
        let made = Key {
            key,
            held: Held::List(changes),
        };
        Some(written(own, &[&made])?)
    };
    Ok(ListEdit { text, lines })
}

/// The line of each of `entries` for a list that holds `held`, and those that change it.
fn changes_of(mut held: Vec<String>, verb: EditVerb, entries: &[String]) -> (Vec<String>, Vec<String>) {
    let mut lines = Vec::new();
    let mut changes = Vec::new();
    for entry in entries {
        let has = held.contains(entry);
        let shown = escaped(entry);
        lines.push(match (verb, has) {
            (EditVerb::Add, true) => format!("unchanged (already has {shown})"),
            (EditVerb::Add, false) => format!("+ {shown}"),
            (EditVerb::Remove, true) => format!("- {shown}"),
            (EditVerb::Remove, false) => format!("absent (no {shown})"),
        });
        match (verb, has) {
            (EditVerb::Add, false) => held.push(entry.clone()),
            (EditVerb::Remove, true) => held.retain(|other| other != entry),
            (EditVerb::Add, true) | (EditVerb::Remove, false) => continue,
        }
        changes.push(entry.clone());
    }
    (lines, changes)
}

/// `body` with `entry` added to its list `key`, or taken out of it wherever it stands.
fn changed(body: &str, key: ListKey, verb: EditVerb, entry: &str) -> Result<String, String> {
    let mut list = List::find(body, key)?;
    if verb == EditVerb::Add {
        return Ok(list.with(entry));
    }
    let mut body = body.to_owned();
    while let Some(index) = list.entries.iter().position(|(text, _)| text == entry) {
        body = list.without(index);
        list = List::find(&body, key)?;
    }
    Ok(body)
}

/// A list in the text of a file, with where its parts stand in that text.
struct List<'b> {
    body: &'b str,
    /// From its `[` through its `]`.
    span: Range<usize>,
    /// Each entry and where its string stands, quotes included.
    entries: Vec<(String, Range<usize>)>,
}

impl<'b> List<'b> {
    /// The list `key` of `body`; else why there is none.
    fn find(body: &'b str, key: ListKey) -> Result<List<'b>, String> {
        let document = Document::parse(body).map_err(|error| error.message().to_owned())?;
        let item = document.get(key.kind.name());
        let item = key.os.map_or(item, |os| item.and_then(Item::as_table_like)?.get(system(os)));
        let array = item.and_then(Item::as_array);
        let placed = array.and_then(|array| {
            let entries = array.iter().map(|value| Some((value.as_str()?.to_owned(), value.span()?)));
            Some((array.span()?, entries.collect::<Option<Vec<_>>>()?))
        });
        let (span, entries) = placed.ok_or_else(|| format!("{} is not a list of strings", key.name()))?;
        Ok(List { body, span, entries })
    }

    /// What stands between the `[` and the `]`.
    fn inside(&self) -> Range<usize> {
        self.span.start + 1..self.span.end - 1
    }

    /// What stands before the entry at `index`, back to the entry before it or the `[`; after the last one, up to the `]`.
    fn gap(&self, index: usize) -> Range<usize> {
        let inside = self.inside();
        let before = index.checked_sub(1).and_then(|index| self.entries.get(index));
        let start = before.map_or(inside.start, |(_, span)| span.end);
        let end = self.entries.get(index).map_or(inside.end, |(_, span)| span.start);
        start..end
    }

    /// Where the comma in `gap` stands, one in a comment passed over.
    fn comma_in(&self, gap: Range<usize>) -> Option<usize> {
        let mut in_comment = false;
        let comma = self.body[gap.clone()].char_indices().find(|(_, ch)| {
            match ch {
                '#' => in_comment = true,
                '\n' => in_comment = false,
                _ => {}
            }
            *ch == ',' && !in_comment
        });
        comma.map(|(at, _)| gap.start + at)
    }

    /// The body with `text` in place of `range`.
    fn splice(&self, range: Range<usize>, text: &str) -> String {
        format!("{}{text}{}", &self.body[..range.start], &self.body[range.end..])
    }

    /// Where the line that holds `at` starts.
    fn line_start(&self, at: usize) -> usize {
        self.body[..at].rfind('\n').map_or(0, |end| end + 1)
    }

    /// The body with `entry` after the last one: on its line when that one shares it with what is before it and no comment
    /// follows, else on a line of its own right below.
    fn with(&self, entry: &str) -> String {
        let entry = Value::from(entry).to_string();
        let Some((_, last)) = self.entries.last() else {
            let kept = self.body[self.inside()].trim_end();
            return self.splice(self.inside(), &format!("{kept}\n{INDENT}{entry},\n"));
        };
        let tail = self.gap(self.entries.len());
        let comment_follows = self.body[tail.clone()].split('\n').next().is_some_and(|line| line.contains('#'));
        if !comment_follows && !self.body[self.gap(self.entries.len() - 1)].contains('\n') {
            return self.splice(last.end..last.end, &format!(", {entry}"));
        }
        let comma = self.comma_in(tail.clone());
        let from = comma.map_or(last.end, |comma| comma + 1);
        let line_end = self.body[from..tail.end].find('\n').map_or(from, |at| from + at);
        let kept = &self.body[last.end..line_end];
        let comma = if comma.is_some() { "" } else { "," };
        self.splice(last.end..line_end, &format!("{comma}{kept}\n{}{entry},", self.indent_of(last.start)))
    }

    /// The indent of the line the entry at `start` is on; [`INDENT`] on the line the list starts on.
    fn indent_of(&self, start: usize) -> &'b str {
        let line = self.line_start(start);
        if line <= self.span.start {
            return INDENT;
        }
        let text = &self.body[line..start];
        &text[..text.len() - text.trim_start().len()]
    }

    /// The body without the entry at `index`; its list `[]` when nothing is left in it.
    fn without(&self, index: usize) -> String {
        let (range, text) = self.cut(index);
        let inside = self.inside();
        let comment_left = self.body[inside.start..range.start].contains('#') || self.body[range.end..inside.end].contains('#');
        if self.entries.len() == 1 && !comment_left {
            return self.splice(self.span.clone(), "[]");
        }
        self.splice(range, text)
    }

    /// What goes with the entry at `index`, and the text that takes its place.
    fn cut(&self, index: usize) -> (Range<usize>, &'static str) {
        let start = self.entries[index].1.start;
        let (before, after) = (self.gap(index), self.gap(index + 1));
        let comma = self.comma_in(after.clone());
        let from = comma.map_or(after.start, |comma| comma + 1);
        let newline = self.body[from..after.end].find('\n').map(|at| from + at);
        if newline.is_none() && index + 1 < self.entries.len() {
            return (start..after.end, "");
        }
        let line = self.line_start(start);
        if line >= before.start && self.body[line..start].trim().is_empty() {
            let end = newline.map_or(after.end, |end| end + 1);
            return (self.cut_start(index, line, end)..end, "");
        }
        if index == 0 {
            return (before.start..newline.unwrap_or(after.end), "");
        }
        let text = if comma.is_some() { "," } else { "" };
        (self.comma_in(before).unwrap_or(start)..newline.unwrap_or(from), text)
    }

    /// Where the cut of the entry at `index`, alone on the line from `line` to `end`, starts: at the comment lines right above
    /// it, but at its own line when the next entry is on the line below, since a comment above may be a heading over both.
    fn cut_start(&self, index: usize, line: usize, end: usize) -> usize {
        let next = self.entries.get(index + 1);
        if next.is_some_and(|(_, next)| !self.body[end..next.start].contains('\n')) {
            return line;
        }
        self.comments_above(line, self.gap(index).start)
    }

    /// Where the comment lines right above the line that starts at `line` start, none of them before `floor`; `line` when there
    /// are none.
    fn comments_above(&self, line: usize, floor: usize) -> usize {
        let mut first = line;
        while first > floor {
            let above = self.line_start(first - 1);
            if above < floor || !self.body[above..first].trim_start().starts_with('#') {
                break;
            }
            first = above;
        }
        first
    }
}
