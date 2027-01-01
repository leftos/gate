//! The sync-back's unit tests, by subject, and the fixtures they share.

use std::cell::Cell;
use std::ffi::OsStr;
use std::fs::{File, FileTimes, OpenOptions};
use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use gate_inputs::lfs::ATTRIBUTE_ROOM;
use gate_state::StateRoot;
use gate_win32::Interrupt;
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_WRITE_ATTRIBUTES};

use super::compare::{Overlap, in_the_way_line, not_applied_line, overlap};
use super::conversions::{
    Attributes, AutoCrlf, LineEnds, attribute_slices, auto_crlf, converts_to_crlf, filtered, names_odd_driver, read_attributes, total, weight,
    written_blobs, written_line,
};
use super::fetched::{
    BEFORE_FETCH, Back, FETCH_WORDS, Quarantine, Remote, alternates, fetch, has_back, incoming_name, incoming_owner, move_plan, swept, tree_removed,
};
use super::pair::pair_unchanged_line;
use super::stage::{AFTER_STAGE_WRITE, BEFORE_CHECKED_TREE, Fixes, Staged};
use super::{
    BackCommit, PAIR_NOT_APPLIED, Synced, Target, Worktree, advertised, after_keep, back_commits, entries, forbidden, from_snapshot, ignored_line,
    keep_back_commits_line, listed_paths, receive, refused_end, removed_or_said, see_diff, sync_back, sync_back_ended_line, synced_line,
    syncing_line, targets, touched_line, unchanged_line, unmatched, unmoved_line,
};
use crate::commit::forward::Checked;
use crate::remote::RemoteCall;
use crate::remote::client::{Attempt, End};
use crate::remote::git::{self, Git};
use crate::remote::snapshot::{Snapshot, repository};
use crate::remote::transport::{Local, Profile, Program, PushTarget, Transport, Wire};
use crate::remote::worktree_lock::tests::{held_elsewhere, lock_name, routed};
use crate::slots;
use gate_inputs::lfs::ATTRIBUTES;
use gate_router::escaped;
use gate_router::{CarriedSibling, FolderId, RemoteRun, sibling_root};

mod advertised;
mod lines;
mod listing;
mod locks;
mod pair;
mod pair_refusals;
mod quarantine;
mod stage;
mod transfer;
mod ways;

const BACK: &str = "8e8777a0e71c530018dc15bdebd7288f4f432aa4";
const SNAPSHOT: &str = "b8a4812193314ab4b2404479b93f2338078c69eb";

/// The longest a move or removal test lets a held file be waited for: a guard against a hang, never a timing bound.
const HANG_GUARD: Duration = Duration::from_secs(600);
/// The nonce of every test's quarantine.
const NONCE: &str = "0123456789ab";

/// Writes `text` to the file `path`, making its folder.
fn put(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("a file has a folder")).expect("the file's folder can be made");
    std::fs::write(path, text).expect("the file can be written");
}

/// The file `path` opened without delete sharing, as a scanner or a live git holds it, which refuses its move.
fn held_open(path: &Path) -> File {
    OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .expect("the file can be held open")
}

/// One entry of `diff-tree -r -z --raw`: its modes, its change and its paths, each field ended by NUL.
fn entry(old: &str, new: &str, change: &str, paths: &[&str]) -> String {
    let mut text = format!(":{old} {new} {SNAPSHOT} {BACK} {change}\0");
    for path in paths {
        text.push_str(path);
        text.push('\0');
    }
    text
}

