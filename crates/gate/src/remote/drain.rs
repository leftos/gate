//! The builder drain as the PC reads it: the two lines a box says after its `drain` refusal tag, `gate: drain place
//! {n|none}` and `gate: drain barrier {raised} {lapses}` (or `gate: drain barrier none`); and the drain markers a run
//! waiting behind a builder's drain holds, which keep the remote-slot and key waits of other runs from their limits; and
//! the measuring markers a critical run holds for its builder, which keep this PC's other runs off it; and the hold-wait
//! markers of the runs that wait for such a run to end. A hold stands for a builder while either of the last two does.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use gate_state::v1;
use serde_json::{Value, json};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE};

use crate::console::Console;

/// `ERROR_SHARING_VIOLATION`: another handle holds the file without sharing it.
const SHARING_VIOLATION: i32 = 32;
/// `ERROR_LOCK_VIOLATION`: another handle has a region of the file locked.
const LOCK_VIOLATION: i32 = 33;

/// What a `drain` refusal said: the call's place in line, `None` for a call that cannot queue, and the standing
/// barrier's raise and lapse times in Unix seconds, both 0 when the box said no barrier stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Drain {
    pub place: Option<u32>,
    pub raised: i64,
    pub lapses: i64,
}

/// What one of the box's drain lines says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DrainLine {
    /// `gate: drain place {n}`, or `none`.
    Place(Option<u32>),
    /// `gate: drain barrier {raised} {lapses}`, or `None` for `gate: drain barrier none`.
    Barrier(Option<(i64, i64)>),
}

const PLACE: &str = "gate: drain place ";
const BARRIER: &str = "gate: drain barrier ";

impl Drain {
    /// This drain with what `line` says taken in.
    pub(crate) fn with(self, line: DrainLine) -> Drain {
        match line {
            DrainLine::Place(place) => Drain { place, ..self },
            DrainLine::Barrier(barrier) => {
                let (raised, lapses) = barrier.unwrap_or_default();
                Drain { raised, lapses, ..self }
            }
        }
    }

    /// The barrier's times as the drain's lines say them, `raised {hh:mm} UTC, lapses {hh:mm} UTC`; `None` when the box
    /// said no barrier stands.
    pub(crate) fn times(self) -> Option<String> {
        (self.raised != 0 || self.lapses != 0).then(|| format!("raised {} UTC, lapses {} UTC", utc_clock(self.raised), utc_clock(self.lapses)))
    }
}

/// The drain `lines` say, read in order ([`line_of`]); `None` when none of them is a drain line.
pub(crate) fn said_in<'l>(lines: impl IntoIterator<Item = &'l str>) -> Option<Drain> {
    lines
        .into_iter()
        .filter_map(line_of)
        .fold(None, |drain: Option<Drain>, line| Some(drain.unwrap_or_default().with(line)))
}

/// The Unix second `seconds` as the drain's lines say a time: `hh:mm`, in UTC.
pub(crate) fn utc_clock(seconds: i64) -> String {
    let day = seconds.rem_euclid(86_400);
    format!("{:02}:{:02}", day / 3_600, day % 3_600 / 60)
}

/// What a marker says of the run that holds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MarkerKind {
    /// It waits behind the builder's drain, or for a pending gate push to reach the builder.
    Drain,
    /// It is a critical run that holds the builder.
    Measuring,
    /// It waits for a critical run that holds the builder to end.
    HoldWait,
}

