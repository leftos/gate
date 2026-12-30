//! The learned durations: the key a run is filed under, its normalised command, each key's recent passing runs, failure
//! count and newest release, and the estimate of how long a run of a key takes.
//!
//! The histories are kept on disk in the shard files of [`read_store`](crate::read_store) and
//! [`record_run`](crate::record_run), and rebuilt from the journal by [`rebuild_store`](crate::rebuild_store). Nothing here
//! runs git: the caller supplies where a run's folder sits ([`KeyPlace`]), and a folder git cannot place is placed by its
//! path's shape ([`place_by_shape`]).

use std::collections::{BTreeMap, BTreeSet};

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::duration_family::{ARGS, FILES, FILES_FLAGS, FILTER, family_words};
use crate::duration_shards::Shard;
use crate::journal::{ELIDED, is_worktrees_folder, nearest_rank, quote_word, split_words, worktree_path};
use crate::journal_writer::RunFacts;
use crate::root::root_hash;
use crate::verdict::Verdict;

/// The rules that make the keys and that file runs under them, named by the store's folder; a change to either bumps it, so
/// a build with other rules keeps a store of its own.
pub const KEY_VERSION: u64 = 3;
/// How many of a key's newest passing runs the estimate looks at, at most.
const WINDOW_RUNS: usize = 30;
/// How many of a key's newest passing cold runs it keeps, at most.
const COLD_RUNS: usize = 10;
/// How old a passing run may be for the estimate to look at it, and a key's newest release for the store to keep it.
const WINDOW_AGE: SignedDuration = SignedDuration::from_hours(14 * 24);
/// How many passing runs in the window a key needs for an estimate.
const MIN_RUNS: usize = 5;
/// How many passing runs in the window a key needs for a builder's score.
const MIN_SCORE_RUNS: usize = 3;
/// How many passing cold runs in the window a key needs for a cold gap.
const MIN_COLD_RUNS: usize = 3;
/// How many of the newest runs the usual time is the median of.
const RECENT_RUNS: usize = 5;
/// The characters a key keeps before its hash is appended.
const KEY_CAP: usize = 200;
/// What a commit hash becomes.
const SHA: &str = "<sha>";
/// Where a run's folder sits, as git places it; the caller asks git, this crate never does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyPlace {
    /// A folder inside a git worktree.
    InGit {
        /// The main checkout's folder name, shared by every worktree of the repo.
        repo: String,
        /// The folder relative to the worktree root, empty at the root; `\` reads as `/` and an outer `/` is dropped.
        sub: String,
        /// The worktree root's full path, which a command word under it loses.
        worktree_root: String,
    },
    /// A folder outside git, keyed on its full path with `/` separators, in ASCII lower case, without a closing `/`.
    OutsideGit {
        /// The folder's full path.
        cwd: String,
    },
}

impl KeyPlace {
    /// The key's folder part: `repo[/sub]`, or the full path outside git as [`KeyPlace::OutsideGit`] keys it.
    fn folder(&self) -> String {
        match self {
            KeyPlace::InGit { repo, sub, .. } => {
                let sub = sub.replace('\\', "/");
                let sub = sub.trim_matches('/');
                if sub.is_empty() { repo.clone() } else { format!("{repo}/{sub}") }
            }
            KeyPlace::OutsideGit { cwd } => {
                let cwd = cwd.replace('\\', "/").to_ascii_lowercase();
                let trimmed = cwd.trim_end_matches('/');
                if trimmed.is_empty() { cwd } else { trimmed.to_owned() }
            }
        }
    }

    pub(crate) fn worktree_root(&self) -> Option<&str> {
        match self {
            KeyPlace::InGit { worktree_root, .. } => Some(worktree_root),
            KeyPlace::OutsideGit { .. } => None,
        }
    }
}

/// A component after a slug folder that may be a paired repository's worktree, as [`place_by_shape`] asks about it. Every
/// path has `/` between its components.
#[derive(Clone, Copy, Debug)]
pub struct Beside<'a> {
    /// The folder that holds the worktrees folder.
    pub parent: &'a str,
    /// The repository the worktrees folder is named for.
    pub repo: &'a str,
    /// The slug folder's full path.
    pub slug_folder: &'a str,
    /// The component after the slug.
    pub component: &'a str,
}