/// The paths `names` as the lists [`overlap`] compares.
fn paths(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// The [`Overlap`] naming `first` with `more` beside it.
fn named(first: &str, more: usize) -> Overlap {
    Overlap {
        first: first.to_owned(),
        more,
    }
}

/// The `-c` words that let a test's repository commit whatever the user's own configuration says.
const COMMITTER: [&str; 6] = [
    "-c",
    "user.name=gate",
    "-c",
    "user.email=gate@example.invalid",
    "-c",
    "commit.gpgsign=false",
];

/// git with `args` in `root`, given the variables `set`: what it printed, or why it failed.
fn asked(root: &Path, set: &[(&str, &OsStr)], args: &[&str]) -> Result<String, git::GitError> {
    let git = Git::find(root).expect("git is found");
    git.output(&git::Call {
        set,
        ..git::Call::bounded(root, args, git::GIT_BOUNDS)
    })
}

/// The work-folder key of every wiring test's call.
const KEY: &str = "app-1a2b3c4d";

/// The call of a wiring test in the repository `root`, its lines written to `log`.
fn call_in<'a>(root: &'a str, log: &'a Path, state: &'a StateRoot) -> RemoteCall<'a> {
    RemoteCall {
        commit_stage: false,
        critical: false,
        cross_build: None,
        builder: &crate::test_support::HOST,
        key: KEY,
        lane: None,
        session: "0123456789abcdef0123456789abcdef",
        root,
        root_id: crate::route::root_id(root).expect("the wiring test's repository's id is read"),
        leaf: "app",
        siblings: Vec::new(),
        repo: "app",
        subfolder: "",
        words: &[],
        outputs: &[],
        outputs_list: None,
        outputs_withheld: false,
        bins_withheld: false,
        given: &[],
        declared_no_outputs: false,
        pre_restore: None,
        failure_outputs: &[],
        dropped_no_build: false,
        send: None,
        desktop: None,
        inputs: &[],
        user_tools: &[],
        log,
        timeout: 60,
        usual: None,
        stall: 60,
        tail: 0,
        no_markers: false,
        bring_tracked: &[],
        lock: None,
        godot: None,
        env: &[],
        interrupt: None,
        state,
        state_dir: Path::new(r"C:\gate-sync-back-tests"),
        spare_folders: &[],
        warmth: crate::remote::Warmth::Unasked,
    }
}

/// The log of the wiring test `name`, outside its repository, and none there yet.
fn test_log(name: &str) -> PathBuf {
    let log = crate::test_support::temp_dir().join(format!("gate-sync-back-{name}-{}.log", std::process::id()));
    if log.exists() {
        std::fs::remove_file(&log).expect("an earlier run's log is removed");
    }
    log
}

/// The repositories of every pair test, the main one first.
const PAIR: [&str; 2] = ["app", "lib"];
/// The ref every pair test's kept back commits live at.
const KEPT: &str = "refs/gate-remote/app-1a2b3c4d-back";
/// How long a pair test's cleanup waits for the processes it started to let go of the pair's files: a hang guard a
/// passing run never reaches.
const PAIR_REMOVAL_GUARD: Duration = Duration::from_secs(300);
/// How a pair test's back commits are said to be kept.
const KEPT_PAIR: &str = "; the changes are kept: see git diff in each repo at refs/gate-remote/app-1a2b3c4d-back";

/// A pair of the test's own: a folder holding the worktrees `app` and `lib`, each with one commit, its snapshot,
/// that holds `a.txt` and a `.gitignore` naming `d.txt`, and the folder `builder` holding a bare repository of each,
/// which the local transport's push targets name; and the test's log.
struct PairCase {
    folder: PathBuf,
    roots: [String; 2],
    snapshots: [Snapshot; 2],
    log: PathBuf,
}

impl PairCase {
    fn new(name: &str) -> PairCase {
        PairCase::new_with(name, &[])
    }

