//! Laying out the work folder, its inputs check, the work lock and `NotLaidOut`.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::PoisonError;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime};

use gate_args::BoxSeams;
use gate_router::escaped;
use gate_wire::{PathForm, layout_text, names_another_layout, ordinal_upper, trees, work_folder_took_line, work_folder_waiting_line};

use crate::boxside::forward::{ClientGone, OutputLock};
use crate::boxside::heartbeat;
use crate::boxside::inputs;
use crate::boxside::preflight::{self, Failed, Turn, Unready, Waited};
use crate::boxside::run::{
    Beat, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, LOCK_VIOLATION, REFUSED_STATUS, Repo, Request, SHARE_READ_WRITE,
    SHARING_VIOLATION, WorkGit, repo_name_of, said,
};
use crate::boxside::stamping;
use crate::boxside::tools;
use crate::console::Console;
use crate::remote::{Refusal, refused_line};

/// What the layout step lays out ([`WorkGit::lay_out`]): the work folder, the main repo and the siblings of a pair,
/// none for one repo, and the folders below the main repo's tree its clear after an interrupted command spares. A run
/// and the inputs verb each build one, so both lay the work folder out alike, each sparing what its payload names.
pub(in crate::boxside) struct Laid<'r> {
    pub(super) work: &'r str,
    /// The payload's key, which names the work folder's jobs ([`gate_wire::is_job_name`]); the work folder's last name
    /// matches it only without regard to case.
    pub(super) key: &'r str,
    pub(super) main: &'r Repo<'r>,
    pub(super) siblings: &'r [Repo<'r>],
    /// The run's `SpareFolders`, each a folder path below the main repo's tree ([`gate_router::spare::Spared`]).
    pub(super) spare: &'r [String],
}

impl Laid<'_> {
    /// Every repo laid out, the main one first.
    pub(super) fn repos(&self) -> impl Iterator<Item = &Repo<'_>> {
        std::iter::once(self.main).chain(self.siblings)
    }

    /// The layout the work folder is laid out in, as its record says it ([`layout_text`]): one repo's for no leaf, else
    /// `pair` followed by the leaf, then each sibling's name sorted without regard to ASCII case, one space before
    /// each, so the same siblings named in another order are the same layout.
    pub(super) fn layout(&self) -> String {
        let siblings = self.siblings.iter().filter_map(|repo| repo.name.as_deref()).collect();
        layout_text(self.main.name.as_deref(), siblings)
    }
}

/// Lays out the work folder `asked` holds as a run of the same repos does before its checkout ([`WorkGit::lay_out`]):
/// for one repo, its bare repository; for a sibling pair, the main repo in `{work}\{leaf}` and each sibling in
/// `{work}\{name}` with its own bare repository, as [`repos`] lays them out. Under the work folder's lock file, which
/// the caller holds; git's output is forwarded as a run's is. The held work folder; else `Err` with the status, its
/// lines said: a failing git step's, or 75 for a work folder that could not be laid out, its `layout` tag and line said
/// as a run says them.
pub(in crate::boxside) fn lay_out_alone(asked: &inputs::WorkLock<'_>, console: &mut Console) -> Result<File, u32> {
    let (main, siblings) = match asked.pair {
        None => (Repo::new(None, asked.work.to_owned(), asked.bare, ""), Vec::new()),
        Some(pair) => {
            let names = pair.trees();
            let (main_tree, sibling_trees) = trees(
                asked.work,
                names.split_first().map(|(leaf, siblings)| (*leaf, siblings)),
                PathForm::Windows,
            );
            let siblings = pair
                .siblings()
                .iter()
                .zip(sibling_trees)
                .map(|(sibling, tree)| Repo::new(Some(sibling.name()), tree, sibling.bare(), ""))
                .collect();
            (Repo::new(Some(pair.leaf()), main_tree, asked.bare, ""), siblings)
        }
    };
    let laid = Laid {
        work: asked.work,
        key: asked.key,
        main: &main,
        siblings: &siblings,
        spare: asked.spare,
    };
    let laid_out = swept(&laid)
        .map_err(NotLaidOut::Refused)
        .and_then(|()| WorkGit::ready(asked.lock, &OutputLock::default(), &ClientGone::default(), None).lay_out(&laid, console));
    let not = match laid_out {
        Ok(held) => return Ok(held),
        Err(not) => not,
    };
    match not.refusal() {
        Ok(why) => Err(layout_refused_alone(asked.nonce, repo_name_of(asked.bare), &why, console)),
        Err(failed) => Err(said(console, &failed)),
    }
}