/// Where a folder git cannot place sits, by its path's shape: a path with a component `{repo}.wt` (the extension in
/// any case) followed by a slug is in a worktree, and any other path is outside git.
///
/// The slug folder of paired worktrees holds one worktree per repository, so when `is_paired` says the component after the
/// slug is such a worktree ([`Beside`]), the path is in the component's repository, under the worktree root that ends at
/// the component. Else it is in repo `{repo}`, under the worktree root
/// that ends at the slug. The key's sub-folder is what follows the worktree root.
#[must_use]
pub fn place_by_shape(cwd: &str, is_paired: impl Fn(&Beside<'_>) -> bool) -> KeyPlace {
    let components: Vec<&str> = cwd.split(['/', '\\']).collect();
    let worktrees = components.iter().position(|component| is_worktrees_folder(component));
    if let Some(at) = worktrees
        && components.get(at + 1).is_some_and(|slug| !slug.is_empty())
    {
        let folder = components[at];
        let named = &folder[..folder.len() - ".wt".len()];
        let (parent, slug_folder) = (components[..at].join("/"), components[..=at + 1].join("/"));
        let paired = components.get(at + 2).filter(|component| {
            let beside = Beside {
                parent: &parent,
                repo: named,
                slug_folder: &slug_folder,
                component,
            };
            !component.is_empty() && is_paired(&beside)
        });
        let (repo, root_end) = match paired {
            Some(name) => (*name, at + 2),
            None => (named, at + 1),
        };
        return KeyPlace::InGit {
            repo: repo.to_owned(),
            sub: components[root_end + 1..].join("/"),
            worktree_root: components[..=root_end].join("/"),
        };
    }
    KeyPlace::OutsideGit { cwd: cwd.to_owned() }
}

/// What a run's key is made of.
#[derive(Clone, Copy, Debug)]
pub struct KeyInputs<'a> {
    /// Where the run's folder sits.
    pub folder: &'a KeyPlace,
    /// The build box a routed run ran on, as `user@host`; `None` for a run on this machine.
    pub remote_host: Option<&'a str>,
    /// True for a critical gate.
    pub critical: bool,
    /// The system temp root, whose paths a command word loses; `None` when there is none.
    pub temp_root: Option<&'a str>,
    /// The gated command as one line, as the journal holds it.
    pub command: &'a str,
}

/// A command's words with what varies between runs of one command taken out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NormalizedCommand {
    /// The command with its filter values, path words and script arguments kept.
    pub exact: String,
    /// The command with its filters, path words and script arguments folded into placeholders.
    pub family: String,
}

/// The keys a run is filed under: `{place}:{class}:{folder} | {normalised command}`, made by [`duration_key`]. The shard of
/// each is that of its text without the place, taken before a long key is cut, so a command has the same shards here and
/// on every builder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DurationKey {
    /// The key with the command's filter values kept.
    pub exact: String,
    /// The key with the command's family form; the same as `exact` for a command with nothing to fold.
    pub family: String,
    exact_shard: Shard,
    family_shard: Shard,
}

impl DurationKey {
    /// The shard of the exact key.
    #[must_use]
    pub fn exact_shard(&self) -> Shard {
        self.exact_shard
    }

    /// The shard of the family key.
    #[must_use]
    pub fn family_shard(&self) -> Shard {
        self.family_shard
    }

    /// The keys a run is filed under, each with its shard, the exact one first: one for a command without filters.
    pub(crate) fn names(&self) -> impl Iterator<Item = (Shard, &str)> {
        let family = (self.family != self.exact).then_some((self.family_shard, self.family.as_str()));
        std::iter::once((self.exact_shard, self.exact.as_str())).chain(family)
    }

    /// The shards the two keys fall in, the exact one's first: one when both fall in it.
    pub(crate) fn shards(&self) -> impl Iterator<Item = Shard> {
        let family = (self.family_shard != self.exact_shard).then_some(self.family_shard);
        std::iter::once(self.exact_shard).chain(family)
    }
}