impl MarkerKind {
    /// What a line calls a marker of the kind.
    pub(crate) fn name(self) -> &'static str {
        match self {
            MarkerKind::Drain => "drain marker",
            MarkerKind::Measuring => "measuring marker",
            MarkerKind::HoldWait => "hold-wait marker",
        }
    }

    /// The folder of every builder's markers of the kind under the state root `state`.
    fn all(self, state: &Path) -> PathBuf {
        match self {
            MarkerKind::Drain => v1::drain_dir(state),
            MarkerKind::Measuring => v1::measuring_dir(state),
            MarkerKind::HoldWait => v1::hold_wait_dir(state),
        }
    }

    /// The folder of the markers of the kind of the builder whose id is `id` (`None` for `host`) under `state`.
    pub(crate) fn folder(self, state: &Path, id: Option<&str>) -> PathBuf {
        match self {
            MarkerKind::Drain => v1::drain_marker_dir(state, id),
            MarkerKind::Measuring => v1::measuring_marker_dir(state, id),
            MarkerKind::HoldWait => v1::hold_wait_marker_dir(state, id),
        }
    }
}

/// The kinds of marker that say a critical run holds a builder: its own, and that of each run that waits for it.
const HOLDS: [MarkerKind; 2] = [MarkerKind::Measuring, MarkerKind::HoldWait];

/// The marker a routed run holds while it waits for a builder ([`Marker::hold`]), its file in the
/// builder's marker folder ([`MarkerKind::folder`]), open sharing nothing until [`Marker::end`]. Or the measuring marker
/// of a critical run ([`Marker::measuring`]).
pub(crate) struct Marker {
    path: PathBuf,
    file: File,
}

impl Marker {
    /// Makes and holds the marker of `kind`, a drain or a hold-wait one, of this process's wait of `session` for the builder
    /// whose id is `id` (`None` for `host`) under the state root `state`, its folders made when missing.
    ///
    /// # Errors
    ///
    /// Why the folder cannot be made, or the file cannot be made and held as a plain file.
    pub(crate) fn hold(state: &Path, (kind, id): (MarkerKind, Option<&str>), session: &str) -> io::Result<Marker> {
        Marker::made(&kind.folder(state, id), session, 0)
    }

    /// Makes and holds the measuring marker of this process's critical run of `session`, the `command` of `repo`, on the
    /// builder whose id is `id` (`None` for `host`) under the state root `state`: open sharing reading alone, so another
    /// run can read whose it is ([`v1::measuring_marker_dir`]).
    ///
    /// # Errors
    ///
    /// Why the marker cannot be made and held as a plain file, or what it says cannot be written.
    pub(crate) fn measuring(state: &Path, id: Option<&str>, session: &str, (repo, command): (&str, &str)) -> io::Result<Marker> {
        let mut marker = Marker::made(&v1::measuring_marker_dir(state, id), session, FILE_SHARE_READ)?;
        marker
            .file
            .write_all(json!({ "repo": repo, "command": command }).to_string().as_bytes())?;
        Ok(marker)
    }

    /// Makes and holds this process's marker file of `session` in `folder`, made when missing, sharing `share`.
    fn made(folder: &Path, session: &str, share: u32) -> io::Result<Marker> {
        fs::create_dir_all(folder)?;
        let path = folder.join(format!("{}-{session}", std::process::id()));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(share)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)?;
        gate_win32::check_plain_file(&file)?;
        Ok(Marker { path, file })
    }

    /// The marker's file.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Lets the marker go and removes its file; one a probe removed first is removed.
    ///
    /// # Errors
    ///
    /// Why the file cannot be removed.
    pub(crate) fn end(self) -> io::Result<()> {
        let Marker { path, file } = self;
        drop(file);
        match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

/// Whether a live drain marker stands for the builder whose id is `id` (`None` for `host`) under the state root
/// `state`: a file of its marker folder another handle holds. Each file found that opens is dead and is removed; a
/// missing folder holds no marker. An entry that cannot be probed or removed, a folder among them, is passed to
/// `skipped` with why, and the probe goes on.
///
/// # Errors
///
/// Why the folder cannot be listed.
pub(crate) fn marker_stands(state: &Path, id: Option<&str>, skipped: &mut dyn FnMut(&Path, &io::Error)) -> io::Result<bool> {
    Ok(standing_in(&v1::drain_marker_dir(state, id), skipped)?.is_some())
}

/// Whether a live drain marker stands for any builder under the state root `state` ([`marker_stands`]); a marker
/// folder that cannot be listed is passed to `skipped` as an entry is.
///
/// # Errors
///
/// Why the drain folder cannot be listed.
pub(crate) fn any_marker_stands(state: &Path, skipped: &mut dyn FnMut(&Path, &io::Error)) -> io::Result<bool> {
    any_stands_in(&v1::drain_dir(state), skipped)
}

/// Whether a live marker stands in any builder's folder of `all`, as [`any_marker_stands`] says.
fn any_stands_in(all: &Path, skipped: &mut dyn FnMut(&Path, &io::Error)) -> io::Result<bool> {
    let folders = match fs::read_dir(all) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        listed => listed?,
    };
    for folder in folders {
        let path = folder?.path();
        match standing_in(&path, skipped) {
            Ok(Some(_)) => return Ok(true),
            Ok(None) => {}
            Err(error) => skipped(&path, &error),
        }
    }
    Ok(false)
}