/// Refuses a run or a verb that lays the work folder out `layout` for `why`, before its output lock is shared with a
/// heartbeat: its refusal tag naming `nonce`, then the line naming the repo `repo` and why
/// ([`crate::remote::layout_line`]); 75.
pub(super) fn layout_refused_alone(nonce: &str, repo: &str, why: &str, console: &mut Console) -> u32 {
    stamping::protocol(console, &refused_line(nonce, Refusal::Layout));
    stamping::err(console, &crate::remote::layout_line(repo, &escaped(why)));
    REFUSED_STATUS
}

/// Removes the lock files a git step the box ended can leave where the work folder's lock covers them, before a
/// lay-out's first git step: each tree's `.git\index.lock`, `.git\HEAD.lock` and `.git\config.lock`, the copied index's
/// `{Work}.index.lock`, and in each bare repository the run's own back ref's `refs\gate-back\{key}.lock`. Nothing else
/// in a bare repository is touched, its `packed-refs.lock` and every other ref's lock among them. Every folder on the
/// way, from the work folder, its parent or the bare repository down, is opened as itself and held beneath its
/// parent's handle, so no link or junction put there before or during the sweep leads it elsewhere: a folder on the
/// way that is a link, a junction or missing has none of its locks looked at. Each lock is removed through a handle of
/// its own that shares nothing ([`preflight::removed_lock`]): one another git or the
/// shared bare repository's `gc --auto` holds open is left to it. Else why not, a folder at a lock's name refused.
pub(super) fn swept(laid: &Laid<'_>) -> Result<(), String> {
    let cannot = |path: &Path| {
        let path = path.to_owned();
        move |error: io::Error| format!("cannot open {}: {error}", path.display())
    };
    let work = Path::new(laid.work);
    if let (Some(parent), Some(name)) = (work.parent(), work.file_name().and_then(|name| name.to_str()))
        && let Some(held) = preflight::held_folder_at(parent).map_err(cannot(parent))?
    {
        let lock = format!("{name}.index.lock");
        preflight::removed_lock(&held, &lock, &parent.join(&lock))?;
    }
    for repo in laid.repos() {
        let tree = Path::new(&repo.tree);
        if let Some(git_folder) = held_git_folder(work, tree).map_err(cannot(tree))? {
            for lock in ["index.lock", "HEAD.lock", "config.lock"] {
                preflight::removed_lock(&git_folder, lock, &tree.join(".git").join(lock))?;
            }
        }
        let bare = Path::new(&repo.bare);
        if let Some(gate_back) = held_beneath(bare, &["refs", "gate-back"]).map_err(cannot(bare))? {
            let lock = format!("{}.lock", laid.key);
            preflight::removed_lock(&gate_back, &lock, &bare.join(r"refs\gate-back").join(&lock))?;
        }
    }
    Ok(())
}

/// The `.git` folder of the tree `tree` within the work folder `work`, held with every folder from `work` down to it
/// ([`held_beneath`]); `None` when the tree does not lie in `work`, or one of them is missing or not a folder itself.
fn held_git_folder(work: &Path, tree: &Path) -> io::Result<Option<File>> {
    let Ok(within) = tree.strip_prefix(work) else {
        return Ok(None);
    };
    let mut names: Vec<&str> = Vec::new();
    for part in within.components() {
        match (part, part.as_os_str().to_str()) {
            (std::path::Component::Normal(_), Some(name)) => names.push(name),
            _ => return Ok(None),
        }
    }
    names.push(".git");
    held_beneath(work, &names)
}

