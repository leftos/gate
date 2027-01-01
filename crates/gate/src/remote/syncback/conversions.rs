//! What a checkout converts of a back commit's files, by which attributes, and how much its apply writes.

use std::ffi::OsStr;

use gate_inputs::lfs::{ATTRIBUTES, SLICE_CAP, attribute_values, slices_asking};
use gate_router::escaped;

use super::{REGULAR_MODE, Target, Worktree, entries, escaped_end, see_diff};
use crate::remote::client::{Attempt, End};
use crate::remote::git::{self, GitError};
use crate::remote::watchdog;

/// The bytes the files `written` write into the worktree total, each path counted: the sizes of their blobs, asked of
/// one `git cat-file --batch-check=%(objectsize)` given the variables `set` and fed their ids, each times its weight in
/// `weights`. An answer that is not a size for each of them is the run's failure.
pub(super) fn written_size(
    attempt: &Attempt<'_, '_>,
    worktree: &Worktree<'_>,
    written: &[Written<'_>],
    weights: &[u64],
    set: &[(&str, &OsStr)],
) -> Result<u64, End> {
    if written.is_empty() {
        return Ok(0);
    }
    let blobs: Vec<&str> = written.iter().map(|file| file.id).collect();
    let ids: String = blobs.iter().flat_map(|id| [*id, "\n"]).collect();
    let args = ["cat-file", "--batch-check=%(objectsize)"];
    let call = git::Call {
        interrupt: attempt.call.interrupt,
        stdin: Some(ids.as_bytes()),
        set,
        ..git::Call::bounded(worktree.root(), &args, attempt.git)
    };
    let answer = worktree.git.output(&call).map_err(escaped_end)?;
    total(&answer, &blobs, weights).map_err(|why| unreadable(worktree.target, &args, &why))
}

/// The run's failure for git with `args` in `target`'s worktree, whose answer could not be read for `why`.
fn unreadable(target: &Target<'_>, args: &[&str], why: &str) -> End {
    escaped_end(GitError::Failed(format!("git {} failed in {}: {why}", args.join(" "), target.root)))
}

/// One file a back commit writes: the id of the blob written there, and where its path stands among every path the
/// listing names.
pub(super) struct Written<'a> {
    pub(super) id: &'a str,
    pub(super) at: usize,
}

/// The files a back commit's `diff-tree -r -z --raw` `listing` writes, one per path in the listing's order: each path
/// it adds or changes to a regular or executable file, a rename's or a copy's destination, so a blob two paths share is
/// written, and counted, twice. A deletion, whose new id is all zeros, writes nothing.
pub(super) fn written_blobs(listing: &str) -> Vec<Written<'_>> {
    let mut written = Vec::new();
    let mut at = 0;
    for entry in entries(listing) {
        let writes = entry.new_mode.starts_with(REGULAR_MODE) && !entry.new_id.bytes().all(|digit| digit == b'0');
        if writes && !entry.paths.is_empty() {
            written.push(Written {
                id: entry.new_id,
                at: at + entry.paths.len() - 1,
            });
        }
        at += entry.paths.len();
    }
    written
}

/// The arguments of the `git check-attr` call that reads [`ATTRIBUTES`] of the paths fed on its standard input.
pub(crate) const CHECK_ATTR_ARGS: [&str; 9] = [
    "check-attr",
    "-z",
    "--stdin",
    ATTRIBUTES[0],
    ATTRIBUTES[1],
    ATTRIBUTES[2],
    ATTRIBUTES[3],
    ATTRIBUTES[4],
    ATTRIBUTES[5],
];
/// What `git check-attr` says of an attribute no file sets, and of one a file unsets.
const NOT_GIVEN: [&str; 2] = ["unspecified", "unset"];
/// What the config keys of a filter driver named as `git check-attr` says of an attribute not given start with: a
/// `filter` that reads so may name that driver.
const ODD_DRIVERS: [&str; 2] = ["filter.unspecified.", "filter.unset."];
/// How many times a path the checkout converts to CRLF is counted: each LF may become two bytes.
const CRLF_WEIGHT: u64 = 2;
/// How many times a path with a `working-tree-encoding` is counted: UTF-32 writes four bytes for each one.
const ENCODED_WEIGHT: u64 = 4;

/// The checkout attributes of one listed path, as `git check-attr` gives them: `unspecified`, `set`, `unset` or the
/// value.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Attributes {
    pub(super) filter: String,
    pub(super) ident: String,
    pub(super) encoding: String,
    pub(super) text: String,
    pub(super) eol: String,
    pub(super) crlf: String,
}