/// The critical run whose live measuring marker keeps other runs off a builder: its repo, `None` when the marker does not
/// say it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Measuring {
    pub repo: Option<String>,
}

/// What a line about a builder a critical run holds says of it.
pub(crate) const HELD_FOR: &str = "held for a measuring run";

impl Measuring {
    /// [`HELD_FOR`] with the run's repo, when it is known.
    pub(crate) fn held_for(&self) -> String {
        match &self.repo {
            Some(repo) => format!("{HELD_FOR} of {repo}"),
            None => HELD_FOR.to_owned(),
        }
    }
}

/// The critical run of this PC that holds the builder whose id is `id` (`None` for `host`) by a live measuring marker under
/// the state root `state`, probed as [`marker_stands`] probes; `None` when none does.
///
/// # Errors
///
/// Why the folder cannot be listed.
pub(crate) fn measuring(state: &Path, id: Option<&str>, skipped: &mut dyn FnMut(&Path, &io::Error)) -> io::Result<Option<Measuring>> {
    let standing = standing_in(&v1::measuring_marker_dir(state, id), skipped)?;
    Ok(standing.map(|path| Measuring { repo: repo_of(&path) }))
}

/// The repo the measuring marker at `path` names, escaped for a line; `None` for one that cannot be read or does not say
/// it, such as one its run has made but not written yet.
fn repo_of(path: &Path) -> Option<String> {
    let mut text = String::new();
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    io::Read::read_to_string(&mut file, &mut text).ok()?;
    let said: Value = serde_json::from_str(&text).ok()?;
    said.get("repo").and_then(Value::as_str).map(gate_router::escaped)
}

/// What a run's marker probes have said, each once a kind of marker: a probe that failed, and an entry one skipped.
#[derive(Default)]
pub(crate) struct ProbeSaid {
    failed: Vec<MarkerKind>,
    skipped: Vec<MarkerKind>,
}

/// Whether `said` lacks `kind`, which it then has.
fn first_of(said: &mut Vec<MarkerKind>, kind: MarkerKind) -> bool {
    let first = !said.contains(&kind);
    if first {
        said.push(kind);
    }
    first
}

impl ProbeSaid {
    /// Notes in the log, the first time alone for its `kind`, that a probe skipped the marker at `path` it cannot read for
    /// `error`.
    fn skipped(&mut self, console: &mut Console, (kind, path): (MarkerKind, &Path), error: &io::Error) {
        if first_of(&mut self.skipped, kind) {
            console.note(&format!(
                "gate: cannot read the {} {}: {}; skipped",
                kind.name(),
                gate_router::escaped(&path.to_string_lossy()),
                gate_router::escaped(&error.to_string())
            ));
        }
    }

    /// Says, the first time alone for their `kind`, that the probe of the markers in `folder` failed for `error`.
    fn failed(&mut self, console: &mut Console, (kind, folder): (MarkerKind, &Path), error: &io::Error) {
        if first_of(&mut self.failed, kind) {
            console.err(&format!(
                "gate: cannot probe the {}s {}: {}",
                kind.name(),
                gate_router::escaped(&folder.to_string_lossy()),
                gate_router::escaped(&error.to_string())
            ));
        }
    }
}

