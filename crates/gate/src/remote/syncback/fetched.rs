//! The half of a sync-back made before any worktree lock is taken: the quarantines ended gates left are swept, the
//! builder is asked for the back commit, and the commit is fetched into a quarantine of its own and checked to be the one
//! the builder advertised, made from the worktree's snapshot. Nothing here reads or writes a worktree's files, its index
//! or its `HEAD`, and the fetch writes no `FETCH_HEAD`, so another run of the worktree, or the user's own git, goes on
//! meanwhile. The caller keeps the worktree's folder open throughout.

use std::cell::Cell;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use gate_router::escaped;

#[cfg(test)]
use super::PatchHook;
use super::{Target, Worktree, advertised, from_snapshot, git_failure_why, ignored_line, line, locked_with, not_passing};
use crate::remote::client::{Attempt, Called, End, Watch};
use crate::remote::git;
use crate::remote::launch::KILL_WAIT;
use crate::remote::payload;
use crate::remote::retry::GIT_SSH_FAILED;
use crate::remote::watchdog::{self, Cut};
use crate::slots::{self, Liveness};

#[cfg(test)]
thread_local! {
    /// What a test does with a sync-back's worktree root just before its fetch, once a stage's snapshot was checked.
    pub(super) static BEFORE_FETCH: std::cell::RefCell<Option<PatchHook>> = const { std::cell::RefCell::new(None) };
}

/// Where the sync-back's two calls that reach the builder go: the push's URL and ssh, the fetch's own pack command,
/// and the ref the back commit lives at.
pub(super) struct Remote<'a> {
    pub(super) url: &'a str,
    pub(super) pack: Option<&'a str>,
    pub(super) ssh: Option<&'a str>,
    pub(super) reference: &'a str,
}

impl Remote<'_> {
    /// The words of a call: its `words`, the pack command when there is one, then `--`, the URL and the ref.
    pub(super) fn args(&self, words: &[&str]) -> Vec<String> {
        let mut args: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
        args.extend(self.pack.map(|pack| format!("--upload-pack={pack}")));
        args.extend(["--".to_owned(), self.url.to_owned(), self.reference.to_owned()]);
        args
    }
}

/// The builder's repository of one worktree as the transport names it: the push's URL and ssh, and the fetch's own pack
/// command.
pub(super) struct Source {
    url: String,
    pack: Option<String>,
    ssh: Option<String>,
}

impl Source {
    /// The builder's repository of `worktree`, once the quarantines gates that ended left in the worktree's store are
    /// swept, each that could not be removed said.
    pub(super) fn of(attempt: &mut Attempt<'_, '_>, worktree: &Worktree<'_>) -> Result<Source, End> {
        let profile = attempt.profile();
        let pushed = attempt.transport.push_target(&profile, &worktree.target.repo).map_err(End::Failed)?;
        let pack = attempt.transport.upload_pack(&profile);
        for line in swept(worktree.objects(), SystemTime::now(), slots::gate_liveness) {
            attempt.say(line);
        }
        Ok(Source {
            url: pushed.url,
            pack,
            ssh: pushed.ssh_command,
        })
    }

    /// Where the sync-back's calls for `target` go.
    pub(super) fn remote<'a>(&'a self, target: &'a Target<'_>) -> Remote<'a> {
        Remote {
            url: &self.url,
            pack: self.pack.as_deref(),
            ssh: self.ssh.as_deref(),
            reference: &target.reference,
        }
    }
}

/// The back commit the builder advertised, and the quarantine its fetched objects are read from.
pub(super) struct Back<'a> {
    pub(super) commit: &'a str,
    pub(super) quarantine: &'a Quarantine,
}

/// What the fetch of a back commit came to.
pub(super) enum Brought {
    /// The commit the builder advertised is in its quarantine, made from the worktree's snapshot.
    Ours,
    /// The advertised commit is not one made from the worktree's snapshot: the line said for it.
    Ignored(String),
    /// The fetch was stopped at its cap or its transfer ceiling, its line said: the run's end.
    Stopped(End),
}