/// The keys of a run: `place` is `local` or `remote:{host}`, `class` is `crit` for a critical gate or empty, `folder` is
/// `repo[/sub]` or the full path outside git, and the command is normalised by [`normalize_for_durations`]. A key over
/// 200 characters is cut to its first 200 followed by the first 8 hex digits of the whole key's SHA-256.
#[must_use]
pub fn duration_key(inputs: &KeyInputs<'_>) -> DurationKey {
    let command = normalize_for_durations(inputs.command, inputs.folder.worktree_root(), inputs.temp_root);
    let place = inputs.remote_host.map_or_else(|| "local".to_owned(), |host| format!("remote:{host}"));
    let class = if inputs.critical { "crit" } else { "" };
    let folder = inputs.folder.folder();
    let [exact_text, family_text] = [command.exact, command.family].map(|command| format!("{class}:{folder} | {command}"));
    DurationKey {
        exact: capped(format!("{place}:{exact_text}")),
        family: capped(format!("{place}:{family_text}")),
        exact_shard: Shard::of(&exact_text),
        family_shard: Shard::of(&family_text),
    }
}

/// `key` cut to [`KEY_CAP`] characters plus 8 hex digits of its SHA-256 when it is longer.
fn capped(key: String) -> String {
    let Some((cut, _)) = key.char_indices().nth(KEY_CAP) else {
        return key;
    };
    format!("{}{}", &key[..cut], root_hash(&key))
}

/// The command as the durations key holds it. The words are split as [`normalize_command`](crate::normalize_command)
/// splits them, the rules below run on each unquoted word in order, and the words are written back quoted as it writes
/// them:
///
/// 1. the first word becomes its file name without `.exe`, `.cmd` or `.bat` (any case, as often as they end it);
/// 2. a word starting with `worktree_root` loses it, with `/` separators (`.` when nothing follows); any other absolute
///    path with a component ending `.wt` becomes what follows the worktree's folder; a word starting `-` holding `=` has
///    this rule applied to what follows its first `=`;
/// 3. a word starting `.tmp/` or `.tmp\`, or naming `temp_root` or a path under it, becomes `…`;
/// 4. a word of 7 to 40 hex digits holding a digit and a letter becomes `<sha>`;
/// 5. the words after `--include` or `--files`, up to the next word starting with `-`, `<filter>` or `<args>`, become one
///    `<files>`;
/// 6. the family form is made from the words of the rules above by three passes, in this order:
///    - filters: `-Filter` (any case), a `--filter*` flag, `-E` after `nextest`, `-k` after `pytest` or `unittest`, or
///      `-t` after `vitest` (an earlier word, the program's counted, any ASCII case), and the words after it up to the next
///      one starting with `-`, `<filter>` or `<args>`, become one `<filter>`, as does `--filter*=value` by itself; a flag
///      without a value stays, and a `<filter>` never follows another;
///    - files: after the first of the first 8 words that is `csharpier`, `biome`, `vitest`, `prettier`, `eslint`, `oxlint`,
///      `oxfmt`, `ruff` or `pytest` (any ASCII case), the path words become one `<files>` where the first stood, a path
///      after `--config`, `-c`, `-p` or `--rootdir` kept; a path word is no flag or placeholder, and holds `/` or `\`, is
///      `…`, or ends in a source or settings file's extension;
///    - arguments: after the script that `pwsh`, `powershell`, `python`, `uv`, `node`, `bash` or `pnpm node` runs, or
///      after the first `--` of `dotnet run`, `cargo run`, `blender` or `godot*`, only `<filter>`, the flags (without
///      their `=value`) and a first word that is a subcommand or a script stay, each once, and `<args>` stands for what
///      was left out.
///
/// Roots match without regard to ASCII case or to `/` against `\`, and only at a folder boundary.
#[must_use]
pub fn normalize_for_durations(command: &str, worktree_root: Option<&str>, temp_root: Option<&str>) -> NormalizedCommand {
    let words: Vec<String> = split_words(command)
        .into_iter()
        .enumerate()
        .map(|(index, word)| {
            let word = if index == 0 { program_name(&word) } else { word };
            rewrite(&word, worktree_root, temp_root)
        })
        .collect();
    let words = collapse_files(words);
    let family = family_words(&words);
    NormalizedCommand {
        exact: joined(&words),
        family: joined(&family),
    }
}

/// The words quoted and joined by single spaces.
fn joined(words: &[String]) -> String {
    words.iter().map(|word| quote_word(word)).collect::<Vec<_>>().join(" ")
}