/// The folder `names` lead to from the folder `top`, `top` opened by its path and each name beneath the handle of the
/// one before it, all as themselves ([`preflight::held_folder_beneath`]); `None` when one is missing or not a folder
/// itself.
fn held_beneath(top: &Path, names: &[&str]) -> io::Result<Option<File>> {
    let Some(mut held) = preflight::held_folder_at(top)? else {
        return Ok(None);
    };
    for name in names {
        match preflight::held_folder_beneath(&held, name)? {
            Some(next) => held = next,
            None => return Ok(None),
        }
    }
    Ok(Some(held))
}

/// Checks the run's `InputsDigest`, when it has one, against the work folder `held`'s inputs record and the copies it
/// holds, and rewrites the tree's exclude file from it ([`inputs::unmatched`]), once the work folder is laid out and
/// before the checkout: a record missing, unreadable or of another digest, a copy changed or gone, or an exclude file
/// that cannot be written refuses the run `inputs`, its tag and line said under the box's output lock, so the PC runs
/// the command itself; 75. A folder moved aside from the exclude file's name is said, under the lock too.
pub(super) fn inputs_matched(request: &Request<'_>, held: &File, beat: &Beat<'_>, console: &mut Console) -> Result<(), u32> {
    let Some(sent) = request.inputs_digest else {
        return Ok(());
    };
    let why = match inputs::unmatched(inputs::Book::Inputs, request.work, &request.trees(), held, sent) {
        Ok(moved_aside) => {
            if !moved_aside.is_empty() {
                let _held = beat.lock.lock().unwrap_or_else(PoisonError::into_inner);
                for line in moved_aside {
                    stamping::err(console, &line);
                }
            }
            return Ok(());
        }
        Err(why) => why,
    };
    let _held = beat.lock.lock().unwrap_or_else(PoisonError::into_inner);
    stamping::protocol(console, &inputs::refused_line(request.nonce));
    stamping::err(
        console,
        &format!(
            "gate: remote inputs of work folder {} are not the ones sent: {}",
            request.key,
            escaped(&why)
        ),
    );
    Err(REFUSED_STATUS)
}

/// Checks the run's `SentDigest`, when it has one, against the work folder `held`'s sent-build record and the copies
/// it holds, and rewrites each tree's exclude file from both records ([`inputs::unmatched`]), once the work folder is
/// laid out and cleared and its inputs checked: a record missing, unreadable or of another digest, a copy changed or
/// gone, or an exclude file that cannot be written refuses the run `sent`, its tag and line said under the box's
/// output lock, so the PC runs it again without its `--no-build`; 75. On a sibling pair's run every tree's exclude
/// file is rewritten, each in its own `{work}\{tree}`. A folder moved aside from an exclude file's name is said, under
/// the lock too.
pub(super) fn sent_matched(request: &Request<'_>, held: &File, beat: &Beat<'_>, console: &mut Console) -> Result<(), u32> {
    let Some(sent) = request.sent_digest else {
        return Ok(());
    };
    let why = match inputs::unmatched(inputs::Book::SentBuild, request.work, &request.trees(), held, sent) {
        Ok(moved_aside) => {
            if !moved_aside.is_empty() {
                let _held = beat.lock.lock().unwrap_or_else(PoisonError::into_inner);
                for line in moved_aside {
                    stamping::err(console, &line);
                }
            }
            return Ok(());
        }
        Err(why) => why,
    };
    let line = format!(
        "gate: remote build sent to work folder {} is not the one there: {}",
        request.key,
        escaped(&why)
    );
    Err(refused_sent(request, &line, beat, console))
}

/// Refuses the run `sent`: its tag and `line` said under the box's output lock, so no heartbeat lands between them, and
/// the PC runs it again without its `--no-build`; 75.
pub(in crate::boxside) fn refused_sent(request: &Request<'_>, line: &str, beat: &Beat<'_>, console: &mut Console) -> u32 {
    let _held = beat.lock.lock().unwrap_or_else(PoisonError::into_inner);
    stamping::protocol(console, &refused_line(request.nonce, Refusal::Sent));
    stamping::err(console, line);
    REFUSED_STATUS
}
/// Why the work folder could not be laid out for a run ([`WorkGit::lay_out`]).
pub(super) enum NotLaidOut {
    /// A removal or a layout step failed, for this reason: the run is refused `layout`.
    Refused(String),
    /// The interrupted-command clear did not finish, its reason said already on its own line
    /// ([`WorkGit::not_cleared`]): the run is refused `layout`, its layout line saying only [`UNCLEARED`].
    Uncleared,
    /// A git step readying a tree failed.
    Failed(Failed),
}