/// Fetches the back commit `back` from `remote` into its quarantine ([`fetch`]) and checks it ([`stale`]), for a run
/// whose command ended `status`.
pub(super) fn brought(
    attempt: &mut Attempt<'_, '_>,
    worktree: &Worktree<'_>,
    remote: &Remote<'_>,
    back: &Back<'_>,
    status: i64,
) -> Result<Brought, End> {
    if let Some(stopped) = fetch(attempt, worktree, remote, back.quarantine, status)? {
        return Ok(Brought::Stopped(stopped));
    }
    Ok(stale(attempt, worktree, back)?.map_or(Brought::Ours, Brought::Ignored))
}

/// This gate's start in Unix epoch milliseconds, read as the gate reads it for its slots, with the
/// `--test-own-start-fails` seam `seam`, which names its quarantine beside its pid; else why it cannot be read.
fn own_start(seam: bool) -> Result<u64, End> {
    slots::own_start(seam)
        .map(slots::epoch_ms)
        .map_err(|error| End::Failed(format!("cannot read this gate's start: {error}")))
}

/// The back commit the builder advertises for this run, from `ls-remote` of its ref; `None` when it holds none. The
/// call's time is added to the run's back check however it ends.
pub(super) fn has_back(attempt: &mut Attempt<'_, '_>, worktree: &Worktree<'_>, remote: &Remote<'_>) -> Result<Option<String>, End> {
    let ls_remote = Network {
        verb: "ls-remote",
        watch: Watch::Deadline(attempt.deadline_for("ls-remote", attempt.git.limit)),
        set: &[],
    };
    let args = remote.args(&["ls-remote"]);
    let started = Instant::now();
    let called = transfer_retried(attempt, worktree, remote, (&ls_remote, &args), |attempt, called| {
        checked(attempt, worktree, &ls_remote, &args, called)
    });
    // Each repository asked adds its time to the run's back check, a pair asking only for those the box named a commit
    // of, retries and their pauses included.
    attempt.split.back_check = Some(attempt.split.back_check.unwrap_or_default() + started.elapsed());
    let called = called?;
    Ok(advertised(&called.lines, remote.reference))
}

/// The words of the sync-back's fetch: every object it sends is checked; `FETCH_HEAD`, which the user's own fetches and
/// other runs' share, is not written; and the automatic housekeeping git would
/// otherwise start inside the fetch's own job — a `maintenance run --auto` or a `gc --auto`, whose lock a Ctrl+C
/// during the fetch can leave in the user's repository — is off. Only the fetch, which runs with the console
/// interrupt, needs this: the calls that hold a lock already run without it.
pub(super) const FETCH_WORDS: [&str; 11] = [
    "-c",
    "fetch.fsckObjects=true",
    "-c",
    "maintenance.auto=false",
    "-c",
    "gc.auto=0",
    "fetch",
    "--progress",
    "--no-recurse-submodules",
    "--no-tags",
    "--no-write-fetch-head",
];

/// Fetches the back ref the builder holds, its objects written into `quarantine` alone, every object it sends checked, and
/// no `FETCH_HEAD`, tag or submodule. A commit stage's snapshot is the one object no ref of the PC's names, so
/// only its fetch names it as a negotiation tip, and only while the store holds it: the tip is what lets the builder
/// send only the fix back. A single repository's and each of a pair's saved snapshot ref already names the snapshot, so
/// they fetch as they always have. It says its progress, which a live fetch keeps sending on standard error, so only a
/// fetch that went quiet stalls. Its job may write at most the attempt's fetch cap: past it the fetch is stopped, and
/// the run of the command that ended `status` ends with the line saying the changes stay on the builder, a passing run
/// as 1. One still running at its transfer ceiling is stopped with the TRANSFER TIMED OUT line: a passing run ends
/// killed, and a failing one keeps its command's status. That end; `None` when the fetch went through.
pub(super) fn fetch(
    attempt: &mut Attempt<'_, '_>,
    worktree: &Worktree<'_>,
    remote: &Remote<'_>,
    quarantine: &Quarantine,
    status: i64,
) -> Result<Option<End>, End> {
    let set = quarantine.env();
    let fetch = Network {
        verb: "fetch",
        watch: Watch::Fetch(attempt.limits_for("fetch"), Some(attempt.fetch_cap)),
        set: &set,
    };
    let begun = Instant::now();
    let stopped = fetched(attempt, worktree, remote, &fetch, status);
    // A pair's sync-back fetches once per repository, and its part of the run's split is their sum, retries and their
    // pauses included.
    attempt.split.sync_back = Some(attempt.split.sync_back.unwrap_or_default() + begun.elapsed());
    stopped
}