/// The worktree's attributes of each of `paths`, in its order, read by `git check-attr -z --stdin` in the worktree, so
/// its own `.git/info/attributes` counts as the apply would read it, fed the paths in slices whose answers stay under
/// the runner's cap. An answer that does not give each attribute of each path is the run's failure.
pub(super) fn attributes(attempt: &Attempt<'_, '_>, worktree: &Worktree<'_>, paths: &[&str]) -> Result<Vec<Attributes>, End> {
    let args = CHECK_ATTR_ARGS;
    let mut read = Vec::with_capacity(paths.len());
    for slice in attribute_slices(paths, SLICE_CAP) {
        let fed: String = slice.iter().flat_map(|path| [*path, "\0"]).collect();
        let call = git::Call {
            interrupt: attempt.call.interrupt,
            stdin: Some(fed.as_bytes()),
            ..git::Call::bounded(worktree.root(), &args, attempt.git)
        };
        let answer = worktree.git.output(&call).map_err(escaped_end)?;
        read.extend(read_attributes(&answer, slice).map_err(|why| unreadable(worktree.target, &args, &why))?);
    }
    Ok(read)
}

/// `paths` cut into slices, in order, each holding as many paths as `git check-attr` can answer within `cap` bytes,
/// [`gate_inputs::lfs::ATTRIBUTE_ROOM`] allowed for each attribute beside the path; a path that alone needs more is a
/// slice of its own.
pub(crate) fn attribute_slices<'a>(paths: &'a [&'a str], cap: usize) -> Vec<&'a [&'a str]> {
    slices_asking(paths, ATTRIBUTES.len(), cap)
}

/// The attributes of each of `paths` from `git check-attr -z`'s `answer`: a `path`, attribute, value triple for each
/// attribute of [`ATTRIBUTES`] of each path, in their order; else why the answer cannot be read.
pub(crate) fn read_attributes(answer: &str, paths: &[&str]) -> Result<Vec<Attributes>, String> {
    let values = attribute_values(answer, paths, ATTRIBUTES)?;
    Ok(values
        .into_iter()
        .map(|values| {
            let [filter, ident, encoding, text, eol, crlf] = values.map(str::to_owned);
            Attributes {
                filter,
                ident,
                encoding,
                text,
                eol,
                crlf,
            }
        })
        .collect())
}

/// Whether an attribute `git check-attr` gave as `value` is set to anything: neither unspecified nor unset.
fn is_given(value: &str) -> bool {
    !NOT_GIVEN.contains(&value)
}

/// Whether the config `git config -z --list` gave as `listed` defines a filter driver named `unspecified` or `unset`,
/// which a path's `filter` names in the words `git check-attr` says of an attribute not given.
pub(crate) fn names_odd_driver(listed: &str) -> bool {
    listed.split('\0').any(|entry| ODD_DRIVERS.iter().any(|start| entry.starts_with(start)))
}

/// The first of `paths`, in its order, that the apply would read or write through a checkout filter, with the
/// attribute `attributes` gives it; `None` when no path is. `odd_driver` says whether the config defines a driver named
/// as an attribute not given reads.
pub(crate) fn filtered<'a>(paths: &[&'a str], attributes: &[Attributes], odd_driver: bool) -> Option<(&'a str, String)> {
    paths
        .iter()
        .zip(attributes)
        .find_map(|(path, given)| checkout_filter(given, odd_driver).map(|attribute| (*path, attribute)))
}

/// The checkout filter the attributes `given` set, as the refusal names it: `filter=<driver>`, `filter (no driver)` for
/// a `filter` set with no value, or `ident` for any `ident` given; a `filter` not given counts as `filter=<what it
/// reads>` when `odd_driver` says the config defines a driver of that name. `None` for no checkout filter.
fn checkout_filter(given: &Attributes, odd_driver: bool) -> Option<String> {
    match given.filter.as_str() {
        "set" => return Some("filter (no driver)".to_owned()),
        driver if is_given(driver) || odd_driver => return Some(format!("filter={driver}")),
        _ => {}
    }
    is_given(&given.ident).then(|| "ident".to_owned())
}

/// How `core.autocrlf` is set: `true`, `input`, or false.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AutoCrlf {
    True,
    Input,
    False,
}

/// The worktree's line-end config, as the checkout reads it: its `core.autocrlf`, and whether its `core.eol` writes
/// CRLF, as `crlf`, `native` and no setting do in Git for Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LineEnds {
    pub(super) autocrlf: AutoCrlf,
    pub(super) eol_crlf: bool,
}

impl LineEnds {
    /// The line ends `git config -z --list`'s `listed` sets, the last of each key winning as it does for git: a
    /// `core.autocrlf` is read by [`auto_crlf`], and a `core.eol` that is not `lf` is taken to write CRLF.
    pub(super) fn of(listed: &str) -> LineEnds {
        let mut autocrlf = AutoCrlf::False;
        let mut eol_crlf = true;
        for entry in listed.split('\0') {
            let (key, value) = entry.split_once('\n').map_or((entry, None), |(key, value)| (key, Some(value)));
            match key {
                "core.autocrlf" => autocrlf = auto_crlf(value),
                "core.eol" => eol_crlf = !value.is_some_and(|value| value.eq_ignore_ascii_case("lf")),
                _ => {}
            }
        }
        LineEnds { autocrlf, eol_crlf }
    }