/// Rule 1: the file name of a program word without its `.exe`, `.cmd` or `.bat`; a word naming no file is kept.
fn program_name(word: &str) -> String {
    let trimmed = word.trim_end_matches(['/', '\\']);
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    if base.is_empty() {
        return word.to_owned();
    }
    let mut name = base;
    while let Some(stem) = without_program_suffix(name) {
        name = stem;
    }
    name.to_owned()
}

/// `name` without a closing `.exe`, `.cmd` or `.bat` in any case, or `None` when it has none or is nothing more.
fn without_program_suffix(name: &str) -> Option<&str> {
    [".exe", ".cmd", ".bat"].iter().find_map(|suffix| {
        let cut = name.len().checked_sub(suffix.len())?;
        let (stem, tail) = (name.get(..cut)?, name.get(cut..)?);
        (tail.eq_ignore_ascii_case(suffix) && !stem.is_empty()).then_some(stem)
    })
}

/// Rules 2 to 4 on one word.
fn rewrite(word: &str, worktree_root: Option<&str>, temp_root: Option<&str>) -> String {
    let word = relative(word, worktree_root);
    let scratch = word.starts_with(".tmp/") || word.starts_with(r".tmp\");
    if scratch || temp_root.is_some_and(|root| under_root(&word, root).is_some()) {
        return ELIDED.to_owned();
    }
    if is_sha(&word) {
        return SHA.to_owned();
    }
    word
}

/// Rule 2: the word, or the value of a `-flag=value` word, relative to its worktree.
fn relative(word: &str, worktree_root: Option<&str>) -> String {
    if word.starts_with('-')
        && let Some((flag, value)) = word.split_once('=')
        && !value.is_empty()
    {
        return format!("{flag}={}", relative_path(value, worktree_root));
    }
    relative_path(word, worktree_root)
}

/// A path under `worktree_root` without it; else a path through a `.wt` worktrees folder relative to its worktree, as
/// `{repo}:{rest}` unless that worktree is the run's own spelled another way; else the word as it is.
fn relative_path(word: &str, worktree_root: Option<&str>) -> String {
    if let Some(rest) = worktree_root.and_then(|root| under_root(word, root)) {
        return rest;
    }
    let Some(path) = worktree_path(word) else {
        return word.to_owned();
    };
    if worktree_root.is_some_and(|root| is_own_worktree(root, path.repo, path.slug)) {
        path.rest
    } else {
        format!("{}:{}", path.repo, path.rest)
    }
}

/// Whether the worktree root `root` ends in `{repo}.wt/{slug}` (ASCII case ignored), so a path through those folders
/// from another drive or link is in the run's own worktree.
fn is_own_worktree(root: &str, repo: &str, slug: &str) -> bool {
    let root = root.replace('\\', "/");
    let mut components = root.trim_end_matches('/').rsplit('/');
    let (Some(last), Some(folder)) = (components.next(), components.next()) else {
        return false;
    };
    last.eq_ignore_ascii_case(slug) && is_worktrees_folder(folder) && folder[..folder.len() - ".wt".len()].eq_ignore_ascii_case(repo)
}

/// What follows `root` in `word` with `/` separators, `.` when nothing does, or `None` when `word` does not start with
/// `root` at a folder boundary. Case (ASCII) and `/` against `\` are ignored.
pub(crate) fn under_root(word: &str, root: &str) -> Option<String> {
    let root = root.replace('\\', "/");
    let root = root.trim_end_matches('/');
    if root.is_empty() {
        return None;
    }
    let word = word.replace('\\', "/");
    if !word.get(..root.len())?.eq_ignore_ascii_case(root) {
        return None;
    }
    let rest = &word[root.len()..];
    let rest = if rest.is_empty() { rest } else { rest.strip_prefix('/')? };
    Some(if rest.is_empty() { ".".to_owned() } else { rest.to_owned() })
}

/// Whether `word` is 7 to 40 hex digits holding a digit and a letter.
fn is_sha(word: &str) -> bool {
    let bytes = word.as_bytes();
    (7..=40).contains(&bytes.len())
        && bytes.iter().all(u8::is_ascii_hexdigit)
        && bytes.iter().any(u8::is_ascii_digit)
        && bytes.iter().any(u8::is_ascii_alphabetic)
}

/// Rule 5: each run of words after a files flag, up to the next word starting with `-` or the next filter or arguments
/// placeholder, as one `<files>`.
fn collapse_files(words: Vec<String>) -> Vec<String> {
    let mut kept = Vec::with_capacity(words.len());
    let mut in_files = false;
    let mut wrote = false;
    for word in words {
        if in_files && !word.starts_with('-') && word != FILTER && word != ARGS {
            if !wrote {
                kept.push(FILES.to_owned());
                wrote = true;
            }
            continue;
        }
        in_files = FILES_FLAGS.contains(&word.as_str());
        wrote = false;
        kept.push(word);
    }
    kept
}

/// One passing run as the store keeps it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Sample {
    /// When the run was released.
    #[serde(with = "iso_time")]
    pub time: Timestamp,
    /// The command's wall time in seconds.
    pub wall: f64,
    /// The load-adjusted seconds, or `None` when there are none.
    pub adjusted: Option<f64>,
    /// The command's average busy cores, or `None` when no sample measured them.
    pub avg_cores: Option<f64>,
    /// The command's peak busy cores, or `None` when no sample measured them.
    pub peak_cores: Option<f64>,
}