/// The fetch of [`fetch`], its call `fetch` given the quarantine's variables: a commit stage's snapshot is named as the
/// tip when the store holds it, and the fetch is made once more without the tip when the snapshot went between the
/// check and the fetch; every other sync-back fetches with no tip, as it always has.
fn fetched(
    attempt: &mut Attempt<'_, '_>,
    worktree: &Worktree<'_>,
    remote: &Remote<'_>,
    fetch: &Network<'_>,
    status: i64,
) -> Result<Option<End>, End> {
    let snapshot = worktree.snapshot();
    let tipped = attempt.call.commit_stage && holds(attempt, worktree, fetch.set);
    let tip = format!("--negotiation-tip={snapshot}");
    let words: Vec<&str> = if tipped {
        FETCH_WORDS.iter().copied().chain([tip.as_str()]).collect()
    } else {
        FETCH_WORDS.to_vec()
    };
    #[cfg(test)]
    BEFORE_FETCH.with_borrow_mut(|hook| {
        if let Some(hook) = hook {
            hook(worktree.root());
        }
    });
    let mut went = false;
    let args = remote.args(&words);
    let judge = Judge {
        worktree,
        fetch,
        remote,
        args: &args,
        status,
    };
    let stopped = transfer_retried(attempt, worktree, remote, (fetch, &args), |attempt, called| {
        if tipped && tip_gone(&called, snapshot) {
            went = true;
            return Ok(None);
        }
        judge.judge(attempt, called)
    })?;
    if !went {
        return Ok(stopped);
    }
    attempt.logged(&format!(
        "gate: the stage's snapshot {snapshot} went before the fetch; fetching without it"
    ));
    let args = remote.args(&FETCH_WORDS);
    let judge = Judge {
        worktree,
        fetch,
        remote,
        args: &args,
        status,
    };
    transfer_retried(attempt, worktree, remote, (fetch, &args), |attempt, called| judge.judge(attempt, called))
}

/// Whether the fetch `called` failed because git could not read the commit its tip names: the stage's snapshot went
/// between the check and the fetch.
fn tip_gone(called: &Called, snapshot: &str) -> bool {
    called.cut.is_none() && called.status != 0 && git::failure_text(&called.lines).contains(&format!("fatal: the object {snapshot} does not exist"))
}

/// One fetch's calls as they are judged: the worktree, the call with its words, where the builder holds the back ref,
/// and the status of the command the fetch serves.
struct Judge<'a, 't> {
    worktree: &'t Worktree<'t>,
    fetch: &'a Network<'a>,
    remote: &'a Remote<'a>,
    args: &'a [String],
    status: i64,
}

impl Judge<'_, '_> {
    /// What the fetch call `called` means: the run's end when it was stopped at its cap or at its transfer ceiling,
    /// `None` when it went through, and the run's failure otherwise.
    fn judge(&self, attempt: &mut Attempt<'_, '_>, called: Called) -> Result<Option<End>, End> {
        let (worktree, remote, status) = (self.worktree, self.remote, self.status);
        match called.cut {
            Some(Cut::TooBig(cap)) => {
                attempt.noted(&called);
                attempt.say(worktree.said(stopped_line(cap, remote.reference)));
                Ok(Some(End::Status(not_passing(status))))
            }
            Some(Cut::Ceiling(ceiling)) => {
                attempt.say(watchdog::transfer_line(ceiling, "fetching the sync-back"));
                attempt.noted(&called);
                if status == 0 { Err(End::Killed) } else { Ok(Some(End::Status(status))) }
            }
            _ => checked(attempt, worktree, self.fetch, self.args, called).map(|_| None),
        }
    }
}