    /// Whether a path the checkout takes as text is written with CRLF.
    fn text_is_crlf(self) -> bool {
        self.autocrlf == AutoCrlf::True || (self.autocrlf != AutoCrlf::Input && self.eol_crlf)
    }
}

/// How `core.autocrlf`'s `value` sets it, failing toward true: `false`, `no`, `off`, an empty value or a number that
/// is 0 is false, `input` is input, its letter case aside, and anything else, no value included, is true.
pub(super) fn auto_crlf(value: Option<&str>) -> AutoCrlf {
    let Some(value) = value else {
        return AutoCrlf::True;
    };
    let lower = value.to_ascii_lowercase();
    match lower.as_str() {
        "input" => AutoCrlf::Input,
        "false" | "no" | "off" | "" => AutoCrlf::False,
        number if number.parse::<i64>().is_ok_and(|number| number == 0) => AutoCrlf::False,
        _ => AutoCrlf::True,
    }
}

/// How many times each of `written` is counted toward the apply cap, in its order, by the attributes `attributes`
/// gives every listed path, under the line-end config `ends`. A file whose attributes are missing counts as much as
/// any can.
pub(super) fn weights(written: &[Written<'_>], attributes: &[Attributes], ends: LineEnds) -> Vec<u64> {
    written
        .iter()
        .map(|file| attributes.get(file.at).map_or(ENCODED_WEIGHT * CRLF_WEIGHT, |given| weight(given, ends)))
        .collect()
}

/// How many times a path with the attributes `given` is counted under the line-end config `ends`: four times with a
/// `working-tree-encoding`, twice when the checkout converts it to CRLF, and both multiplied when it does both.
pub(super) fn weight(given: &Attributes, ends: LineEnds) -> u64 {
    let encoded = if is_given(&given.encoding) { ENCODED_WEIGHT } else { 1 };
    let crlf = if converts_to_crlf(given, ends) { CRLF_WEIGHT } else { 1 };
    encoded * crlf
}

/// What a path's `text` attribute, or its legacy `crlf` attribute when `text` is not given, makes of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reading {
    /// Set: text.
    Text,
    /// Unset: binary, never converted.
    Binary,
    /// `input`: text written with LF.
    Input,
    /// `auto`: text unless git detects binary, which is not done here.
    Auto,
    /// Neither, nor another value: `core.autocrlf` decides.
    Undecided,
}

/// What the attribute value `value` makes of a path, as git reads `text` and `crlf`.
fn text_of(value: &str) -> Reading {
    match value {
        "set" => Reading::Text,
        "unset" => Reading::Binary,
        "input" => Reading::Input,
        "auto" => Reading::Auto,
        _ => Reading::Undecided,
    }
}

/// Whether the checkout may write a path with the attributes `given` with CRLF under the line-end config `ends`: its
/// `eol` is `crlf`; else not when it is binary, `input` or its `eol` is `lf`; else, as text or `auto`, when the config
/// writes text with CRLF, and when its text is undecided, when `core.autocrlf` is true.
pub(super) fn converts_to_crlf(given: &Attributes, ends: LineEnds) -> bool {
    if given.eol == "crlf" {
        return true;
    }
    let text = match text_of(&given.text) {
        Reading::Undecided => text_of(&given.crlf),
        text => text,
    };
    match text {
        Reading::Binary | Reading::Input => false,
        _ if given.eol == "lf" => false,
        Reading::Text | Reading::Auto => ends.text_is_crlf(),
        Reading::Undecided => ends.autocrlf == AutoCrlf::True,
    }
}

/// The bytes the blobs `blobs` total, from `cat-file --batch-check=%(objectsize)`'s `answer`, one line for each in
/// their order, each size times its weight in `weights`, summed up to `u64::MAX` at most; else why the answer cannot be
/// read: a line that is not a size, as `<id> missing` is not, or a line count other than the blobs'.
pub(super) fn total(answer: &str, blobs: &[&str], weights: &[u64]) -> Result<u64, String> {
    let lines: Vec<&str> = answer.lines().collect();
    if lines.len() != blobs.len() {
        return Err(format!("it answered {} line(s) for {} object(s)", lines.len(), blobs.len()));
    }
    if weights.len() != blobs.len() {
        return Err(format!("{} weight(s) were given for {} object(s)", weights.len(), blobs.len()));
    }
    lines.iter().zip(blobs).zip(weights).try_fold(0_u64, |sum, ((line, id), weight)| {
        line.parse::<u64>()
            .map(|size| sum.saturating_add(size.saturating_mul(*weight)))
            .map_err(|_| format!("it answered '{line}' for {id}"))
    })
}