/// What the layout line of a run refused for a clear that did not finish says, the clear's own line having named the
/// file or the job and the error.
const UNCLEARED: &str = "what an interrupted command left in it could not be cleared";

impl NotLaidOut {
    /// Why the run is refused `layout`, as its layout line says it, [`UNCLEARED`] for a clear that did not finish; else
    /// the failed git step, whose own line and status the run ends on.
    pub(super) fn refusal(self) -> Result<String, Failed> {
        match self {
            NotLaidOut::Refused(why) => Ok(why),
            NotLaidOut::Uncleared => Ok(UNCLEARED.to_owned()),
            NotLaidOut::Failed(failed) => Err(failed),
        }
    }
}

impl From<Unready> for NotLaidOut {
    /// A git step's failure keeps its line and status; any other step's refuses the run `layout`.
    fn from(unready: Unready) -> NotLaidOut {
        match unready {
            Unready::Git(failed) => NotLaidOut::Failed(failed),
            Unready::Folder(why) => NotLaidOut::Refused(why),
        }
    }
}

/// The work folder `work` opened as itself and held, sharing reading and writing but not deletion; else why it could
/// not be: a link, a junction or anything not a folder there is refused, never followed.
pub(super) fn hold_folder(work: &str) -> Result<File, String> {
    let folder = OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(work)
        .map_err(|error| format!("cannot open {work}: {error}"))?;
    let metadata = folder.metadata().map_err(|error| format!("cannot read {work}: {error}"))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(format!("{work} is a link, a junction or not a folder"));
    }
    Ok(folder)
}

/// Removes every child of the work folder `work`, each as itself ([`preflight::remove_entry`]); else why one could not
/// be removed or the folder not listed.
pub(super) fn clear_work(work: &Path) -> Result<(), NotLaidOut> {
    let unlisted = |error: io::Error| NotLaidOut::Refused(format!("cannot list {}: {error}", work.display()));
    for entry in fs::read_dir(work).map_err(unlisted)? {
        removed(&entry.map_err(unlisted)?.path())?;
    }
    Ok(())
}

/// Makes `tree` a folder of its own and its `.git`, when it has one, a folder of its own: a link, a junction or a file
/// at either is removed as itself, never what it leads to, and the tree made again.
pub(super) fn plain_tree(tree: &str) -> Result<(), NotLaidOut> {
    let tree = Path::new(tree);
    if !preflight::is_real_folder(tree) {
        removed(tree)?;
        fs::create_dir(tree).map_err(|error| NotLaidOut::Refused(format!("cannot create {}: {error}", tree.display())))?;
    }
    let git_folder = tree.join(".git");
    if !preflight::is_real_folder(&git_folder) {
        removed(&git_folder)?;
    }
    Ok(())
}

/// Whether the layout record `record` names another layout than `layout`, no record naming a run of one repo's.
pub(super) fn layout_changed(record: &str, layout: &str) -> bool {
    names_another_layout(&tools::read_record(record), layout)
}

/// Removes `path` as itself ([`preflight::remove_entry`]); else why it could not be.
pub(super) fn removed(path: &Path) -> Result<(), NotLaidOut> {
    preflight::remove_entry(path).map_err(|error| NotLaidOut::Refused(format!("cannot remove {}: {error}", path.display())))
}

/// Writes `layout` as the whole of the layout record `record`, as the tools record is written
/// ([`tools::write_record_file`]); else why it could not be.
pub(super) fn write_layout(record: &str, layout: &str) -> Result<(), NotLaidOut> {
    tools::write_record_file(record, layout).map_err(|error| NotLaidOut::Refused(format!("cannot write {record}: {error}")))
}

/// The name the lines of [`take_lock`] give the work folder's lock.
const WORK_LOCK: &str = "work folder lock";