/// What the store keeps of one key.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KeyHistory {
    /// When the key's newest release was, passing or failing; a key with none in 14 days is dropped.
    #[serde(with = "iso_time")]
    pub last: Timestamp,
    /// How many runs of the key failed; they are counted, never timed.
    pub failed: u64,
    /// The newest passing runs, oldest first: at most 30, none more than 14 days older than the newest record.
    pub samples: Vec<Sample>,
    /// The newest passing cold runs, oldest first: at most 10, none more than 14 days older than the newest record.
    /// A cold run is one whose work tree its own preflight laid out; the estimate reads these only for its cold gap.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cold: Vec<Sample>,
}

impl KeyHistory {
    fn new(time: Timestamp) -> Self {
        KeyHistory {
            last: time,
            failed: 0,
            samples: Vec::new(),
            cold: Vec::new(),
        }
    }

    /// Drops the samples more than 14 days before `now`, then all but the newest 30, leaving them oldest first, and the
    /// cold runs the same way, keeping the newest 10.
    fn trim(&mut self, now: Timestamp) {
        let start = window_start(now);
        trim_runs(&mut self.samples, start, WINDOW_RUNS);
        trim_runs(&mut self.cold, start, COLD_RUNS);
    }
}

/// Drops the runs of `runs` older than `start`, then all but the newest `cap`, leaving them oldest first.
fn trim_runs(runs: &mut Vec<Sample>, start: Timestamp, cap: usize) {
    runs.retain(|sample| sample.time >= start);
    runs.sort_by_key(|sample| sample.time);
    let excess = runs.len().saturating_sub(cap);
    runs.drain(..excess);
}

/// How long runs of a key take, from its passing runs in the window.
#[derive(Clone, Debug, PartialEq)]
pub struct Estimate {
    /// The median wall seconds of the newest runs, 5 at most.
    pub p50: f64,
    /// The 90th percentile of the wall seconds by nearest rank, raised to `p50` when below it.
    pub p90: f64,
    /// The 99th percentile of the wall seconds by nearest rank, raised to `p50` when below it.
    pub p99: f64,
    /// The 90th percentile of the adjusted seconds by nearest rank, never raised to the wall `p50`; `None` unless at
    /// least 5 of the window's runs have them.
    pub adjusted_p90: Option<f64>,
    /// The 99th percentile of the adjusted seconds by nearest rank, never raised to the wall `p50`; `None` unless at
    /// least 5 of the window's runs have them.
    pub adjusted_p99: Option<f64>,
    /// The mean wall seconds of the window's runs.
    pub mean: f64,
    /// How many passing runs the window holds.
    pub runs: usize,
    /// The key the figures are of.
    pub key: String,
    /// True when the figures are the family key's, the exact key having too few runs.
    pub family: bool,
    /// The seconds a cold run of the key takes over `mean`: the median wall seconds of its passing cold runs within
    /// the window, less `mean`, never below 0; `None` unless the window holds at least 3 cold runs.
    pub cold_gap: Option<f64>,
}

/// The histories of one shard, by key.
pub(crate) type Histories = BTreeMap<String, KeyHistory>;

/// The durations store, or the shards of it that were read: each key's history.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DurationStore {
    /// The histories of each shard that has any; one without is left out.
    shards: BTreeMap<Shard, Histories>,
}