/// [`marker_stands`] for a run of the state root `state`, a probe that fails read as no marker, so the limit it would
/// suspend still holds; what it says goes through `said`.
pub(crate) fn marker_stood(state: &Path, id: Option<&str>, console: &mut Console, said: &mut ProbeSaid) -> bool {
    let kind = MarkerKind::Drain;
    let probed = marker_stands(state, id, &mut |path, error| said.skipped(console, (kind, path), error));
    probed.unwrap_or_else(|error| {
        said.failed(console, (kind, &kind.folder(state, id)), &error);
        false
    })
}

/// [`any_marker_stands`] for a run of the state root `state`, read as [`marker_stood`] reads its probe.
pub(crate) fn any_marker_stood(state: &Path, console: &mut Console, said: &mut ProbeSaid) -> bool {
    let kind = MarkerKind::Drain;
    let probed = any_marker_stands(state, &mut |path, error| said.skipped(console, (kind, path), error));
    probed.unwrap_or_else(|error| {
        said.failed(console, (kind, &kind.all(state)), &error);
        false
    })
}

/// [`measuring`] for a run of the state root `state`, a probe that fails read as no marker; what it says goes through
/// `said`.
pub(crate) fn measuring_now(state: &Path, id: Option<&str>, console: &mut Console, said: &mut ProbeSaid) -> Option<Measuring> {
    let kind = MarkerKind::Measuring;
    let probed = measuring(state, id, &mut |path, error| said.skipped(console, (kind, path), error));
    probed.unwrap_or_else(|error| {
        said.failed(console, (kind, &kind.folder(state, id)), &error);
        None
    })
}

/// Whether a hold stands for the builder whose id is `id` (`None` for `host`) under the state root `state`: a live
/// measuring or hold-wait marker, read as [`measuring_now`] reads one. It stands a moment longer than the critical run, as
/// each waiter lets its marker go only once it saw that run end.
pub(crate) fn hold_stood(state: &Path, id: Option<&str>, console: &mut Console, said: &mut ProbeSaid) -> bool {
    HOLDS.into_iter().any(|kind| {
        let folder = kind.folder(state, id);
        let probed = standing_in(&folder, &mut |path, error| said.skipped(console, (kind, path), error));
        let standing = probed.unwrap_or_else(|error| {
            said.failed(console, (kind, &folder), &error);
            None
        });
        standing.is_some()
    })
}

/// Whether a hold stands for any builder under the state root `state`, as [`hold_stood`] says of one.
pub(crate) fn any_hold_stood(state: &Path, console: &mut Console, said: &mut ProbeSaid) -> bool {
    HOLDS.into_iter().any(|kind| {
        let all = kind.all(state);
        let probed = any_stands_in(&all, &mut |path, error| said.skipped(console, (kind, path), error));
        probed.unwrap_or_else(|error| {
            said.failed(console, (kind, &all), &error);
            false
        })
    })
}

/// The first held file of the marker folder `folder`, each one that opens on the way removed; `None` when none is held or
/// the folder is missing. An entry that cannot be probed or removed is passed to `skipped` with why.
fn standing_in(folder: &Path, skipped: &mut dyn FnMut(&Path, &io::Error)) -> io::Result<Option<PathBuf>> {
    let entries = match fs::read_dir(folder) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        listed => listed?,
    };
    for entry in entries {
        let path = entry?.path();
        match held(&path) {
            Ok(true) => return Ok(Some(path)),
            Ok(false) => {}
            Err(error) => skipped(&path, &error),
        }
    }
    Ok(None)
}