/// Whether the worktree's store holds the run's snapshot, as git given the variables `set` sees it: `git cat-file -e`
/// exits 0 only when it does. It is a sub-millisecond local object lookup, which takes no interrupt as [`locked_call`]
/// takes none, since the fetch right after it ends on a Ctrl+C anyway. A store without it is no failure — only a fetch
/// made without the tip, since a stage's snapshot is a loose commit no ref names, which a `git gc --prune=now` during
/// the stage can take away — but a check git could not finish is said, and is no snapshot held either.
fn holds(attempt: &mut Attempt<'_, '_>, worktree: &Worktree<'_>, set: &[(&str, &OsStr)]) -> bool {
    let snapshot = worktree.snapshot();
    let object = format!("{snapshot}^{{commit}}");
    let args = ["cat-file", "-e", object.as_str()];
    match worktree.git.status_within(&locked_with(worktree, &args, set, attempt.git), 0) {
        Ok((status, _, _)) => status.success(),
        Err(error) => {
            let why = String::from(error);
            attempt.logged(&format!(
                "gate: cannot check the stage's snapshot {snapshot} before the fetch ({why}); fetching without it"
            ));
            false
        }
    }
}

/// The real object store `objects` as `GIT_ALTERNATE_OBJECT_DIRECTORIES` names it: as it is, or C-quoted, its `\` and
/// `"` escaped, when it holds the list's separator `;` or starts with the `"` git reads a quoted entry by.
pub(super) fn alternates(objects: &Path) -> OsString {
    let bytes = objects.as_os_str().as_encoded_bytes();
    if !bytes.contains(&b';') && bytes.first() != Some(&b'"') {
        return objects.as_os_str().to_owned();
    }
    let mut quoted = String::from('"');
    for character in objects.to_string_lossy().chars() {
        if matches!(character, '\\' | '"') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    OsString::from(quoted)
}

/// What the folder a sync-back's fetch writes its objects into is named, in the repository's object store:
/// `incoming-gate-<pid>-<start>-<nonce>`, for the gate's pid, its start in Unix epoch milliseconds and a nonce.
const INCOMING: &str = "incoming-gate-";
/// The file a quarantine whose objects could not be moved in holds, so that no sweep removes it at once.
const KEPT_MARK: &str = "gate-kept";
/// What the reason a move into the store failed for starts with.
const UNMOVED: &str = "the fetched objects could not be moved into the repository";
/// What the name of a pack's own file starts with: `pack-<hash>.<kind>`.
const PACK_FILE: &str = "pack-";
/// Windows' error for a file another process holds open, which refuses its move or its removal.
const SHARING_VIOLATION: i32 = 32;
/// How long a move or a removal waits before it tries again a file another process holds open.
const RETRY_STEP: Duration = Duration::from_millis(20);

/// The name of the quarantine of the gate `pid` started at `start`, in Unix epoch milliseconds, for the nonce `nonce`.
pub(super) fn incoming_name(pid: u32, start: u64, nonce: &str) -> String {
    format!("{INCOMING}{pid}-{start}-{nonce}")
}

/// The pid and the start of the gate the quarantine `name` was made for; `None` for a name that does not read as one.
pub(super) fn incoming_owner(name: &str) -> Option<(u32, u64)> {
    let mut parts = name.strip_prefix(INCOMING)?.splitn(3, '-');
    let pid = parts.next()?.parse().ok()?;
    let start = parts.next()?.parse().ok()?;
    parts.next().filter(|nonce| !nonce.is_empty())?;
    Some((pid, start))
}

/// The folder a sync-back's fetch writes its objects into, inside the repository's object store `objects` so that each
/// move into the store is a rename. git is given it as its object store and the real one as its alternate, so nothing
/// reaches the store before the back commit is kept or applied; it is removed at the sync-back's end, unless a move
/// that failed kept it.
pub(super) struct Quarantine {
    pub(super) folder: PathBuf,
    objects: PathBuf,
    /// The store as the alternates variable names it.
    alternates: OsString,
    /// Whether a move that failed kept the folder.
    kept: Cell<bool>,
    /// How long the sync-back's move waits for a file another process holds open: [`KILL_WAIT`], or a test's own.
    pub(super) wait: Duration,
}

impl Quarantine {
    /// The new quarantine of `attempt`'s fetch in `worktree`'s store, named for this gate and a nonce, `suffix` after them.
    pub(super) fn of_run(attempt: &Attempt<'_, '_>, worktree: &Worktree<'_>, suffix: &str) -> Result<Quarantine, End> {
        let name = incoming_name(std::process::id(), own_start(attempt.own_start_fails)?, &payload::job_nonce());
        Quarantine::made(worktree.objects(), &format!("{name}{suffix}")).map_err(End::Failed)
    }

    /// The new folder `name` made in the object store `objects`; else why it could not be made, escaped.
    pub(super) fn made(objects: &Path, name: &str) -> Result<Quarantine, String> {
        let folder = objects.join(name);
        std::fs::create_dir(&folder).map_err(|error| escaped(&format!("cannot make {}: {error}", folder.display())))?;
        Ok(Quarantine {
            folder,
            objects: objects.to_path_buf(),
            alternates: alternates(objects),
            kept: Cell::new(false),
            wait: KILL_WAIT,
        })
    }

    /// The variables that point git at the quarantine, the store its alternate: what the fetch and every call that reads
    /// the objects it brought are given.
    pub(super) fn env(&self) -> [(&'static str, &OsStr); 2] {
        [
            ("GIT_OBJECT_DIRECTORY", self.folder.as_os_str()),
            ("GIT_ALTERNATE_OBJECT_DIRECTORIES", self.alternates.as_os_str()),
        ]
    }

    /// Moves the fetched objects into the store as [`move_plan`] orders them, a file the store holds already left where
    /// it is; a file another process holds open is tried again for up to `wait`, `held` called before each wait. A move
    /// that fails even so, or a quarantine that cannot be listed, stops there: every file the move put into the store
    /// is returned to the quarantine, and the quarantine is kept, marked: why, and where the objects are kept. A
    /// quarantine that is gone keeps nothing, and the reason says so.
    pub(super) fn moved_in(&self, wait: Duration, mut held: impl FnMut()) -> Result<(), String> {
        let deadline = Instant::now() + wait;
        let plan = match move_plan(&self.folder, &self.objects) {
            Ok(plan) => plan,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(format!("{UNMOVED}: the quarantine folder is gone")),
            Err(error) => return Err(self.kept_for(&format!("cannot list the quarantine: {error}"))),
        };
        let mut done = Vec::new();
        for (source, target) in &plan {
            match moved(source, target, deadline, &mut held) {
                Ok(true) => done.push((source, target)),
                Ok(false) => {}
                Err(error) => {
                    let shown = source.strip_prefix(&self.folder).unwrap_or(source).display();
                    let unreturned = returned(&done, wait, &mut held);
                    return Err(self.kept_for(&format!("{shown}: {error}{unreturned}")));
                }
            }
        }
        Ok(())
    }

    /// Keeps the quarantine after a move that failed for `detail`, marked with [`KEPT_MARK`]: the reason, escaped, which
    /// says where the objects are kept, and when the mark could not be written, that a later sweep may remove them.
    fn kept_for(&self, detail: &str) -> String {
        self.kept.set(true);
        let unmarked = match std::fs::write(self.folder.join(KEPT_MARK), "") {
            Ok(()) => String::new(),
            Err(error) => format!("; it could not be marked kept, so the next sync-back may remove it: {error}"),
        };
        escaped(&format!("{UNMOVED}: {detail}; they are kept in {}{unmarked}", self.folder.display()))
    }

    /// Removes the quarantine whole, unless a move that failed kept it; a file another process holds open is tried
    /// again for up to `wait`, `held` called before each wait. The line saying it could not be removed even so.
    pub(super) fn removed(&self, wait: Duration, mut held: impl FnMut()) -> Option<String> {
        if self.kept.get() {
            return None;
        }
        tree_removed(&self.folder, Instant::now() + wait, &mut held)
            .err()
            .map(|error| unremoved_line(&self.folder, &error))
    }
}

/// The moves that bring the quarantine `folder`'s objects into the store `objects`, in order, each a file and where it
/// goes: the packs' own files, every `.idx` after all the others, so that git sees no pack before its data is in;
/// then the loose objects of each two-hex-digit folder. A `.keep`, or any other file, is left to the quarantine's
/// removal, and a `pack` folder the quarantine lacks holds nothing; a quarantine `folder` that is gone is a `NotFound`
/// error.
pub(super) fn move_plan(folder: &Path, objects: &Path) -> io::Result<Vec<(PathBuf, PathBuf)>> {
    let mut loose = listed(folder)?;
    let mut packs = names_in(&folder.join("pack"))?;
    packs.retain(|name| name.starts_with(PACK_FILE) && !is_kind(name, "keep"));
    packs.sort();
    packs.sort_by_key(|name| is_kind(name, "idx"));
    let mut plan: Vec<(PathBuf, PathBuf)> = packs
        .iter()
        .map(|name| (folder.join("pack").join(name), objects.join("pack").join(name)))
        .collect();
    loose.retain(|name| name.len() == 2 && is_hex(name));
    loose.sort();
    for part in loose {
        let mut files = names_in(&folder.join(&part))?;
        files.retain(|name| is_hex(name));
        files.sort();
        plan.extend(files.iter().map(|name| (folder.join(&part).join(name), objects.join(&part).join(name))));
    }
    Ok(plan)
}

/// Whether the file `name`'s extension is `kind`, its letter case aside.
fn is_kind(name: &str, kind: &str) -> bool {
    Path::new(name).extension().is_some_and(|extension| extension.eq_ignore_ascii_case(kind))
}

/// Whether `name` is hex digits alone, as the folders and the files of loose objects are named.
fn is_hex(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The names in `folder` that are text, as git names every file it writes; a folder that cannot be listed, or is not
/// there, is an error.
fn listed(folder: &Path) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        names.extend(entry?.file_name().into_string().ok());
    }
    Ok(names)
}

/// The names [`listed`] reads in `folder`; none when there is no such folder.
fn names_in(folder: &Path) -> io::Result<Vec<String>> {
    match listed(folder) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        names => names,
    }
}