/// How a run counts.
pub(crate) enum Outcome {
    /// A timed passing run.
    Passed(Sample),
    /// A run that failed, counted.
    Failed,
}

/// What tells how a run is filed beside its outcome.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RunMarks {
    /// Whether its work tree was one its own preflight laid out: a passing run is then filed apart from the samples the
    /// estimate reads.
    pub cold: bool,
    /// Whether it ran on a builder it went to as a trial, one without a learned duration beside one that has it, or stands
    /// for a trial that builder missed ([`missed_trial`]): a failure then makes the keys that are not there, so every trial
    /// counts and those of a command that never passes there end.
    pub trial: bool,
}

impl RunMarks {
    /// The marks of the failure a missed trial counts ([`missed_trial`]).
    pub(crate) const MISSED_TRIAL: RunMarks = RunMarks { cold: false, trial: true };
}

/// Whether a run of `facts` is one the store counts, as a sample or a failure: its verdict is known and no transfer's, and
/// a passing run has a finite wall time.
#[must_use]
pub fn is_counted(facts: &RunFacts) -> bool {
    Outcome::of_run(Timestamp::UNIX_EPOCH, facts).is_some()
}

/// The builder of the trial a run missed: the builder `trial` its decision sent it to as one, unless the run was
/// `counted` ([`is_counted`]) on that very builder, `ran_on` being where it was released, `None` for here. A missed trial
/// counts one failure on its builder ([`record_missed_trial`](crate::record_missed_trial)), so every trial counts once.
#[must_use]
pub fn missed_trial<'a>(trial: Option<&'a str>, ran_on: Option<&str>, counted: bool) -> Option<&'a str> {
    trial.filter(|trial| !(counted && ran_on == Some(*trial)))
}

impl Outcome {
    /// How a run with `verdict` counts: `None` for an unknown verdict, a transfer that timed out or one that failed, or a
    /// passing run with no finite wall time.
    pub(crate) fn new(verdict: Verdict, sample: Option<Sample>) -> Option<Outcome> {
        match verdict {
            Verdict::Unknown | Verdict::TransferTimedOut | Verdict::TransferFailed => None,
            Verdict::Passed => sample.map(Outcome::Passed),
            _ => Some(Outcome::Failed),
        }
    }

    /// How the run of `facts` released at `time` counts, as [`Outcome::new`] says it.
    pub(crate) fn of_run(time: Timestamp, facts: &RunFacts) -> Option<Outcome> {
        let cores = (facts.avg_cores, facts.peak_cores);
        Outcome::new(facts.verdict, sample(time, Some(facts.wall_seconds), facts.adjusted_seconds, cores))
    }
}

/// A sample at `time`, or `None` when `wall` is missing or not finite; a value that is not finite is left out.
pub(crate) fn sample(time: Timestamp, wall: Option<f64>, adjusted: Option<f64>, cores: (Option<f64>, Option<f64>)) -> Option<Sample> {
    let finite = |value: Option<f64>| value.filter(|value| value.is_finite());
    Some(Sample {
        time,
        wall: finite(wall)?,
        adjusted: finite(adjusted),
        avg_cores: finite(cores.0),
        peak_cores: finite(cores.1),
    })
}

/// Files `outcome`, of a run released at `time`, under the key `name` of `histories` as its `marks` say: a passing run as
/// a sample, or as a cold run's when it was cold, the key then trimmed to the window ending at `time`; a failed one as a
/// count on a key that is there, since a key of failures alone would never time anything, or, when it was a trial, missed
/// or not, on one made for it, since the count is what ends the trials. Either way `time` becomes the key's newest release when it is
/// newer. Whether it was filed: false for a failed run, no trial, of a key that is not there.
pub(crate) fn file_under(histories: &mut Histories, name: &str, time: Timestamp, outcome: &Outcome, marks: RunMarks) -> bool {
    let history = match outcome {
        Outcome::Failed => {
            if !marks.trial && !histories.contains_key(name) {
                return false;
            }
            let history = histories.entry(name.to_owned()).or_insert_with(|| KeyHistory::new(time));
            history.failed += 1;
            history
        }
        Outcome::Passed(sample) => {
            let history = histories.entry(name.to_owned()).or_insert_with(|| KeyHistory::new(time));
            let runs = if marks.cold { &mut history.cold } else { &mut history.samples };
            runs.push(sample.clone());
            history.trim(time);
            history
        }
    };
    history.last = history.last.max(time);
    true
}