/// Whether a take of a lock ([`take_lock`]) writes its last-write time: the work folder's lock's time is one sign of
/// when the work folder was last used, which the prune reads; a bare repository's lock is left unstamped.
pub(in crate::boxside) enum Stamp {
    /// The lock's last-write time is set to now when it is taken and again when it is let go.
    Use,
    /// The lock's last-write time is left as it was.
    NoUse,
}

/// The work folder's lock, held until dropped; with [`Stamp::Use`], dropping it sets the lock's last-write time to now.
pub(in crate::boxside) struct HeldWorkLock {
    file: File,
    stamp: Stamp,
}

impl Drop for HeldWorkLock {
    fn drop(&mut self) {
        if matches!(self.stamp, Stamp::Use) {
            // A failed stamp here is safe to leave unsaid: the prune reads the work folder's idleness as the newest of
            // the lock's time and the records the run wrote, so the lock keeps the stamp its take wrote.
            drop(self.file.set_modified(SystemTime::now()));
        }
    }
}
/// A lock file, the work folder's or a bare repository's: `path` opened for reading and writing, created when missing,
/// shared with no one, never through a link, and only as a plain disk file. With [`Stamp::Use`], the lock's last-write
/// time is set to now once it is taken, and a stamp that fails is said on `console` and the lock still held. `None`
/// when another process has it open; else the line saying why it could not be opened. Both lines call the lock `name`.
pub(in crate::boxside) fn take_lock(path: &str, name: &str, stamp: Stamp, console: &mut Console) -> Result<Option<HeldWorkLock>, String> {
    let opened = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path);
    let cannot = |error: io::Error| format!("gate: remote could not open the {name} {path}: {error}");
    match opened {
        Ok(lock) => {
            gate_win32::check_plain_file(&lock).map_err(cannot)?;
            if matches!(stamp, Stamp::Use)
                && let Err(error) = lock.set_modified(SystemTime::now())
            {
                stamping::err(console, &format!("gate: remote could not stamp the {name} {path}: {error}"));
            }
            Ok(Some(HeldWorkLock { file: lock, stamp }))
        }
        Err(error) if matches!(error.raw_os_error(), Some(SHARING_VIOLATION | LOCK_VIOLATION)) => Ok(None),
        Err(error) => Err(cannot(error)),
    }
}

/// How long a call waits for the work folder's lock another run holds ([`take_work_lock`]): a killed run's box takes
/// some seconds to see its client gone, end the command and let the folder go.
const WORK_LOCK_WAIT: Duration = Duration::from_secs(60);

/// How often a waiting call opens the work folder's lock again ([`take_work_lock`]).
const WORK_LOCK_POLL: Duration = Duration::from_millis(200);

/// The heartbeat's line of a call that waits for the work folder and so uses no CPU of note.
const WAITING_BEAT: &str = "gate-remote-heartbeat: 0";

/// Why a call does not hold the work folder's lock ([`take_work_lock`]).
pub(in crate::boxside) enum NotTaken {
    /// Another run still held it once the wait was over.
    Busy,
    /// The call's client closed the connection, so the lock was left alone.
    ClientGone,
    /// It could not be opened, as this line says.
    Failed(String),
}

/// Takes the lock `path` of the work folder `key` ([`take_lock`], stamped as used), waiting up to [`WORK_LOCK_WAIT`]
/// while another run holds it; `--test-box-lock-wait-ms` in `seams` replaces that bound, and 0 is one try, which says
/// nothing of a wait. A wait says once that it began and, when it ends in the lock, that the folder was taken; between
/// the two it says a heartbeat every period ([`heartbeat::period`]), so the PC's stall watch does not cut the call.
/// Each try first looks whether the client is still there, so a call nobody waits for never takes the folder.
pub(in crate::boxside) fn take_work_lock(path: &str, key: &str, seams: &BoxSeams, console: &mut Console) -> Result<HeldWorkLock, NotTaken> {
    let bound = seams.lock_wait_ms.map_or(WORK_LOCK_WAIT, Duration::from_millis);
    let mut wait = WorkLockWait {
        path,
        key,
        says: !bound.is_zero(),
        period: heartbeat::period(seams),
        output: OutputLock::default(),
        gone: ClientGone::default(),
        begun: None,
    };
    match preflight::lock_waited(|| wait.turn(console), bound, WORK_LOCK_POLL) {
        Ok(Waited::Held(lock)) => Ok(lock),
        Ok(Waited::RanOut) => Err(NotTaken::Busy),
        Ok(Waited::Ended(why)) => Err(why),
        Err(line) => Err(NotTaken::Failed(line)),
    }
}