/// The line said for a back commit whose files would write `size` bytes into the worktree, more than the `cap` a
/// sync-back writes; `None` when they write no more than it.
pub(super) fn written_line(size: u64, cap: u64, snapshot: &str, back: &str) -> Option<String> {
    (size > cap).then(|| {
        format!(
            "gate: remote changes not applied: they would write {} into the worktree, more than {}; {}",
            watchdog::size(size),
            watchdog::size(cap),
            see_diff(snapshot, back)
        )
    })
}

/// The line said for a back commit that writes `path` through the checkout filter `attribute`, `filter=<driver>` or
/// `ident`, which a sync-back does not take.
pub(super) fn filtered_line(path: &str, attribute: &str, snapshot: &str, back: &str) -> String {
    format!(
        "gate: remote changes not applied: {} is written through a checkout filter ({}), which a sync-back does not take; {}",
        escaped(path),
        escaped(attribute),
        see_diff(snapshot, back)
    )
}

/// The `check-attr` slicing at the runner's own cap, which a `test-seams` build never slices with, run by a test build
/// with or without the feature.
#[cfg(test)]
mod output_cap_slices {
    use std::collections::HashSet;

    use super::{ATTRIBUTES, attribute_slices, git};
    use gate_inputs::lfs::ATTRIBUTE_ROOM;

    /// The UTF-16 units of the longest path Windows opens, each at most three bytes in UTF-8: no worktree path is longer.
    const LONGEST_PATH_UNITS: usize = 32_767;

    /// The bytes `git check-attr` is planned to answer for `paths`, by the figure the slicing plans each path with.
    fn planned(paths: &[&str]) -> usize {
        paths.iter().map(|path| ATTRIBUTES.len() * (path.len() + ATTRIBUTE_ROOM)).sum()
    }

    /// Short ASCII paths, short non-ASCII ones and non-ASCII ones near the longest a worktree path can be, all distinct.
    fn mixed_paths() -> Vec<String> {
        (0..180)
            .map(|number| match number % 3 {
                0 => format!("src/file-{number}.rs"),
                1 => format!("données/été-{number}.txt"),
                _ => format!("{number:04}/{}", "日".repeat(LONGEST_PATH_UNITS - 64)),
            })
            .collect()
    }

    #[test]
    fn every_path_lands_in_exactly_one_slice_in_order_at_the_output_cap() {
        let owned = mixed_paths();
        let paths: Vec<&str> = owned.iter().map(String::as_str).collect();
        assert_eq!(paths.iter().collect::<HashSet<_>>().len(), paths.len(), "the paths are distinct");

        let slices = attribute_slices(&paths, git::OUTPUT_CAP);

        let joined = slices.concat();
        assert!(
            joined == paths,
            "the slices join back to {} path(s) of {}, not each once in order",
            joined.len(),
            paths.len()
        );
    }

    #[test]
    fn paths_whose_answers_pass_the_output_cap_take_more_than_one_slice() {
        let owned = mixed_paths();
        let paths: Vec<&str> = owned.iter().map(String::as_str).collect();
        assert!(
            planned(&paths) > git::OUTPUT_CAP,
            "the paths plan {} bytes, within the cap",
            planned(&paths)
        );

        let slices = attribute_slices(&paths, git::OUTPUT_CAP);

        assert!(slices.len() >= 2, "{} slice(s)", slices.len());
    }

    #[test]
    fn each_slice_s_planned_answer_stays_within_the_output_cap() {
        let owned = mixed_paths();
        let paths: Vec<&str> = owned.iter().map(String::as_str).collect();

        for (at, slice) in attribute_slices(&paths, git::OUTPUT_CAP).iter().enumerate() {
            assert!(planned(slice) <= git::OUTPUT_CAP, "slice {at} plans {} bytes", planned(slice));
        }
    }

    #[test]
    fn a_path_whose_answer_alone_passes_the_output_cap_is_a_slice_of_its_own() {
        let huge = "日".repeat(git::OUTPUT_CAP / 3);
        let paths = ["a.txt", huge.as_str(), "été.txt"];
        assert!(planned(&paths[1..2]) > git::OUTPUT_CAP, "the huge path plans within the cap");

        let slices = attribute_slices(&paths, git::OUTPUT_CAP);

        let sizes: Vec<usize> = slices.iter().map(|slice| slice.len()).collect();
        assert!(
            slices == [&paths[..1], &paths[1..2], &paths[2..]],
            "the huge path is not kept alone between its neighbours: slices of {sizes:?} path(s)"
        );
    }
}