/// Drops the keys of `histories` whose newest release is more than 14 days before `now`.
pub(crate) fn drop_idle(histories: &mut Histories, now: Timestamp) {
    let start = window_start(now);
    histories.retain(|_, history| history.last >= start);
}

impl DurationStore {
    /// An empty store under this build's key version.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The store of `shards`, an empty one left out.
    pub(crate) fn of(mut shards: BTreeMap<Shard, Histories>) -> Self {
        shards.retain(|_, histories| !histories.is_empty());
        DurationStore { shards }
    }

    /// The histories of each shard the store holds, none of them empty.
    pub(crate) fn shards(&self) -> &BTreeMap<Shard, Histories> {
        &self.shards
    }

    /// Files a run released at `time` under the key's exact and family keys: a passing run as a sample, or as a cold
    /// run's when `cold`, then each key trimmed to the window ending at `time`; any other known verdict as a failure of
    /// each of the two that has a history, the run never being a trial ([`RunMarks::trial`]). Either way `time` becomes the
    /// key's newest release when it is newer. A run with an unknown verdict, or a passing run with no finite wall time, is
    /// not filed.
    pub fn record(&mut self, key: &DurationKey, time: Timestamp, facts: &RunFacts, cold: bool) {
        if let Some(outcome) = Outcome::of_run(time, facts) {
            self.file(key, time, &outcome, RunMarks { cold, trial: false });
        }
    }

    /// Files `outcome` under the key's exact and family keys ([`file_under`]), a key idle past the window at `time`
    /// dropped first, as live filing drops it.
    pub(crate) fn file(&mut self, key: &DurationKey, time: Timestamp, outcome: &Outcome, marks: RunMarks) {
        for (shard, name) in key.names() {
            let mut histories = self.shards.remove(&shard).unwrap_or_default();
            if histories.get(name).is_some_and(|history| history.last < window_start(time)) {
                histories.remove(name);
            }
            file_under(&mut histories, name, time, outcome, marks);
            if !histories.is_empty() {
                self.shards.insert(shard, histories);
            }
        }
    }

    /// Drops the keys whose newest release is more than 14 days before `now`.
    pub(crate) fn prune(&mut self, now: Timestamp) {
        self.shards.retain(|_, histories| {
            drop_idle(histories, now);
            !histories.is_empty()
        });
    }

    /// The history of the key `key`, as the store holds it.
    #[must_use]
    pub fn history(&self, key: &str) -> Option<&KeyHistory> {
        self.shards.values().find_map(|histories| histories.get(key))
    }

    /// The keys the store holds, in order.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        let keys: BTreeSet<&str> = self.shards.values().flat_map(BTreeMap::keys).map(String::as_str).collect();
        keys.into_iter()
    }

    /// How many runs the family key of `key` counts at `now`: the passing and cold runs it keeps and its failures; 0
    /// without a history, or with one whose newest release is more than 14 days before `now`.
    #[must_use]
    pub fn family_runs(&self, key: &DurationKey, now: Timestamp) -> u64 {
        self.history(&key.family)
            .filter(|history| history.last >= window_start(now))
            .map_or(0, |history| (history.samples.len() + history.cold.len()) as u64 + history.failed)
    }

    /// The estimate for `key` at `now`, from the exact key when its window holds 5 passing runs, else from the family
    /// key, else none. The window is the passing runs within 14 days before `now`, the newest 30 at most.
    #[must_use]
    pub fn estimate(&self, key: &DurationKey, now: Timestamp) -> Option<Estimate> {
        self.estimate_from(key, now, MIN_RUNS)
    }

    /// The figures a builder's score for `key` is made from at `now`: as [`DurationStore::estimate`], but from 3 passing
    /// runs of the exact key, else of the family key. The adjusted figures still need 5.
    #[must_use]
    pub fn score_estimate(&self, key: &DurationKey, now: Timestamp) -> Option<Estimate> {
        self.estimate_from(key, now, MIN_SCORE_RUNS)
    }

    /// The estimate from the exact key of `key` when its window holds `min_runs` passing runs, else from the family key.
    fn estimate_from(&self, key: &DurationKey, now: Timestamp, min_runs: usize) -> Option<Estimate> {
        let of = |name: &String, family: bool| {
            self.history(name)
                .and_then(|history| estimate_of(history, now, name, family))
                .filter(|estimate| estimate.runs >= min_runs)
        };
        of(&key.exact, false).or_else(|| if key.family == key.exact { None } else { of(&key.family, true) })
    }

    /// The usual wall seconds of the exact key of `key` at `now`: the median by nearest rank of its last 5 passing runs in
    /// the window [`DurationStore::estimate`] looks at, from one run up. `None` without one, whatever the family key holds.
    #[must_use]
    pub fn usual(&self, key: &DurationKey, now: Timestamp) -> Option<f64> {
        recent_median(&window_of(self.history(&key.exact)?, now))
    }
}