    /// [`PairCase::new`] with `extra` files also written into both worktrees before their snapshot commits.
    fn new_with(name: &str, extra: &[(&str, &str)]) -> PairCase {
        let folder = crate::test_support::temp_dir().join(format!("gate-pair-{name}-{}", std::process::id()));
        if folder.exists() {
            std::fs::remove_dir_all(&folder).expect("an earlier run's pair is removed");
        }
        std::fs::create_dir_all(folder.join("builder")).expect("the builder folder can be made");
        let made = PAIR.map(|repo| {
            let root = folder.join(repo);
            std::fs::create_dir_all(&root).expect("the worktree can be made");
            asked(&root, &[], &["init", "--quiet"]).expect("the worktree is made a repository");
            put(&root.join("a.txt"), "a\n");
            put(&root.join(".gitignore"), "d.txt\n");
            for (path, text) in extra {
                put(&root.join(path), text);
            }
            asked(&root, &[], &["add", "-A"]).expect("the files are added");
            asked(&root, &[], &[&COMMITTER[..], &["commit", "--quiet", "-m", "snapshot"]].concat()).expect("the snapshot is committed");
            let commit = asked(&root, &[], &["rev-parse", "HEAD"]).expect("HEAD is read").trim_end().to_owned();
            let bare = folder.join("builder").join(format!("{repo}.git"));
            asked(&folder, &[], &["init", "--bare", "--quiet", &bare.to_string_lossy()]).expect("the bare repository is made");
            (
                root.to_string_lossy().into_owned(),
                Snapshot {
                    commit,
                    bridge: None,
                    objects: root.join(".git/objects"),
                    head: None,
                    base: None,
                },
            )
        });
        let [(app, app_snapshot), (lib, lib_snapshot)] = made;
        PairCase {
            log: test_log(&format!("pair-{name}")),
            folder,
            roots: [app, lib],
            snapshots: [app_snapshot, lib_snapshot],
        }
    }

    /// The worktree of the repository at `at` in the pair.
    fn root(&self, at: usize) -> &Path {
        Path::new(&self.roots[at])
    }

    /// Plants a back commit of the repository at `at`, its snapshot with `files` written, at the builder's
    /// `refs/gate-back/<key>`, made in a clone so the worktree's own store lacks it: the commit.
    fn plant(&self, at: usize, files: &[(&str, &str)]) -> String {
        self.plant_changes(at, files, &[])
    }

    /// [`PairCase::plant`] with `removed` paths also deleted from the snapshot before its commit.
    fn plant_changes(&self, at: usize, files: &[(&str, &str)], removed: &[&str]) -> String {
        let scratch = self.folder.join(format!("scratch-{}", PAIR[at]));
        asked(&self.folder, &[], &["clone", "--quiet", &self.roots[at], &scratch.to_string_lossy()]).expect("the worktree is cloned");
        for path in removed {
            std::fs::remove_file(scratch.join(path)).expect("the back file is removed");
        }
        for path in removed {
            let mut parent = scratch.join(path).parent().map(Path::to_path_buf);
            while let Some(folder) = parent {
                if folder == scratch || std::fs::remove_dir(&folder).is_err() {
                    break;
                }
                parent = folder.parent().map(Path::to_path_buf);
            }
        }
        for (path, text) in files {
            put(&scratch.join(path), text);
        }
        asked(&scratch, &[], &["add", "-A", "-f"]).expect("the back files are added");
        asked(&scratch, &[], &[&COMMITTER[..], &["commit", "--quiet", "-m", "back"]].concat()).expect("the back commit is made");
        let back = asked(&scratch, &[], &["rev-parse", "HEAD"]).expect("HEAD is read").trim_end().to_owned();
        let bare = self.folder.join("builder").join(format!("{}.git", PAIR[at]));
        let target = format!("HEAD:refs/gate-back/{KEY}");
        asked(&scratch, &[], &["push", "--quiet", &bare.to_string_lossy(), &target]).expect("the back commit is pushed");
        back
    }

    /// The local transport whose builder is the pair's `builder` folder.
    fn local(&self) -> Local {
        Local::new(&format!("local:{}", self.folder.join("builder").display()), None).expect("a local transport")
    }