/// Moves the file `source` to `target`, its folder made when missing, never replacing a file `target` names, which
/// has the same content under the same name: whether it moved, `false` when `target` was there already. Tried again
/// every [`RETRY_STEP`] until `deadline` while another process holds it open, `held` called before each wait.
fn moved(source: &Path, target: &Path, deadline: Instant, held: &mut impl FnMut()) -> io::Result<bool> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match retried(deadline, held, || gate_win32::move_no_replace(source, target)) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error),
    }
}

/// Returns each file a move that failed put into the store, `done` as its source in the quarantine and its target in
/// the store, to the quarantine, the last moved first; a file another process holds open is tried again for up to
/// `wait`, `held` called before each wait. What the kept line adds: nothing when every file went back, else how many
/// could not and where the first of them is.
fn returned(done: &[(&PathBuf, &PathBuf)], wait: Duration, held: &mut impl FnMut()) -> String {
    let deadline = Instant::now() + wait;
    let stuck: Vec<&PathBuf> = done
        .iter()
        .rev()
        .filter(|(source, target)| retried(deadline, &mut *held, || gate_win32::move_no_replace(target, source)).is_err())
        .map(|(_, target)| *target)
        .collect();
    match stuck.first() {
        None => String::new(),
        Some(first) => format!("; {} moved files could not be returned: {}", stuck.len(), first.display()),
    }
}