/// Whether the marker file at `path` is held, from one open for reading and writing, which no holder shares, that shares
/// everything and does not follow a link: a sharing or lock violation is held; a file that opens is dead, and is
/// removed; one already gone is not held.
fn held(path: &Path) -> io::Result<bool> {
    let opened = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path);
    match opened {
        Ok(file) => {
            drop(file);
            match fs::remove_file(path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                _ => Ok(false),
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) if matches!(error.raw_os_error(), Some(SHARING_VIOLATION | LOCK_VIOLATION)) => Ok(true),
        Err(error) => Err(error),
    }
}

/// What `line`, compared as a whole line, says of the drain; `None` for any other line, a malformed one included.
pub(crate) fn line_of(line: &str) -> Option<DrainLine> {
    if let Some(place) = line.strip_prefix(PLACE) {
        return match place {
            "none" => Some(DrainLine::Place(None)),
            digits => whole(digits).map(|place| DrainLine::Place(Some(place))),
        };
    }
    let barrier = line.strip_prefix(BARRIER)?;
    if barrier == "none" {
        return Some(DrainLine::Barrier(None));
    }
    let (raised, lapses) = barrier.split_once(' ')?;
    Some(DrainLine::Barrier(Some((whole(raised)?, whole(lapses)?))))
}