    /// What `act` makes of an attempt of the pair's call through `transport`, given the console interrupt
    /// `interrupt`.
    fn with_attempt<R>(&self, transport: &dyn Transport, interrupt: Option<Interrupt>, act: impl FnOnce(&mut Attempt<'_, '_>) -> R) -> R {
        let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
        let mut call = call_in(&self.roots[0], &self.log, &state);
        call.interrupt = interrupt;
        let mut attempt = Attempt::for_tests(&call, transport);
        act(&mut attempt)
    }

    /// The pair's sync-back of a passing run through `transport`, the box's line naming `line`, once `tweak` has
    /// set the attempt up.
    fn synced_with(&self, line: Option<&[BackCommit]>, transport: &dyn Transport, tweak: impl FnOnce(&mut Attempt<'_, '_>)) -> Result<Synced, End> {
        let targets = [0, 1].map(|at| Target::new(routed(PAIR[at], &self.roots[at]), PAIR[at], &self.snapshots[at], KEY));
        self.with_attempt(transport, None, |attempt| {
            tweak(attempt);
            sync_back(attempt, &targets, line, 0, false)
        })
    }

    /// The pair's sync-back of a passing run, the box's line naming `line`.
    fn synced(&self, line: Option<&[BackCommit]>) -> Result<Synced, End> {
        self.synced_with(line, &self.local(), |_| {})
    }

    /// The lines the sync-back said.
    fn said(&self) -> Vec<String> {
        crate::remote::log_texts(&self.log).lines().map(str::to_owned).collect()
    }

    /// The commit the repository at `at` keeps at the key's `-back` ref; `None` when it keeps none.
    fn kept(&self, at: usize) -> Option<String> {
        asked(self.root(at), &[], &["rev-parse", "--verify", "--quiet", KEPT])
            .ok()
            .map(|kept| kept.trim_end().to_owned())
    }

    /// The quarantine folders left in the store of the repository at `at`.
    fn quarantines(&self, at: usize) -> usize {
        std::fs::read_dir(self.root(at).join(".git").join("objects"))
            .expect("the store can be listed")
            .filter(|entry| {
                let entry = entry.as_ref().expect("an entry can be read");
                entry.file_name().to_string_lossy().starts_with("incoming-gate-")
            })
            .count()
    }

    /// Removes the pair's folder and log. A git process the case started (a fetch stopped at its cap, the builder's
    /// upload-pack beside it) may still be ending and hold a file of the folder open, so the removal is tried again
    /// while one is held, up to a hang guard of minutes.
    fn remove(self) {
        tree_removed(&self.folder, Instant::now() + PAIR_REMOVAL_GUARD, &mut || {}).expect("the pair can be removed");
        if self.log.exists() {
            std::fs::remove_file(&self.log).expect("the log can be removed");
        }
    }
}

/// The box's back commits line naming each of the pair's repositories with `commits`, in order.
fn line_of(commits: [Option<&str>; 2]) -> Vec<BackCommit> {
    PAIR.iter()
        .zip(commits)
        .map(|(name, commit)| ((*name).to_owned(), commit.map(str::to_owned)))
        .collect()
}

/// The refusal line of `case`'s repository at `at` for its back commit `back` touching `.gitmodules`.
fn touched_in(case: &PairCase, at: usize, back: &str) -> String {
    format!(
        "gate: remote changes not applied: {}: they touch .gitmodules, which a sync-back never writes; see git diff {} {}",
        PAIR[at],
        &case.snapshots[at].commit[..8],
        &back[..8]
    )
}

/// The start line of every sync-back a pair makes from the tests' builder, [`crate::test_support::HOST`].
const SYNCING: &str = "gate: syncing back from builder";

/// The same for `lib`.
const UNCHANGED_LIB: &str = "gate: the command changed no tracked file in lib on builder; nothing to bring back";