/// Removes the folder `path` whole, tried again every [`RETRY_STEP`] until `deadline` while another process holds a
/// file of it open, `held` called before each wait; a folder already gone counts as removed.
pub(super) fn tree_removed(path: &Path, deadline: Instant, held: &mut impl FnMut()) -> io::Result<()> {
    retried(deadline, held, || match std::fs::remove_dir_all(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        done => done,
    })
}

/// What `act` ends with, tried again every [`RETRY_STEP`] until `deadline` while it fails as another process holds its
/// file open, `held` called before each wait.
fn retried(deadline: Instant, held: &mut impl FnMut(), mut act: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    loop {
        match act() {
            Err(error) if error.raw_os_error() == Some(SHARING_VIOLATION) && Instant::now() < deadline => {
                held();
                thread::sleep(RETRY_STEP);
            }
            done => return done,
        }
    }
}

/// The line said for the folder `path`, which could not be removed for `error`.
fn unremoved_line(path: &Path, error: &io::Error) -> String {
    format!("gate: remote could not remove {}: {error}", escaped(&path.display().to_string()))
}

/// The line said for the store `objects`, which could not be listed for `error` to sweep the quarantines left in it.
fn unlisted_line(objects: &Path, error: &io::Error) -> String {
    escaped(&format!(
        "gate: remote could not list {} for leftover sync-backs: {error}",
        objects.display()
    ))
}