/// A call's wait for the work folder's lock ([`take_work_lock`]).
struct WorkLockWait<'a> {
    path: &'a str,
    key: &'a str,
    /// Whether the wait is said: false for a call with one try.
    says: bool,
    /// How often a heartbeat is said.
    period: Duration,
    /// The lock the client probe asks for: no other thread of the call writes while it waits.
    output: OutputLock,
    gone: ClientGone,
    /// When the wait was said and when it last said anything; `None` until the first busy turn.
    begun: Option<Begun>,
}

/// When a wait was said and when its last line was.
struct Begun {
    at: Instant,
    last: Instant,
}

impl WorkLockWait<'_> {
    /// One turn: ended when the client is gone, looked at before the lock is opened; else held, said when the wait was,
    /// or busy ([`WorkLockWait::busy`]).
    fn turn(&mut self, console: &mut Console) -> Result<Turn<HeldWorkLock, NotTaken>, String> {
        heartbeat::probe_stderr(&self.output, &self.gone);
        if self.gone.load(Ordering::SeqCst) {
            return Ok(Turn::Ended(NotTaken::ClientGone));
        }
        let turn = Turn::of(take_lock(self.path, WORK_LOCK, Stamp::Use, console)?);
        match (&turn, &self.begun) {
            (Turn::Held(_), Some(begun)) => stamping::err(console, &work_folder_took_line(self.key, begun.at.elapsed().as_secs())),
            (Turn::Busy, _) if self.says => self.busy(console),
            _ => {}
        }
        Ok(turn)
    }

    /// Says a busy turn: the first that the call waits, a later one a heartbeat, unstamped, once a period has passed
    /// since the last line.
    fn busy(&mut self, console: &mut Console) {
        let now = Instant::now();
        match &mut self.begun {
            None => {
                stamping::err(console, &work_folder_waiting_line(self.key));
                self.begun = Some(Begun { at: now, last: now });
            }
            Some(begun) if now.duration_since(begun.last) >= self.period => {
                stamping::protocol(console, WAITING_BEAT);
                begun.last = now;
            }
            Some(_) => {}
        }
    }
}

/// The work folder and the folder the command runs in, both as full paths: `work` folded, then `sub` below it (the
/// work folder itself for an empty `sub`); `None` when `sub` is rooted (a drive, a drive-relative path or a leading
/// separator), climbs out of `work`, or the work folder cannot be made a full path. Names are compared as .NET's
/// `OrdinalIgnoreCase` compares them, each character's simple uppercase.
pub(super) fn work_and_place(work: &str, sub: &str) -> Option<(PathBuf, PathBuf)> {
    let work = full_path(Path::new(work))?;
    if sub.is_empty() {
        return Some((work.clone(), work));
    }
    let rooted = sub.starts_with(['\\', '/']) || sub.as_bytes().get(1) == Some(&b':');
    if rooted {
        return None;
    }
    let full = full_path(&work.join(sub))?;
    let (work_text, full_text) = (ordinal_upper(&work.to_string_lossy()), ordinal_upper(&full.to_string_lossy()));
    if full_text == work_text {
        Some((work.clone(), work))
    } else if full_text.starts_with(&format!("{work_text}\\")) {
        Some((work, full))
    } else {
        None
    }
}

/// `path` made a full path as Windows reads it, `.` and `..` folded and separators written `\`, without a trailing
/// separator; `None` for a path Windows cannot make full, which no folder inside the work folder is.
pub(in crate::boxside) fn full_path(path: &Path) -> Option<PathBuf> {
    let full = std::path::absolute(path).ok()?;
    let text = full.to_string_lossy();
    let trimmed = text.trim_end_matches('\\');
    // A drive's root keeps its separator.
    Some(if trimmed.ends_with(':') { full } else { PathBuf::from(trimmed) })
}