/// The lines `case` said, less the sync-back's start line and its end line: a pair that fetched a back commit says
/// one of each, first and last, and the end line's figure is any.
fn without_sync_back(case: &PairCase) -> Vec<String> {
    let mut said = case.said();
    assert!(said.len() >= 2, "a fetched pair says a start line and an end line: {said:?}");
    assert_eq!(said.remove(0), SYNCING, "the pair's one start line comes first");
    let end = said.pop().expect("the pair's one end line comes last");
    assert!(
        end.starts_with("gate: sync-back from builder ended in ") && end.ends_with(" s"),
        "the end line ends the sync-back, its figure any: {end}"
    );
    said
}

/// The single repository's sync-back of `case`'s app through the local transport.
fn single_app(case: &PairCase) -> Result<Synced, End> {
    let target = Target::new(routed(PAIR[0], &case.roots[0]), PAIR[0], &case.snapshots[0], KEY);
    case.with_attempt(&case.local(), None, |attempt| sync_back(attempt, &[target], None, 0, false))
}

/// Whether neither repository of `case` holds the file its back commit adds, app's `b.txt` and lib's `c.txt`.
fn nothing_written(case: &PairCase) -> bool {
    !case.root(0).join("b.txt").exists() && !case.root(1).join("c.txt").exists()
}

/// What `case` said between its start and end lines, less the lines of a transfer that is tried again.
fn without_retries(case: &PairCase) -> Vec<String> {
    let mut said = without_sync_back(case);
    said.retain(|line| !line.starts_with("gate: bringing the results back from builder failed ("));
    said
}

/// Fails unless `ended` is the failure of the fetch in lib's worktree, app's back commit kept.
fn assert_ended_by_lib_s_fetch(case: &PairCase, ended: &Result<Synced, End>) {
    assert!(
        matches!(ended, Err(End::Failed(why) | End::TransferFailed(why))
            if why.contains(" fetch ") && why.contains(&escaped(&case.roots[1])) && why.ends_with(KEPT_PAIR)),
        "the end is lib's fetch: {ended:?}"
    );
}

/// The commit a scratch clone's `HEAD` holds once `path` is written and committed there, pushed to `reference` of
/// the bare repository at `at`: made from whatever the clone [`PairCase::plant`] left stands on.
fn planted_on(case: &PairCase, at: usize, path: &str, reference: &str) -> String {
    let scratch = case.folder.join(format!("scratch-{}", PAIR[at]));
    put(&scratch.join(path), "more\n");
    asked(&scratch, &[], &["add", "-A", "-f"]).expect("the file is added");
    asked(&scratch, &[], &[&COMMITTER[..], &["commit", "--quiet", "-m", "more"]].concat()).expect("the commit is made");
    let bare = case.folder.join("builder").join(format!("{}.git", PAIR[at]));
    asked(&scratch, &[], &["push", "--quiet", &bare.to_string_lossy(), &format!("HEAD:{reference}")]).expect("the commit is pushed");
    asked(&scratch, &[], &["rev-parse", "HEAD"]).expect("HEAD is read").trim_end().to_owned()
}

/// The local transport, its upload-pack `pack` when there is one, the console interrupt `interrupt` raised as the
/// second repository's fetch is readied, and another run taking and letting go each of `locks` as a push target is
/// asked for.
struct Through {
    local: Local,
    pack: Option<String>,
    interrupt: Option<Interrupt>,
    readied: Cell<u32>,
    locks: Vec<String>,
}

impl Transport for Through {
    fn root(&self) -> &str {
        self.local.root()
    }

    fn call(&self, host: &str, line: &str, wire: Wire) -> Program {
        self.local.call(host, line, wire)
    }

    fn push_target(&self, profile: &Profile, repo: &str) -> Result<PushTarget, String> {
        passed_by_another_run(&self.locks);
        self.local.push_target(profile, repo)
    }

    fn upload_pack(&self, _profile: &Profile) -> Option<String> {
        self.readied.set(self.readied.get() + 1);
        if self.readied.get() == 2
            && let Some(interrupt) = self.interrupt
        {
            interrupt.raise();
        }
        self.pack.clone()
    }

    fn box_runs_here(&self) -> bool {
        self.local.box_runs_here()
    }
}