/// How long a quarantine marked kept stays, from its mark's last write, before a sweep removes it.
const KEPT_FOR: Duration = Duration::from_hours(7 * 24);

/// The most quarantines marked kept, of gates that ended, a sweep leaves in an object store.
const KEPT_MOST: usize = 3;

/// Removes the quarantines in the store `objects` that gates which ended left, tried once each: one whose gate is gone
/// by `liveness` at once, unless it is marked kept, and a kept one once it is [`KEPT_FOR`] old at `now`, or once
/// [`KEPT_MOST`] kept ones are newer. A live gate's own, one whose gate's liveness cannot be read, and a folder whose
/// name does not read as a quarantine's are left, and not counted. Nothing is said of a removal: the lines saying each
/// quarantine that could not be removed, or the store that could not be listed.
pub(super) fn swept(objects: &Path, now: SystemTime, liveness: impl Fn(u32, u64) -> Liveness) -> Vec<String> {
    let names = match names_in(objects) {
        Ok(names) => names,
        Err(error) => return vec![unlisted_line(objects, &error)],
    };
    let mut ended = Vec::new();
    let mut kept = Vec::new();
    for folder in names.iter().filter_map(|name| ended_quarantine(objects, name, &liveness)) {
        match kept_since(&folder, now) {
            Some(since) if now.duration_since(since).is_ok_and(|age| age < KEPT_FOR) => kept.push((since, folder)),
            _ => ended.push(folder),
        }
    }
    // The oldest go first, so the newest kept ones stay.
    kept.sort();
    let extra = kept.len().saturating_sub(KEPT_MOST);
    ended.extend(kept.into_iter().take(extra).map(|(_, folder)| folder));
    ended
        .iter()
        .filter_map(|folder| {
            tree_removed(folder, Instant::now(), &mut || {})
                .err()
                .map(|error| unremoved_line(folder, &error))
        })
        .collect()
}

/// The quarantine `name` in the store `objects` when it is a folder whose gate is gone by `liveness`; `None` for a live
/// gate's, one whose gate's liveness cannot be read, and a name that does not read as a quarantine's.
fn ended_quarantine(objects: &Path, name: &str, liveness: &impl Fn(u32, u64) -> Liveness) -> Option<PathBuf> {
    let (pid, start) = incoming_owner(name)?;
    let folder = objects.join(name);
    (folder.is_dir() && matches!(liveness(pid, start), Liveness::Gone)).then_some(folder)
}

/// When the quarantine `folder` was marked kept, as a sweep ages it: its mark's last write; when that cannot be read or
/// lies past `now`, the folder's creation; when that cannot be read or lies past `now` either, `now`, so it counts as
/// newly kept and [`KEPT_MOST`] still bounds it. `None` when it is not marked kept.
fn kept_since(folder: &Path, now: SystemTime) -> Option<SystemTime> {
    let mark = match std::fs::metadata(folder.join(KEPT_MARK)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        mark => mark,
    };
    let past = |time: io::Result<SystemTime>| time.ok().filter(|time| *time <= now);
    let since = past(mark.and_then(|mark| mark.modified())).or_else(|| past(std::fs::metadata(folder).and_then(|folder| folder.created())));
    Some(since.unwrap_or(now))
}

/// The line said for a fetch stopped once its job wrote more than `cap` bytes, whose changes stay at `reference`.
fn stopped_line(cap: u64, reference: &str) -> String {
    format!(
        "gate: remote sync-back stopped: the fetch wrote more than {}; the run's changes stay on the builder ({reference})",
        watchdog::size(cap)
    )
}

/// One git call of the sync-back that reaches the builder: its verb, and how it is watched. `ls-remote` gets the git
/// limit; `fetch`, which may take long, ends once nothing came from it for the run's stall window, or at its transfer
/// ceiling, counted from its own start.
struct Network<'a> {
    verb: &'static str,
    watch: Watch,
    /// The variables the call is given beside the ssh it runs: the quarantine's, for the fetch.
    set: &'a [(&'a str, &'a OsStr)],
}