/// The earliest moment the window ending at `now` holds.
pub(crate) fn window_start(now: Timestamp) -> Timestamp {
    now.checked_sub(WINDOW_AGE).unwrap_or(Timestamp::MIN)
}

/// The passing runs of `history` in the window ending at `now`, oldest first: the newest [`WINDOW_RUNS`] at most.
fn window_of(history: &KeyHistory, now: Timestamp) -> Vec<&Sample> {
    let start = window_start(now);
    let mut window: Vec<&Sample> = history.samples.iter().filter(|sample| sample.time >= start).collect();
    window.sort_by_key(|sample| sample.time);
    window.split_off(window.len().saturating_sub(WINDOW_RUNS))
}

/// `values` in rising order.
fn sorted(mut values: Vec<f64>) -> Vec<f64> {
    values.sort_by(f64::total_cmp);
    values
}

/// The median wall seconds, by nearest rank, of the newest [`RECENT_RUNS`] runs of `window`, which is oldest first, or of
/// all of them when it holds fewer; `None` for an empty one.
fn recent_median(window: &[&Sample]) -> Option<f64> {
    let recent = &window[window.len().saturating_sub(RECENT_RUNS)..];
    nearest_rank(&sorted(recent.iter().map(|sample| sample.wall).collect()), 50)
}

/// The figures of the runs `history` has in the window ending at `now`; `None` when it has none.
fn estimate_of(history: &KeyHistory, now: Timestamp, key: &str, family: bool) -> Option<Estimate> {
    let window = window_of(history, now);
    let p50 = recent_median(&window)?;
    let walls = sorted(window.iter().map(|sample| sample.wall).collect());
    let adjusted = sorted(window.iter().filter_map(|sample| sample.adjusted).collect());
    #[expect(clippy::cast_precision_loss, reason = "a window holds at most 30 runs")]
    let mean = walls.iter().sum::<f64>() / walls.len() as f64;
    Some(Estimate {
        p50,
        p90: nearest_rank(&walls, 90)?.max(p50),
        p99: nearest_rank(&walls, 99)?.max(p50),
        adjusted_p90: if adjusted.len() >= MIN_RUNS { nearest_rank(&adjusted, 90) } else { None },
        adjusted_p99: if adjusted.len() >= MIN_RUNS { nearest_rank(&adjusted, 99) } else { None },
        mean,
        runs: window.len(),
        key: key.to_owned(),
        family,
        cold_gap: cold_gap(&history.cold, window_start(now), mean),
    })
}

/// The seconds the cold runs of `cold` from `start` on take over `warm_mean`: their median wall seconds (for an even
/// count the mean of the two middle ones) less `warm_mean`, never below 0; `None` with fewer than 3 such runs.
fn cold_gap(cold: &[Sample], start: Timestamp, warm_mean: f64) -> Option<f64> {
    let walls: Vec<f64> = cold.iter().filter(|sample| sample.time >= start).map(|sample| sample.wall).collect();
    if walls.len() < MIN_COLD_RUNS {
        return None;
    }
    let median = gate_router::balance::median(walls)?;
    Some((median - warm_mean).max(0.0))
}

/// A timestamp as the journal writes it, `2026-10-03T12:00:00.0000000Z`.
pub(crate) mod iso_time {
    use jiff::Timestamp;
    use serde::{Deserialize, Deserializer, Serializer, de};

    use crate::state::iso_utc;

    pub(crate) fn serialize<S: Serializer>(time: &Timestamp, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&iso_utc(*time))
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Timestamp, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(de::Error::custom)
    }
}