/// Takes and lets go each worktree lock of `locks` as another run does; fails when this run holds one.
fn passed_by_another_run(locks: &[String]) {
    for lock in locks {
        let (release, holder) = held_elsewhere(lock);
        release.send(()).expect("the other run is still there");
        holder.join().expect("the other run ends");
    }
}

/// The pair case `name` set up for a commit stage of app alone: app holds `files` committed beside `a.txt`, and its
/// snapshot is its `HEAD`, whose tree is its index's.
fn stage_case(name: &str, files: &[(&str, &str)]) -> PairCase {
    let mut case = PairCase::new(name);
    if !files.is_empty() {
        for (path, text) in files {
            put(&case.root(0).join(path), text);
        }
        asked(case.root(0), &[], &["add", "-A"]).expect("the files are added");
        asked(case.root(0), &[], &[&COMMITTER[..], &["commit", "--quiet", "-m", "more"]].concat()).expect("the files are committed");
        asked(case.root(0), &[], &["rev-parse", "HEAD"])
            .expect("HEAD is read")
            .trim_end()
            .clone_into(&mut case.snapshots[0].commit);
    }
    case.snapshots[0].head = Some(case.snapshots[0].commit.clone());
    case
}

/// app's commit stage through `transport` for hooks that ended `status`: how its sync-back ended, and how the stage
/// did.
fn staged_through(case: &PairCase, transport: &dyn Transport, status: i64) -> (Result<Synced, End>, Option<Staged>) {
    let (ended, staged, _) = checked_through(case, transport, status);
    (ended, staged)
}

/// How a commit stage's sync-back ended, how the stage did, and what it checked or why that could not be read.
type StagedChecked = (Result<Synced, End>, Option<Staged>, Option<Result<Checked, String>>);

/// [`staged_through`], with what the stage checked.
fn checked_through(case: &PairCase, transport: &dyn Transport, status: i64) -> StagedChecked {
    let target = Target::new(routed(PAIR[0], &case.roots[0]), PAIR[0], &case.snapshots[0], KEY);
    let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
    let mut call = call_in(&case.roots[0], &case.log, &state);
    call.commit_stage = true;
    let mut attempt = Attempt::for_tests(&call, transport);
    let ended = sync_back(&mut attempt, &[target], None, status, false);
    (ended, attempt.staged, attempt.checked)
}

/// The local transport whose upload-pack runs the shell words `then` from its second call on, the fetch's: after the
/// stage asked for its back commit, before anything is written.
fn on_fetch(case: &PairCase, then: &str) -> Through {
    from_call(case, 2, then)
}

/// The local transport whose upload-pack runs the shell words `then` from its call `nth` on: a pair makes two for
/// each repository, its `ls-remote`'s and then its fetch's, so lib's fetch is the fourth.
fn from_call(case: &PairCase, nth: u32, then: &str) -> Through {
    let count = case.folder.join("calls").to_string_lossy().replace('\\', "/");
    let pack = format!("f() {{ echo x >> '{count}'; if [ $(wc -l < '{count}') -ge {nth} ]; then {then}; fi; git-upload-pack \"$@\"; }}; f");
    Through {
        local: case.local(),
        pack: Some(pack),
        interrupt: None,
        readied: Cell::new(0),
        locks: Vec::new(),
    }
}

/// The names app's index stages against its `HEAD`, one a line.
fn staged_names(case: &PairCase) -> String {
    asked(case.root(0), &[], &["diff", "--cached", "--name-only"]).expect("the staged names are listed")
}

/// The text of app's file `path`.
fn text_of(case: &PairCase, path: &str) -> String {
    std::fs::read_to_string(case.root(0).join(path)).expect("the file can be read")
}

/// The bytes of app's real index file.
fn index_bytes(case: &PairCase) -> Vec<u8> {
    std::fs::read(case.root(0).join(".git").join("index")).expect("the index can be read")
}