/// git with `args`, the call `network` that reaches the builder, made by [`reached`] as [`Attempt::transfer_call`]
/// makes a transfer, each retry said with the reason [`failure_why`] gives, and its last call ended by `judge`. When
/// that call failed as a connection fails with no retry left, the failure `judge` gives is the run's
/// [`End::TransferFailed`]. A retried fetch writes into the same quarantine.
fn transfer_retried<T>(
    attempt: &mut Attempt<'_, '_>,
    worktree: &Worktree<'_>,
    remote: &Remote<'_>,
    (network, args): (&Network<'_>, &[String]),
    mut judge: impl FnMut(&mut Attempt<'_, '_>, Called) -> Result<T, End>,
) -> Result<T, End> {
    let transferred = attempt.transfer_call(
        GIT_SSH_FAILED,
        network.watch,
        |attempt, watch| reached(attempt, worktree, remote, &Network { watch, ..*network }, args),
        |called| failure_why(worktree.target.root, network, args, called),
    )?;
    match judge(attempt, transferred.called) {
        Err(End::Failed(why)) if transferred.exhausted => Err(End::TransferFailed(why)),
        end => end,
    }
}

/// Why the call `network` with `args` in the worktree at `root`, made by [`reached`], failed: its cut, or git's
/// failure.
fn failure_why(root: &str, network: &Network<'_>, args: &[String], called: &Called) -> String {
    match called.cut {
        Some(cut) => escaped(&cut.reason(&format!("git {}", network.verb))),
        None => git_failure_why(root, args, called),
    }
}

/// git with `args` in `worktree`, the call `network` that reaches the builder: retried when it failed before the
/// banner, its lines kept out of the log, and killed as its watch says or at a line longer than the cap; the call that
/// counts, however it ended. A retried call is given the same variables, so a retried fetch writes into the same
/// quarantine.
fn reached(
    attempt: &mut Attempt<'_, '_>,
    worktree: &Worktree<'_>,
    remote: &Remote<'_>,
    network: &Network<'_>,
    args: &[String],
) -> Result<Called, End> {
    let mut set = network.set.to_vec();
    set.extend(remote.ssh.map(|ssh| ("GIT_SSH_COMMAND", OsStr::new(ssh))));
    let (called, _) = attempt.with_retry(GIT_SSH_FAILED, |attempt| {
        attempt.git_in(worktree.root(), &worktree.git, args, &set, network.watch)
    })?;
    Ok(called)
}

/// The call `network` with `args` that [`reached`] made, ended: a cut or a failure is the run's, or its interrupt when
/// the console interrupt was raised during the call.
fn checked(attempt: &mut Attempt<'_, '_>, worktree: &Worktree<'_>, network: &Network<'_>, args: &[String], called: Called) -> Result<Called, End> {
    if called.cut.is_some() {
        attempt.noted(&called);
        return Err(End::Failed(failure_why(worktree.target.root, network, args, &called)));
    }
    if called.status != 0 {
        attempt.go_on()?;
        return Err(End::Failed(failure_why(worktree.target.root, network, args, &called)));
    }
    Ok(called)
}

/// The line said for the advertised commit `back` when it was not made from the worktree's snapshot, or is no commit but
/// names one, as a tag does; `None` when it was. One `rev-list --parents` line of the commit, read through the
/// quarantine, holds the answer. A commit the fetch did not bring, as its ref moved in between, fails the run, since its
/// changes are not here: git is kept from asking a partial clone's own remote for it.
fn stale(attempt: &Attempt<'_, '_>, worktree: &Worktree<'_>, back: &Back<'_>) -> Result<Option<String>, End> {
    let asked = ["rev-list", "--parents", "-n", "1", back.commit, "--"];
    let [objects, alternates] = back.quarantine.env();
    let set = [objects, alternates, ("GIT_NO_LAZY_FETCH", OsStr::new("1"))];
    let parents = line(attempt, worktree, &asked, &set)?;
    let read = parents.split(' ').next().unwrap_or_default();
    let ours = read == back.commit && from_snapshot(&parents, worktree.snapshot());
    Ok((!ours).then(|| ignored_line(read, worktree.snapshot())))
}

/// Removes `quarantine` once the sync-back it was made for ended and let its locks go, unless a move that failed kept it;
/// one that cannot be removed is said, and the sync-back's end stands.
pub(super) fn cleared(attempt: &mut Attempt<'_, '_>, quarantine: &Quarantine) {
    if let Some(line) = quarantine.removed(KILL_WAIT, || {}) {
        attempt.say(line);
    }
}