/// `digits` as a whole number, when they are one or more ASCII digits and nothing else.
fn whole<T: std::str::FromStr>(digits: &str) -> Option<T> {
    (!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| digits.parse().ok())
        .flatten()
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot make, hold or remove its marker files must fail loudly")]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use gate_state::v1;

    use super::{
        Drain, DrainLine, Marker, MarkerKind, Measuring, ProbeSaid, any_hold_stood, any_marker_stands, hold_stood, line_of, marker_stands,
        marker_stood, measuring, said_in,
    };
    use crate::console::Console;

    /// [`marker_stands`] of a marker folder whose entries are all plain files, which the probe skips none of.
    fn stands(root: &Path, id: Option<&str>) -> bool {
        let mut skipped: Vec<PathBuf> = Vec::new();
        let stood = marker_stands(root, id, &mut |path, _| skipped.push(path.to_owned())).expect("the folder is probed");
        assert_eq!(skipped, Vec::<PathBuf>::new(), "a probe of plain marker files skips none");
        stood
    }

    /// [`any_marker_stands`] of marker folders whose entries are all plain files, which the probe skips none of.
    fn any_stands(root: &Path) -> bool {
        let mut skipped: Vec<PathBuf> = Vec::new();
        let stood = any_marker_stands(root, &mut |path, _| skipped.push(path.to_owned())).expect("the folders are probed");
        assert_eq!(skipped, Vec::<PathBuf>::new(), "a probe of plain marker files skips none");
        stood
    }

    /// A fresh state root of the test `name`.
    fn state(name: &str) -> PathBuf {
        let root = crate::test_support::temp_dir().join(format!("gate-drain-{name}-{}", std::process::id()));
        if root.exists() {
            fs::remove_dir_all(&root).expect("an earlier root can be removed");
        }
        root
    }

    /// [`measuring`] of a marker folder whose entries are all plain files, which the probe skips none of.
    fn measured(root: &Path, id: Option<&str>) -> Option<Measuring> {
        measuring(root, id, &mut |path, error| unreachable!("{}: {error}", path.display())).expect("the folder is probed")
    }

    #[test]
    fn a_measuring_marker_names_its_repo_to_others_and_a_dead_one_is_removed() {
        let root = state("measuring");
        assert_eq!(measured(&root, None), None, "no folder, no marker");
        let folder = v1::measuring_marker_dir(&root, None);
        fs::create_dir_all(&folder).expect("the marker folder can be made");
        let dead = folder.join("4-0123456789abcdef0123456789abcdef");
        fs::write(&dead, r#"{"repo":"app","command":"bench"}"#).expect("a dead marker can be left");
        assert_eq!(measured(&root, None), None, "a file nobody holds is no marker");
        assert!(!dead.exists(), "the probe removed the dead marker");

        let held = Marker::measuring(&root, None, "0123456789abcdef0123456789abcdef", ("app", "bench \"a b\"")).expect("a marker can be held");
        let standing = measured(&root, None).expect("a held marker stands");
        assert_eq!(standing.held_for(), "held for a measuring run of app");
        let text = fs::read_to_string(held.path()).expect("others may read it");
        assert_eq!(text, r#"{"repo":"app","command":"bench \"a b\""}"#);
        assert_eq!(measured(&root, Some("1f0efc62")), None, "for its own builder alone");
        assert!(!any_stands(&root), "it is no drain marker");
        held.end().expect("the marker is let go");
        assert_eq!(measured(&root, None), None);
        assert_eq!(Measuring { repo: None }.held_for(), "held for a measuring run");
        fs::remove_dir_all(&root).expect("the root can be removed");
    }

    #[test]
    fn a_hold_stands_while_a_run_measures_or_waits_for_one_that_did() {
        let root = state("hold");
        let (mut console, mut said) = (Console::new(), ProbeSaid::default());
        let mut stands = |id| {
            let one = hold_stood(&root, id, &mut console, &mut said);
            (one, any_hold_stood(&root, &mut console, &mut said))
        };
        assert_eq!(stands(None), (false, false));
        let drain = Marker::hold(&root, (MarkerKind::Drain, None), "a").expect("a marker can be held");
        assert_eq!(stands(None), (false, false), "a drain is no hold");
        drain.end().expect("the marker is let go");
        let measures = Marker::measuring(&root, None, "a", ("app", "bench")).expect("a marker can be held");
        assert_eq!((stands(None), stands(Some("1f0efc62"))), ((true, true), (false, true)));
        let waits = Marker::hold(&root, (MarkerKind::HoldWait, None), "b").expect("a marker can be held");
        measures.end().expect("the marker is let go");
        assert_eq!(stands(None), (true, true), "its waiter's marker alone");
        assert!(!any_stands(&root), "which is no drain marker");
        assert_eq!(measured(&root, None), None, "nor a measuring one");
        waits.end().expect("the marker is let go");
        assert_eq!(stands(None), (false, false));
        fs::remove_dir_all(&root).expect("the root can be removed");
    }

    #[test]
    fn a_marker_that_cannot_be_read_is_named_by_its_kind_once() {
        let root = state("kinds");
        let (mut console, mut said) = (Console::new(), ProbeSaid::default());
        for kind in [MarkerKind::Drain, MarkerKind::Measuring, MarkerKind::HoldWait] {
            fs::create_dir_all(kind.folder(&root, None).join("0")).expect("a folder among the markers can be made");
        }
        for _ in 0..2 {
            assert!(!marker_stood(&root, None, &mut console, &mut said));
            assert!(!hold_stood(&root, None, &mut console, &mut said));
        }
        let notes = console.take_notes();
        let named = |kind: MarkerKind| {
            let head = format!("gate: cannot read the {} ", kind.name());
            notes.iter().filter(|note| note.starts_with(&head)).count()
        };
        assert_eq!(notes.len(), 3, "{notes:?}");
        assert_eq!(
            [MarkerKind::Drain, MarkerKind::Measuring, MarkerKind::HoldWait].map(named),
            [1; 3],
            "{notes:?}"
        );
        fs::remove_dir_all(&root).expect("the root can be removed");
    }

    #[test]
    fn a_dead_marker_file_is_removed_by_the_probe() {
        let root = state("dead");
        assert!(!stands(&root, None), "no folder, no marker");
        let folder = v1::drain_marker_dir(&root, None);
        fs::create_dir_all(&folder).expect("the marker folder can be made");
        let dead = folder.join("4-0123456789abcdef0123456789abcdef");
        fs::write(&dead, "").expect("a dead marker can be left");

        assert!(!stands(&root, None), "a file that opens is no marker");
        assert!(!dead.exists(), "the probe removed the dead marker");

        let held = Marker::hold(&root, (MarkerKind::Drain, None), "0123456789abcdef0123456789abcdef").expect("a marker can be held");
        assert!(stands(&root, None), "a held marker stands");
        assert!(any_stands(&root));
        assert!(!stands(&root, Some("1f0efc62")), "for its own builder alone");
        let path = held.path().to_owned();
        held.end().expect("the marker is let go");
        assert!(!path.exists(), "an ended marker leaves no file");
        assert!(!any_stands(&root));
        fs::remove_dir_all(&root).expect("the root can be removed");
    }

    #[test]
    fn a_folder_among_the_markers_is_skipped_and_a_live_marker_beside_it_still_stands() {
        let root = state("skipped");
        let folder = v1::drain_marker_dir(&root, None);
        // Named to be listed before the marker, whose name starts with the pid.
        fs::create_dir_all(folder.join("0")).expect("a folder among the markers can be made");
        let held = Marker::hold(&root, (MarkerKind::Drain, None), "0123456789abcdef0123456789abcdef").expect("a marker can be held");

        let mut skipped = Vec::new();
        let stood = marker_stands(&root, None, &mut |path, _| skipped.push(path.to_owned())).expect("the folder is probed");
        assert!(stood, "the live marker beside the folder stands");
        assert_eq!(skipped, [folder.join("0")], "the folder is skipped");
        let mut any_skipped = Vec::new();
        let any = any_marker_stands(&root, &mut |path, _| any_skipped.push(path.to_owned())).expect("the folders are probed");
        assert!(any, "for any builder too");
        assert_eq!(any_skipped, [folder.join("0")]);
        held.end().expect("the marker is let go");
        fs::remove_dir_all(&root).expect("the root can be removed");
    }

    #[test]
    fn the_drain_lines_are_read_from_among_others() {
        assert_eq!(said_in(["gate: remote version 1", "other"]), None);
        let drain = said_in(["gate-remote-refused: n drain", "gate: drain place none", "gate: drain barrier 100 1900"]);
        assert_eq!(
            drain,
            Some(Drain {
                place: None,
                raised: 100,
                lapses: 1900
            })
        );
        assert_eq!(drain.and_then(Drain::times).as_deref(), Some("raised 00:01 UTC, lapses 00:31 UTC"));
        assert_eq!(Drain::default().times(), None, "no barrier, no times");
    }

    // The lines below are the box's own, as `boxside::drain::refused_lines` says them.

    #[test]
    fn a_place_line_names_the_place_in_line() {
        assert_eq!(line_of("gate: drain place 2"), Some(DrainLine::Place(Some(2))));
        assert_eq!(line_of("gate: drain place 2 "), None, "a padded line is no drain line");
        assert_eq!(line_of("gate: drain place -2"), None);
    }

    #[test]
    fn a_place_line_of_none_names_no_place() {
        assert_eq!(line_of("gate: drain place none"), Some(DrainLine::Place(None)));
        assert_eq!(line_of("gate: drain place "), None);
    }

    #[test]
    fn a_barrier_line_names_its_raise_and_lapse_times() {
        assert_eq!(line_of("gate: drain barrier 100 1900"), Some(DrainLine::Barrier(Some((100, 1900)))));
        assert_eq!(line_of("gate: drain barrier 100"), None);
        assert_eq!(line_of("gate: drain barrier lapsed 1900"), None, "a status line, which no refusal says");
    }

    #[test]
    fn a_barrier_line_of_none_names_no_barrier() {
        assert_eq!(line_of("gate: drain barrier none"), Some(DrainLine::Barrier(None)));
        let drain = Drain::default().with(DrainLine::Place(Some(1))).with(DrainLine::Barrier(None));
        assert_eq!(
            drain,
            Drain {
                place: Some(1),
                raised: 0,
                lapses: 0
            }
        );
        let standing = drain.with(DrainLine::Barrier(Some((100, 1900))));
        assert_eq!((standing.place, standing.raised, standing.lapses), (Some(1), 100, 1900));
    }
}
