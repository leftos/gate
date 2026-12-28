//! `gate-box box preflight`, the first call of every routed run: judges the builder's work root, makes the bare
//! repositories and reads the work folder's records, writing nothing in the folder, then says the version, warm, new
//! work tree and boot lines, the free-space line of the work root's volume and, under its floor's low mark, the line of
//! the age prune it started out of schedule, then the SDK and tool lines, in the order the PC's client reads them.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use gate_args::BoxSeams;
#[cfg(any(test, feature = "test-seams"))]
use gate_args::{PruneStartSeam, SpaceSeam};
use gate_wire::floor::{PRUNE_STAMP, PruneStart, free_line, is_low, recent_start};
use gate_wire::{
    NEW_WORK_TREE, Pair, PairSibling, PathForm, Payload, ROOT_STATUS, WARM_READ_LIMIT, bare_stem, created_line, escaped, layout_text_for,
    names_another_layout, root_unsafe_line, sdks_failure, sdks_line, tool_line, trees, version_line, warm_line, warm_record_hash,
};

use crate::console::Console;
use crate::git::{Failed, GIT_LIMIT, Git, Steps, failed_for, for_repo, said_why};
use crate::lines::{FAILED_STATUS, FolderFlaw, NEEDS_REFUSED, USAGE_STATUS, WORK_ROOT_STEP, folder_failure, login_path_line, root_flaw, work_layout};
use crate::run::repo_name;
use crate::stop::open_folder_line;
use crate::{boot, drain, files, probe, process, prune, slots};

/// Says the free-space line of the work root `root`'s volume ([`free_line`]), and on a volume under its floor's low mark
/// ([`is_low`]) the line of what it did about the age prune ([`prune_started`]). A space that cannot be read says neither
/// and starts nothing, and a `critical` run, which measures, starts no prune beside itself. Nothing here fails the
/// preflight or changes its status.
fn say_free_space(root: &str, critical: bool, seams: &BoxSeams, console: &mut Console) {
    let Some(space) = space_of(root, seams) else {
        return;
    };
    console.out(&free_line(space.free, space.total));
    if !critical && is_low(space.free, space.total) {
        console.out(&prune_started(root, seams).line());
    }
}

/// The space of the work root `root`'s volume ([`prune::space_read`]); `None` when it cannot be read. In a build with
/// the test seams, and in this crate's unit tests, `--test-box-space` gives it, and a preflight without that seam reads
/// none.
fn space_of(root: &str, seams: &BoxSeams) -> Option<prune::Space> {
    #[cfg(any(test, feature = "test-seams"))]
    match seams.space {
        None | Some(SpaceSeam::Unreadable) => return None,
        Some(SpaceSeam::Given { free, total }) => return Some(prune::Space { free, total }),
        Some(SpaceSeam::Real) => {}
    }
    #[cfg(not(any(test, feature = "test-seams")))]
    let _ = seams;
    prune::space_read(Path::new(root)).ok()
}

/// What a preflight on a volume under its low mark does about the age prune of the work root `root`: nothing while the
/// stamp `<root>/prune-started` ([`PRUNE_STAMP`]) was written within [`gate_wire::floor::PRUNE_DEBOUNCE`]; else it
/// writes the stamp and starts the prune ([`prune_spawned`]), never waiting for it, and removes the stamp again when
/// the start fails. The stamp only rate-limits starts; the prune's own lock ([`prune::PRUNE_LOCK`]) keeps a second
/// sweep from running. A stamp that cannot be written keeps no start back, since a volume too full for it needs the
/// prune most.
fn prune_started(root: &str, seams: &BoxSeams) -> PruneStart {
    let stamp = Path::new(root).join(PRUNE_STAMP);
    let written = fs::symlink_metadata(&stamp).and_then(|metadata| metadata.modified()).ok();
    if let Some(seconds) = recent_start(written, SystemTime::now()) {
        return PruneStart::Recent(seconds);
    }
    let _ = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&stamp)
        .and_then(|written| written.set_modified(SystemTime::now()));
    match prune_spawned(root, seams) {
        Ok(()) => PruneStart::Started,
        Err(why) => {
            let _ = fs::remove_file(&stamp);
            PruneStart::Failed(why)
        }
    }
}

/// Starts `<own exe> box prune --root <root>`, the age prune, detached: in a process group of its own, so the ssh
/// session's end does not reach it, its standard streams null, and never waited for. Else why it did not start. In a
/// build with the test seams, and in this crate's unit tests, `--test-box-prune-start` records the start to a file or
/// fails it in place of the real start.
#[expect(
    clippy::disallowed_methods,
    reason = "the spawn lock is the Windows gate's; the detached prune is no program of a run, so no bounded runner owns it"
)]
fn prune_spawned(root: &str, seams: &BoxSeams) -> Result<(), String> {
    #[cfg(any(test, feature = "test-seams"))]
    match &seams.prune_start {
        Some(PruneStartSeam::Record(path)) => {
            return OpenOptions::new()
                .append(true)
                .create(true)
                .open(path)
                .and_then(|mut record| io::Write::write_all(&mut record, b"start\n"))
                .map_err(|error| format!("{} could not be written: {error}", path.display()));
        }
        Some(PruneStartSeam::Fail(message)) => return Err(message.clone()),
        None => {}
    }
    #[cfg(not(any(test, feature = "test-seams")))]
    let _ = seams;
    let exe = std::env::current_exe().map_err(|error| format!("the box's own path cannot be read: {error}"))?;
    let mut command = Command::new(exe);
    command
        .args(["box", "prune", "--root", root])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    // SAFETY: the hook runs in the child between fork and exec and makes one `setpriority(2)` call, which is
    // async-signal-safe, allocates nothing and takes no lock; it always returns `Ok`, so the start goes on whatever the
    // call gives.
    unsafe {
        command.pre_exec(|| {
            background_priority();
            Ok(())
        });
    }
    command
        .spawn()
        .map(drop)
        .map_err(|error| format!("the prune could not be started: {error}"))
}

/// Lowers this process to background priority, as the launchd job runs the scheduled prune: macOS's darwin background
/// band (`PRIO_DARWIN_BG`), which throttles its CPU and disk use. A failure is ignored.
#[cfg(target_os = "macos")]
fn background_priority() {
    // SAFETY: a plain system call on this process (`who` 0), reading and writing no memory.
    let _ = unsafe { libc::setpriority(libc::PRIO_DARWIN_PROCESS, 0, libc::PRIO_DARWIN_BG) };
}

/// Lowers this process to background priority: a nice value of 10. A failure is ignored.
#[cfg(not(target_os = "macos"))]
fn background_priority() {
    // SAFETY: a plain system call on this process (`who` 0), reading and writing no memory.
    let _ = unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 10) };
}

/// Why the work root is not used.
pub(crate) enum Refusal {
    /// A folder could not be made or is not the box user's own: this line, [`FAILED_STATUS`].
    Folder(String),
    /// The root, or a folder of it another account may reach into, is not trusted: the version line, then this
    /// work-root line, [`ROOT_STATUS`].
    Untrusted(String),
}

/// The refusal of a folder of the work root `flaw` says the box does not use, `private` when it is `<root>/work`: the
/// folder's line, or for a folder another account may reach into the work-root line naming its remedy
/// ([`open_folder_line`]).
fn folder_refusal(flaw: FolderFlaw, private: bool) -> Refusal {
    match flaw {
        FolderFlaw::Failed(line) => Refusal::Folder(line),
        FolderFlaw::Open { path, why } => Refusal::Untrusted(open_folder_line(&path, &why, private)),
    }
}

/// Answers the preflight of `payload` through `console`, its drain clock as `seams` set it; the status. Usage errors (a
/// key the payload lacks or that does not fit the work folder, a drain session named wrong) exit [`USAGE_STATUS`]
/// before anything is made; a work root another account may write in is refused after the version line with the
/// work-root line, as the Windows box refuses one. Once the root is trusted and before any record of the work folder is
/// read, the call is admitted by the drain ([`drain::admit`]) or refused after the version line, as the Windows box
/// refuses it, so a refused preflight makes no bare repository. Right after its admission it takes a builder slot,
/// or for a `Critical` payload, a measuring run's, the whole builder ([`slots::taken`]), let go again when a later step
/// fails ([`slots::Release`]). It makes every bare repository, then reads the work
/// folder's records ([`readied`]), before its first line, the version line; it takes no work lock, runs no git in the
/// work folder and writes nothing in or beside it. It says [`NEW_WORK_TREE`] after the warm line when a run of one repo
/// has no plain file at its tree's `.git/HEAD` ([`plain_head`]), when anything is at the interrupted-command record
/// `<work>.command`, when the layout record names another layout than the run's, a pair's first run having none, and
/// when no plain file is at the ran record ([`crate::command::has_run`]), as no command has started in the folder since
/// it was laid out. Its last line is the builder's own slots as a look without the drain lock finds them
/// ([`slots::looked`]), for a root with a count file or a `slots/` folder.
pub fn preflight(payload: &Payload, seams: &BoxSeams, console: &mut Console) -> u8 {
    let checked = folders(payload).and_then(|folders| {
        let (root, parent) = checked_root(folders.work, folders.bare, folders.pair.is_some())?;
        Ok((folders, root, parent))
    });
    let drain_read = drain::session_of(payload, "", "").and_then(|session| Ok((session, payload.no_ticket()?, payload.critical()?)));
    let ((folders, root, parent), (session, no_ticket, critical)) = match checked.and_then(|checked| Ok((checked, drain_read?))) {
        Ok(checked) => checked,
        Err(line) => {
            console.err(&line);
            return USAGE_STATUS;
        }
    };
    // Every repo's bare repository: `Bare`, the main repo's, then on a pair each sibling's beside it.
    let bares = bares(folders.bare, folders.pair.as_ref());
    let trusted = trusted_root(&root, parent).and_then(|()| {
        std::iter::once(folders.work)
            .chain(bares.iter().map(|(bare, _)| *bare))
            .find_map(|folder| files::unusable_folder(Path::new(folder), false))
            .map_or(Ok(()), |flaw| Err(folder_refusal(flaw, false)))
    });
    match trusted {
        Ok(()) => {}
        Err(Refusal::Folder(line)) => {
            console.err(&line);
            return FAILED_STATUS;
        }
        Err(Refusal::Untrusted(line)) => {
            console.out(&version_line());
            console.err(&line);
            return ROOT_STATUS;
        }
    }
    // Held until the preflight returns, so a drain counts it as going.
    let _admitted = match drain::admission_of(drain::admit(Path::new(&root), session.as_ref(), no_ticket, seams, console)) {
        Ok(admitted) => admitted,
        Err(unpassed) => {
            console.out(&version_line());
            return unpassed.said(payload, console);
        }
    };
    // Before anything else is done for the run, so a builder whose own slots are all held, one a measuring run holds, or
    // for a critical run one with work still going, refuses it with nothing made.
    let claimed = match slots::taken(Path::new(&root), session.as_ref(), payload, seams, console) {
        Ok(claimed) => claimed,
        Err(status) => return status,
    };
    // Made only when the session holds a claim, and dropped at every failing end of the preflight, before its
    // admission and so while its session is held: the slot it took is let go as a run's end lets it go. Kept once the
    // preflight passes.
    let slot = claimed.then(|| slots::Release::at_end(Path::new(&root), payload));
    let git = Git::of(&root, parent);
    let readied = match readied(&git, &folders, console) {
        Ok(readied) => readied,
        Err(failed) => {
            failed.lines.iter().for_each(|line| console.err(line));
            return failed.status;
        }
    };
    console.out(&version_line());
    console.out(&warm_line(readied.warm.as_deref()));
    if readied.made || readied.cleared || !readied.ran {
        console.out(NEW_WORK_TREE);
    }
    boot::say(console);
    say_free_space(&root, critical, seams, console);
    say_sdks_and_tools(payload, console);
    // Said last, so every line before it keeps its place.
    slots::look_said(slots::looked(Path::new(&root), seams), console);
    if let Some(slot) = slot {
        slot.kept();
    }
    0
}

/// The paths a preflight reads or makes, from its payload: the bare repository `bare`, the work folder `work` and `pair`
/// for a pair of repos.
struct Folders<'a> {
    bare: &'a str,
    work: &'a str,
    pair: Option<Pair>,
}

/// The payload's [`Folders`], once `Key`, `Lock`, `Index`, `OutputFolder` and `Job` fit the work folder; else the usage
/// line.
fn folders(payload: &Payload) -> Result<Folders<'_>, String> {
    let bare = payload.path("Bare")?;
    let (key, work) = payload.work_folder()?;
    payload.beside_work("Lock", work, "lock")?;
    payload.beside_work("Index", work, "index")?;
    payload.output_folder(work)?;
    payload.job(key)?;
    Ok(Folders {
        bare,
        work,
        pair: payload.pair()?,
    })
}

/// The work root of `work`, `<root>/work/<key>`, and its `<root>/work`, with `bare` at `<root>/<name>.git` unless
/// `paired` (a pair's bare repositories were checked as its layout was read); else the usage line.
pub(crate) fn checked_root<'w>(work: &'w str, bare: &str, paired: bool) -> Result<(String, &'w Path), String> {
    let (root, parent) = work_layout(work)?;
    if !paired && bare_stem(bare, &root, PathForm::Unix).is_none() {
        return Err(format!(
            "gate: box payload Bare must be <root>/<name>.git to lock its root down: {}",
            escaped(bare)
        ));
    }
    Ok((root, parent))
}

/// Makes the work root `root` with mode 0700 when it is missing, judges it ([`trusted_work_root`]), then makes
/// `parent`, its `<root>/work`, with mode 0700 when it is missing, and refuses it unless it is the box user's own plain
/// folder open to no group or other.
fn trusted_root(root: &str, parent: &Path) -> Result<(), Refusal> {
    trusted_work_root(root)?;
    if !files::exists(parent) {
        made_folder(parent, false)?;
    }
    files::unusable_folder(parent, true).map_or(Ok(()), |flaw| Err(folder_refusal(flaw, true)))
}

/// Makes the work root `root`, and the folders above it, with mode 0700 when it is missing, then refuses it unless it
/// is trusted ([`root_flaw`]): the line saying why not.
pub(crate) fn trusted_work_root(root: &str) -> Result<(), Refusal> {
    let path = Path::new(root);
    if !files::exists(path) {
        made_folder(path, true)?;
    }
    let untrusted = |why: &str| Refusal::Untrusted(root_unsafe_line(why, WORK_ROOT_STEP));
    let facts = files::facts(path).map_err(|error| untrusted(&format!("cannot read {root}: {error}")))?;
    match root_flaw(facts, root, &files::user_name(facts.euid)) {
        Some(why) => Err(untrusted(&why)),
        None => Ok(()),
    }
}

/// Makes the folder `path` with mode 0700, and the folders above it when `recursive`.
fn made_folder(path: &Path, recursive: bool) -> Result<(), Refusal> {
    DirBuilder::new()
        .recursive(recursive)
        .mode(0o700)
        .create(path)
        .map_err(|error| Refusal::Folder(folder_failure(&path.display().to_string(), &error.to_string())))
}

/// The work folder's layout record, `<work>.layout`, read as a plain file; `None` when it is missing.
pub(crate) fn layout_record(work: &str) -> io::Result<Option<String>> {
    match files::read_plain(Path::new(&format!("{work}.layout")), files::RECORD_LIMIT) {
        Ok(bytes) => String::from_utf8(bytes)
            .map(Some)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Each bare repository of the run, with the repo's name on a pair run: `bare`, the main repo's, then each sibling's of
/// `pair`.
fn bares<'a>(bare: &'a str, pair: Option<&'a Pair>) -> Vec<(&'a str, Option<&'a str>)> {
    let Some(pair) = pair else {
        return vec![(bare, None)];
    };
    let siblings = pair.siblings().iter().map(|sibling| (sibling.bare(), Some(sibling.name())));
    std::iter::once((bare, Some(pair.leaf()))).chain(siblings).collect()
}

/// The hash the work folder's warm record, `<work>.warm`, names ([`warm_record_hash`]); `None` when the layout record names
/// another layout than the run's (`relaid`), a tree the run's layout holds ([`trees`]) has no plain folder at its
/// `.git`, or the record is missing or not a plain file.
fn warm_state(work: &str, pair: Option<&Pair>, relaid: bool) -> Option<String> {
    let names: Vec<&str> = pair.map_or_default(|pair| pair.siblings().iter().map(PairSibling::name).collect());
    let (main, siblings) = trees(work, pair.map(|pair| (pair.leaf(), names.as_slice())), PathForm::Unix);
    let plain = std::iter::once(&main)
        .chain(&siblings)
        .all(|tree| files::plain_folder(&Path::new(tree).join(".git")));
    if relaid || !plain {
        return None;
    }
    let bytes = files::read_plain(Path::new(&format!("{work}.warm")), WARM_READ_LIMIT).ok()?;
    warm_record_hash(&bytes)
}

/// What [`readied`] found: whether a run of one repo has no tree at the work folder and makes it (`made`), the warm
/// record's hash (`warm`), whether an interrupted command left its record or the layout record names another layout
/// (`cleared`), and whether a command has started in the folder (`ran`).
struct Readied {
    made: bool,
    warm: Option<String>,
    cleared: bool,
    ran: bool,
}

/// Readies every bare repository of `folders` ([`bare_readied_within`]), then reads the work folder's records
/// (`.layout`, `.warm`, `.command`, `.ran`) and whether its tree is there ([`plain_head`]), without the work lock: a run
/// may hold it meanwhile. Nothing is written in the work folder or beside it, and no git runs in it: `inputs` and the
/// run lay the tree out under the work lock, sweeping a stale lock file and making a half-made `.git` again. What was
/// found.
fn readied(git: &Git<'_>, folders: &Folders<'_>, console: &mut Console) -> Result<Readied, Failed> {
    for (bare, name) in bares(folders.bare, folders.pair.as_ref()) {
        bare_readied_within(git, bare, name, console, BARE_LOCK_WAIT)?;
    }
    let relaid = names_another_layout(&layout_record(folders.work), &layout_text_for(folders.pair.as_ref()));
    let warm = warm_state(folders.work, folders.pair.as_ref(), relaid);
    let interrupted = files::exists(Path::new(&format!("{}.command", folders.work)));
    let cleared = interrupted || relaid;
    // Only a command started in the folder makes it warm: a tree laid out by an `inputs` call whose run never came is new.
    let ran = crate::command::has_run(folders.work);
    // A pair's missing trees do not count: its layout record says whether it was laid out.
    let made = folders.pair.is_none() && !plain_head(folders.work);
    Ok(Readied { made, warm, cleared, ran })
}

/// Whether a plain file is at `<work>/.git/HEAD`, looked at as itself and never followed.
fn plain_head(work: &str) -> bool {
    fs::symlink_metadata(Path::new(work).join(".git").join("HEAD")).is_ok_and(|metadata| metadata.is_file())
}

/// What [`bare_made_within`] found or did of a bare repository.
#[derive(Debug)]
enum Readying {
    /// It made it, with git's own clean-up off.
    Made,
    /// It was whole, or whole once its lock was taken.
    Whole,
    /// It was whole once the wait for its lock ran out, another process still holding it.
    StillLocked,
}

/// Makes the bare repository `bare` when missing or half-made ([`bare_made_within`]) and turns git's own clean-up off in
/// one already there ([`auto_gc_turned_off`]), waiting at most `wait` for its lock in all; why that could not be turned
/// off is said on one line and fails nothing.
fn bare_readied_within(git: &Git<'_>, bare: &str, name: Option<&str>, console: &mut Console, wait: Duration) -> Result<(), Failed> {
    let left = match bare_made_within(git, bare, name, console, wait)? {
        Readying::Made => return Ok(()),
        Readying::Whole => wait,
        Readying::StillLocked => Duration::ZERO,
    };
    auto_gc_said(&auto_gc_turned_off(git, bare, left), bare, console);
    Ok(())
}

/// Makes the bare repository `bare` when it is missing or lacks what `git init --bare` makes ([`is_whole_bare`]), as
/// one an `init` cut short leaves, said as created; its step and its failure name the repo on a pair run ([`for_repo`],
/// [`failed_for`]). The repair runs under the bare's own lock, `{bare}.lock` ([`files::take_lock`], never deleted),
/// since every key of the repo shares the bare: one another preflight holds is waited for, tried again every
/// [`BARE_LOCK_POLL`] for at most `wait`, and the bare is looked at again once it is taken. Under it, one made has
/// git's own clean-up turned off ([`auto_gc_off_written`]). When the wait for the lock runs out, a bare whole by then is
/// gone on with, and one still not whole is a failure. Else what it found or did.
fn bare_made_within(git: &Git<'_>, bare: &str, name: Option<&str>, console: &mut Console, wait: Duration) -> Result<Readying, Failed> {
    if is_whole_bare(Path::new(bare)) {
        return Ok(Readying::Whole);
    }
    let Some(_held) = wait_for_bare_lock(bare, wait)? else {
        if is_whole_bare(Path::new(bare)) {
            return Ok(Readying::StillLocked);
        }
        let spelled = format!(
            "gate: remote {} is being made by another preflight and was not whole within {} s",
            escaped(bare),
            wait.as_secs()
        );
        return Err(Failed::line(spelled));
    };
    // The preflight that held the lock may have made it.
    if is_whole_bare(Path::new(bare)) {
        return Ok(Readying::Whole);
    }
    unlock_half_made_bare(bare, name)?;
    let step = "git init --bare";
    git.step(&for_repo(step, name), &["init", "--bare", "-q", bare])
        .map(drop)
        .map_err(|failed| failed_for(failed, step, name))?;
    console.out(&created_line(bare));
    // Git's own init sets nothing of it, so it is written without a read, under the lock already held.
    auto_gc_said(&auto_gc_off_written(git, bare), bare, console);
    Ok(Readying::Made)
}

/// Says on one line why git's own clean-up could not be turned off in the bare repository `bare`, when `set` failed.
fn auto_gc_said(set: &Result<(), String>, bare: &str, console: &mut Console) {
    if let Err(why) = set {
        console.err(&auto_gc_stays_line(bare, why));
    }
}

/// The line saying the bare repository `bare` keeps git's own clean-up, for `why`.
fn auto_gc_stays_line(bare: &str, why: &str) -> String {
    format!(
        "gate: remote bare {}: cannot turn off git's own clean-up: {}",
        escaped(repo_name(bare)),
        escaped(why)
    )
}

/// Sets `receive.autogc` to false in the bare repository `bare`'s own config, so no push there, the PC's or a run's
/// back push, starts a gc, which could outlive the push; the age prune collects the bare repositories instead, by a
/// `gc --auto` that goes by `gc.auto`, which stays as it is. A bare that holds it already is only read; else it is
/// written under the bare's lock ([`wait_for_bare_lock`]), read again once that is taken or the wait for it ran
/// out. Else why it could not be set.
fn auto_gc_turned_off(git: &Git<'_>, bare: &str, wait: Duration) -> Result<(), String> {
    if auto_gc_is_off(git, bare)? {
        return Ok(());
    }
    let taken = wait_for_bare_lock(bare, wait).map_err(|failed| {
        let line = failed.lines.join(" ");
        line.strip_prefix("gate: remote ").unwrap_or(&line).to_owned()
    })?;
    // The preflight that held the lock, or still holds it, may have set it.
    if auto_gc_is_off(git, bare)? {
        return Ok(());
    }
    let Some(_held) = taken else {
        return Err("another preflight holds its lock".to_owned());
    };
    auto_gc_off_written(git, bare)
}

/// Writes `receive.autogc` false into the bare repository `bare`'s own config, its lock held by the caller; else why git
/// could not.
fn auto_gc_off_written(git: &Git<'_>, bare: &str) -> Result<(), String> {
    let git_dir = format!("--git-dir={bare}");
    let args = [git_dir.as_str(), "config", "--local", "--replace-all", "receive.autogc", "false"];
    let ran = git.run_within(&args, GIT_LIMIT)?;
    if ran.status.success() { Ok(()) } else { Err(said_why(&ran)) }
}

/// Whether the bare repository `bare`'s own config has `receive.autogc` false; a value git cannot read as a truth value
/// is not. Else why git did not run to its exit.
fn auto_gc_is_off(git: &Git<'_>, bare: &str) -> Result<bool, String> {
    let git_dir = format!("--git-dir={bare}");
    let args = [git_dir.as_str(), "config", "--local", "--type=bool", "--get", "receive.autogc"];
    let ran = git.run_within(&args, GIT_LIMIT)?;
    Ok(ran.status.success() && ran.stdout.trim_ascii() == b"false")
}

/// How often a preflight tries a bare repository's lock again while another process holds it ([`wait_for_bare_lock`]).
const BARE_LOCK_POLL: Duration = Duration::from_millis(100);

/// How long a preflight waits for a bare repository's lock another preflight holds ([`wait_for_bare_lock`]): a preflight
/// git step's bound, [`GIT_LIMIT`], and a margin, so a holder whose init takes nearly its whole bound still lets the
/// waiter find the bare whole.
const BARE_LOCK_WAIT: Duration = GIT_LIMIT.saturating_add(Duration::from_secs(30));

/// Takes the bare repository `bare`'s lock `{bare}.lock` ([`files::take_lock`]), trying again every [`BARE_LOCK_POLL`]
/// while another process holds it, for at most `wait`: the held lock, or `None` when the wait ran out. The lock file is
/// never deleted, so a lock held at a reboot is free again. Else the failure of a lock file that could not be opened.
fn wait_for_bare_lock(bare: &str, wait: Duration) -> Result<Option<files::HeldLock>, Failed> {
    let lock = format!("{bare}.lock");
    let deadline = Instant::now() + wait;
    loop {
        match files::take_lock(Path::new(&lock)) {
            Ok(files::Locked::Held(held)) => return Ok(Some(held)),
            Ok(files::Locked::Busy) => bare_lock_busy_seen(),
            Err(error) => {
                return Err(Failed::line(format!(
                    "gate: remote could not open the bare lock {}: {}",
                    escaped(&lock),
                    escaped(&error.to_string())
                )));
            }
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        thread::sleep(BARE_LOCK_POLL);
    }
}

// A hook a test sets on its thread to be called once when a preflight finds a bare repository's lock held by another
// process ([`wait_for_bare_lock`]), so the test can make the bare whole and let the lock go.
#[cfg(test)]
thread_local! {
    static BARE_LOCK_BUSY: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

/// Sets `hook` to be called once on this thread the next time a preflight finds a bare repository's lock held.
#[cfg(test)]
fn when_bare_lock_busy(hook: impl FnOnce() + 'static) {
    BARE_LOCK_BUSY.with(|cell| *cell.borrow_mut() = Some(Box::new(hook)));
}

/// Calls the hook a test set on this thread when a bare repository's lock is found held, once.
#[cfg(test)]
fn bare_lock_busy_seen() {
    BARE_LOCK_BUSY.with(|cell| {
        if let Some(hook) = cell.borrow_mut().take() {
            hook();
        }
    });
}

/// Nothing in a box build: only a test sets the hook.
#[cfg(not(test))]
fn bare_lock_busy_seen() {}

/// Removes the plain file `path` when there is one, so an `init` cut short does not fail on its lock file; a missing
/// file, a link or a folder at the name is left for git's own failure to report. Else why it could not be removed.
fn half_made_lock_removed(path: &Path) -> io::Result<()> {
    let plain = fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file());
    match plain.then(|| fs::remove_file(path)) {
        None => Ok(()),
        Some(Err(error)) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Some(other) => other,
    }
}

/// Removes the `HEAD.lock` and `config.lock` an `init` cut short can leave in the root of the bare repository `bare`
/// that is not whole ([`is_whole_bare`]), so the `init` that makes it again does not fail on them: a missing one is
/// fine and a link or folder at one is left for git's own failure. Else the failure, naming the repo `name` on a pair
/// run as the step's other failures do ([`failed_for`]).
fn unlock_half_made_bare(bare: &str, name: Option<&str>) -> Result<(), Failed> {
    let step = "git init --bare";
    for lock in ["HEAD.lock", "config.lock"] {
        let path = Path::new(bare).join(lock);
        if let Err(error) = half_made_lock_removed(&path) {
            let why = format!(
                "could not remove {}: {}",
                escaped(&path.display().to_string()),
                escaped(&error.to_string())
            );
            let line = format!("gate: remote {} failed: {why}", for_repo(step, name));
            return Err(failed_for(Failed::line(line), step, name));
        }
    }
    Ok(())
}

/// Whether the bare repository `bare` is whole: a plain file `HEAD` and folders `objects` and `refs`, each looked at as
/// itself, never through a link. `git init --bare` over a whole bare changes nothing in it.
fn is_whole_bare(bare: &Path) -> bool {
    let plain_file = |name: &str| fs::symlink_metadata(bare.join(name)).is_ok_and(|metadata| metadata.is_file());
    plain_file("HEAD") && files::plain_folder(&bare.join("objects")) && files::plain_folder(&bare.join("refs"))
}

/// Says the SDK line and one line for each tool the payload's `Needs` names, in its order, the SDK list and the probes
/// read at the same time along the login shell's `PATH` ([`process::login_shell`]), or the box's own `PATH`, said so,
/// when that cannot be read; Godot and Blender are looked for under the login shell's `GATE_GODOT_ROOT` and
/// `GATE_BLENDER_ROOT`, and are missing when the login shell cannot be read.
fn say_sdks_and_tools(payload: &Payload, console: &mut Console) {
    let (path, godot_root, blender_root) = match process::login_shell() {
        Ok(login) => (Some(login.path), login.godot_root, login.blender_root),
        Err(why) => {
            console.err(&login_path_line(&why));
            (None, None, None)
        }
    };
    let names: Vec<String> = if let Ok(needs) = payload.pairs("Needs") {
        needs.into_iter().map(|(name, _)| name).collect()
    } else {
        console.err(NEEDS_REFUSED);
        Vec::new()
    };
    let (sdks, tools) = thread::scope(|scope| {
        let sdks = scope.spawn(|| probe::sdks(path.as_deref()));
        let roots = probe::Roots {
            godot: godot_root.as_deref(),
            blender: blender_root.as_deref(),
        };
        let tools = probe::probe_all(&names, path.as_deref(), roots);
        (sdks.join().unwrap_or_else(|_| Err("the SDK read failed".to_owned())), tools)
    });
    match sdks {
        Ok(list) => console.out(&sdks_line(&list)),
        Err(message) => console.err(&sdks_failure(&message)),
    }
    for (name, probed) in names.iter().zip(&tools) {
        console.out(&tool_line(name, probed));
    }
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test whose temp folder or payload cannot be made must fail loudly")]
mod tests {
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use gate_wire::slots::{BOX_SLOTS_LINE, BoxSlots, Claim, HoldClaim};
    use gate_wire::{PathForm, Payload, root_unsafe_line};
    use serde_json::{Value, json};

    use super::{bare_made_within, bare_readied_within, half_made_lock_removed, is_whole_bare, preflight, when_bare_lock_busy};
    use crate::console::Console;
    use crate::files::{HeldLock, Locked, effective_uid, held_for_test, take_lock, user_name};
    use crate::git::Git;
    use crate::lines::WORK_ROOT_STEP;
    use crate::run;
    use gate_wire::{NEW_WORK_TREE, created_line, escaped, version_line, warm_line};

    const KEY: &str = "repo-0123abcd";
    const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    /// Makes the folder `path` and each missing one above it with mode 0700, as the box makes a root and its
    /// `<root>/work`, whatever the umask.
    fn private_folders(path: &str) {
        std::os::unix::fs::DirBuilderExt::mode(fs::DirBuilder::new().recursive(true), 0o700)
            .create(path)
            .expect("the private folders are made");
    }

    /// A temp folder of the case `name`, private to this process, removed when the case ends.
    struct Case {
        base: PathBuf,
        /// The work root's name in [`Case::base`].
        leaf: &'static str,
    }

    impl Case {
        fn new(name: &str) -> Case {
            Case::rooted(name, "gate-remote")
        }

        /// A case whose work root is named `leaf`.
        fn rooted(name: &str, leaf: &'static str) -> Case {
            let base = std::env::temp_dir().join(format!("gate-box-unix-{}-{name}", std::process::id()));
            if base.exists() {
                fs::remove_dir_all(&base).expect("a stale case folder is removed");
            }
            fs::create_dir_all(&base).expect("the case folder is made");
            Case { base, leaf }
        }

        fn root(&self) -> String {
            self.base.join(self.leaf).to_str().expect("the temp folder is UTF-8").to_owned()
        }

        fn work(&self) -> String {
            format!("{}/work/{KEY}", self.root())
        }

        fn bare(&self) -> String {
            format!("{}/repo.git", self.root())
        }

        /// The preflight payload of this case's work folder, with `extra` keys set over it.
        fn payload(&self, extra: &Value) -> Payload {
            let (root, work) = (self.root(), self.work());
            let mut json = json!({
                "Key": KEY,
                "Bare": self.bare(),
                "Work": work,
                "Lock": format!("{work}.lock"),
                "Index": format!("{work}.index"),
                "OutputFolder": format!("{root}/outputs"),
                "Job": format!("gate-remote-{KEY}-0123456789ab"),
            });
            if let (Some(object), Some(extra)) = (json.as_object_mut(), extra.as_object()) {
                object.extend(extra.clone());
            }
            Payload::decode(&STANDARD.encode(json.to_string()), PathForm::Unix).expect("the payload decodes")
        }
    }

    impl Case {
        /// Lays the tree of a run of one repo out in the work folder, as `inputs` and a run do.
        fn laid_out(&self) {
            let (root, work, bare) = (self.root(), self.work(), self.bare());
            let parent = format!("{root}/work");
            private_folders(&parent);
            let (main, siblings) = run::layout_repos(&work, &bare, None, ("", None), std::iter::repeat(("", None)));
            let laying = run::Laying {
                work: &work,
                parent: Path::new(&parent),
                key: KEY,
                main: &main,
                siblings: &siblings,
            };
            let git = Git::of(&root, Path::new(&parent));
            let laid = run::layout_checked(&laying).and_then(|checked| run::trees_laid_out(&laying, &git, &checked));
            assert!(laid.is_ok(), "the tree is laid out");
        }
    }

    impl Drop for Case {
        fn drop(&mut self) {
            // Best effort: a folder left behind is in the temp folder and named for this process.
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    /// Runs the preflight of `payload`; its status and console.
    fn preflighted(payload: &Payload) -> (u8, Console) {
        let mut console = Console::captured();
        let status = preflight(payload, &gate_args::BoxSeams::default(), &mut console);
        (status, console)
    }

    /// Runs the preflight of `payload` with the box seams `seams`; its status and console.
    fn preflighted_with(payload: &Payload, seams: &gate_args::BoxSeams) -> (u8, Console) {
        let mut console = Console::captured();
        let status = preflight(payload, seams, &mut console);
        (status, console)
    }

    /// A volume's size the free-space cases give, whose floor's low mark is 200 GiB.
    const SPACE_TOTAL: u64 = 1000 << 30;

    /// The seams of a volume with `free` bytes free of [`SPACE_TOTAL`] and a prune start `start`.
    fn space_seams(space: gate_args::SpaceSeam, start: gate_args::PruneStartSeam) -> gate_args::BoxSeams {
        gate_args::BoxSeams {
            space: Some(space),
            prune_start: Some(start),
            ..gate_args::BoxSeams::default()
        }
    }

    /// `free` bytes free of [`SPACE_TOTAL`].
    fn given(free: u64) -> gate_args::SpaceSeam {
        gate_args::SpaceSeam::Given { free, total: SPACE_TOTAL }
    }

    /// The line after a passed preflight's boot line, and the one after that.
    fn after_boot(out: &[String]) -> (Option<&str>, Option<&str>) {
        let boot = out
            .iter()
            .position(|line| line.starts_with("gate: remote boot "))
            .expect("a passed preflight says its boot line");
        (out.get(boot + 1).map(String::as_str), out.get(boot + 2).map(String::as_str))
    }

    #[test]
    fn over_the_low_mark_the_preflight_says_the_free_line_and_starts_no_prune() {
        let case = Case::new("free-over");
        let record = case.base.join("start.record");
        let seams = space_seams(given(300 << 30), gate_args::PruneStartSeam::Record(record.clone()));

        let (status, console) = preflighted_with(&case.payload(&json!({})), &seams);

        assert_eq!(status, 0, "{:?}", console.err);
        let (free, next) = after_boot(&console.out);
        assert_eq!(free, Some(format!("gate: remote free {} {SPACE_TOTAL}", 300u64 << 30).as_str()));
        assert!(next.is_none_or(|line| !line.starts_with("gate: remote prune")), "{:?}", console.out);
        assert!(!record.exists(), "nothing is started over the low mark");
        assert!(!Path::new(&case.root()).join("prune-started").exists(), "no stamp is written");
    }

    #[test]
    fn under_the_low_mark_the_preflight_starts_the_prune_once_and_a_fresh_stamp_starts_none() {
        let case = Case::new("free-under");
        let record = case.base.join("start.record");
        let seams = space_seams(given(50 << 30), gate_args::PruneStartSeam::Record(record.clone()));
        let payload = case.payload(&json!({}));

        let (status, console) = preflighted_with(&payload, &seams);

        assert_eq!(status, 0, "{:?}", console.err);
        assert_eq!(
            after_boot(&console.out),
            (
                Some(format!("gate: remote free {} {SPACE_TOTAL}", 50u64 << 30).as_str()),
                Some("gate: remote prune started")
            )
        );
        assert!(Path::new(&case.root()).join("prune-started").is_file(), "the stamp is written");
        assert_eq!(fs::read_to_string(&record).expect("the start is recorded"), "start\n");

        let (status, console) = preflighted_with(&payload, &seams);

        assert_eq!(status, 0, "{:?}", console.err);
        let ago = after_boot(&console.out).1.expect("a prune line follows the free line");
        let seconds = ago
            .strip_prefix("gate: remote prune started ")
            .and_then(|rest| rest.strip_suffix(" s ago"))
            .and_then(|seconds| seconds.parse::<u64>().ok());
        assert!(seconds.is_some(), "{ago}");
        assert_eq!(
            fs::read_to_string(&record).expect("the start is recorded"),
            "start\n",
            "a fresh stamp starts none"
        );
    }

    #[test]
    fn a_failed_prune_start_removes_the_stamp_and_says_not_started() {
        let case = Case::new("free-failed");
        let seams = space_seams(given(50 << 30), gate_args::PruneStartSeam::Fail("no prune here".to_owned()));

        let (status, console) = preflighted_with(&case.payload(&json!({})), &seams);

        assert_eq!(status, 0, "{:?}", console.err);
        assert_eq!(after_boot(&console.out).1, Some("gate: remote prune not started: no prune here"));
        assert!(!Path::new(&case.root()).join("prune-started").exists(), "the stamp is removed");
    }

    #[test]
    fn an_unreadable_free_space_says_neither_line_and_starts_nothing() {
        let case = Case::new("free-unreadable");
        let record = case.base.join("start.record");
        let seams = space_seams(gate_args::SpaceSeam::Unreadable, gate_args::PruneStartSeam::Record(record.clone()));

        let (status, console) = preflighted_with(&case.payload(&json!({})), &seams);

        assert_eq!(status, 0, "{:?}", console.err);
        let said = console
            .out
            .iter()
            .any(|line| line.starts_with("gate: remote free ") || line.starts_with("gate: remote prune"));
        assert!(!said, "{:?}", console.out);
        assert!(!record.exists(), "nothing is started");
    }

    #[test]
    fn a_real_free_space_read_says_the_volume_s_free_line() {
        let case = Case::new("free-real");
        let seams = space_seams(
            gate_args::SpaceSeam::Real,
            gate_args::PruneStartSeam::Record(case.base.join("start.record")),
        );

        let (status, console) = preflighted_with(&case.payload(&json!({})), &seams);

        assert_eq!(status, 0, "{:?}", console.err);
        let counts = after_boot(&console.out)
            .0
            .and_then(|line| line.strip_prefix("gate: remote free "))
            .and_then(|counts| counts.split_once(' '))
            .and_then(|(free, total)| Some((free.parse::<u64>().ok()?, total.parse::<u64>().ok()?)));
        let (free, total) = counts.expect("the line after the boot line is the free line");
        assert!(total > 0 && free <= total, "{free} of {total}");
    }

    /// Checks `lines`, what follows the boot line, are at most one sdks line, then exactly `tools`.
    fn assert_sdks_then_tools(lines: &[String], tools: &[&str]) {
        let split = lines.len().saturating_sub(tools.len());
        assert_eq!(&lines[split..], tools, "{lines:?}");
        assert!(split <= 1, "{lines:?}");
        assert!(lines[..split].iter().all(|line| line.starts_with("gate: remote sdks ")), "{lines:?}");
    }

    #[test]
    fn a_first_preflight_makes_the_bare_and_says_its_lines_in_order() {
        let case = Case::new("first");
        let payload = case.payload(&json!({ "Needs": { "unreal": "", "bogus": "1.0" } }));
        let (status, console) = preflighted(&payload);
        assert_eq!(status, 0, "{:?}", console.err);
        let out = &console.out;
        assert_eq!(
            out[..4],
            [created_line(&case.bare()), version_line(), warm_line(None), NEW_WORK_TREE.to_owned()],
            "{out:?}"
        );
        assert!(out[4].starts_with("gate: remote boot "), "{out:?}");
        assert_sdks_then_tools(
            &out[5..],
            &["gate: remote tool unreal missing", "gate: remote tool bogus skipped: unknown tool"],
        );

        assert!(PathBuf::from(case.bare()).join("HEAD").is_file(), "the bare repository is made");
        let root_mode = fs::metadata(case.root()).expect("the root is made").mode();
        assert_eq!(root_mode & 0o077, 0, "the root is the box user's alone: {root_mode:o}");
    }

    #[test]
    fn a_preflight_makes_no_work_lock_and_no_tree() {
        let case = Case::new("no-tree");

        let (status, console) = preflighted(&case.payload(&json!({})));

        assert_eq!(status, 0, "{:?}", console.err);
        assert!(Path::new(&case.bare()).join("HEAD").is_file(), "the bare repository is made");
        assert!(!Path::new(&case.work()).exists(), "nothing is made at the work folder");
        assert!(!Path::new(&format!("{}.lock", case.work())).exists(), "no work lock is made");
    }

    #[test]
    fn a_preflight_beside_a_stale_config_lock_passes_and_leaves_it_and_the_config_alone() {
        let case = Case::new("stale-config-lock");
        case.laid_out();
        ran_written(&case);
        git_in_case(&["-C", &case.work(), "remote", "set-url", "origin", "/elsewhere.git"]);
        let config = format!("{}/.git/config", case.work());
        let before = fs::read(&config).expect("the tree's config is read");
        let config_lock = format!("{config}.lock");
        fs::write(&config_lock, "half").expect("a lock file takes the config's lock name");

        let (status, console) = preflighted(&case.payload(&json!({})));

        assert_eq!(status, 0, "{:?}", console.err);
        assert!(console.out.iter().all(|line| line != NEW_WORK_TREE), "{:?}", console.out);
        assert_eq!(fs::read(&config_lock).expect("the lock file is read"), b"half");
        assert_eq!(
            fs::read(&config).expect("the tree's config is read again"),
            before,
            "the config is unchanged"
        );
    }

    #[test]
    fn a_tree_whose_git_names_another_repository_s_folders_is_left_alone_for_the_run() {
        let case = Case::new("commondir");
        let payload = case.payload(&json!({}));
        case.laid_out();
        let commondir = format!("{}/.git/commondir", case.work());
        fs::write(&commondir, "../elsewhere\n").expect("the commondir file is written");
        let alternates = format!("{}/.git/objects/info/alternates", case.work());
        fs::remove_file(&alternates).expect("the alternates file is removed");

        let (status, console) = preflighted(&payload);

        assert_eq!(status, 0, "{:?}", console.err);
        assert!(!Path::new(&alternates).exists(), "the tree is not readied");
        assert_eq!(fs::read(&commondir).expect("the file is read"), b"../elsewhere\n");
    }

    /// Writes `case`'s ran record, as a command started in its work folder does.
    fn ran_written(case: &Case) {
        fs::write(crate::command::ran_record(&case.work()), "2026-01-01T00:00:00.0000000Z").expect("the ran record is written");
    }

    #[test]
    fn a_tree_laid_out_with_no_run_since_still_says_new_work_tree() {
        let case = Case::new("new-until-a-run");
        let payload = case.payload(&json!({}));
        let (status, first) = preflighted(&payload);
        assert_eq!(status, 0, "{:?}", first.err);
        assert_eq!(first.out[3], NEW_WORK_TREE, "{:?}", first.out);
        case.laid_out();

        let (status, second) = preflighted(&payload);

        assert_eq!(status, 0, "{:?}", second.err);
        assert_eq!(
            second.out[..3],
            [version_line(), warm_line(None), NEW_WORK_TREE.to_owned()],
            "{:?}",
            second.out
        );
    }

    #[test]
    fn a_missing_tree_with_a_stale_ran_record_says_new_and_still_does_once_remade() {
        let case = Case::new("remade-stale-ran");
        let payload = case.payload(&json!({}));
        assert_eq!(preflighted(&payload).0, 0);
        case.laid_out();
        ran_written(&case);
        fs::remove_dir_all(Path::new(&case.work()).join(".git")).expect("the tree's .git is removed");

        let (status, console) = preflighted(&payload);
        assert_eq!(status, 0, "{:?}", console.err);
        assert_eq!(console.out[2], NEW_WORK_TREE, "the tree is gone: {:?}", console.out);

        case.laid_out();
        let (status, console) = preflighted(&payload);
        assert_eq!(status, 0, "{:?}", console.err);
        assert_eq!(
            console.out[2], NEW_WORK_TREE,
            "no command has started in the remade tree: {:?}",
            console.out
        );
    }

    #[test]
    fn a_single_payload_against_a_pair_recorded_folder_gets_the_cold_raise() {
        let case = Case::new("single-on-pair");
        let payload = case.payload(&json!({}));
        assert_eq!(preflighted(&payload).0, 0);
        case.laid_out();
        ran_written(&case);
        case.layout_written("pair repo lib");

        let (status, console) = preflighted(&payload);

        assert_eq!(status, 0, "{:?}", console.err);
        assert_eq!(
            console.out[2], NEW_WORK_TREE,
            "a run of one repo clears a pair's folder: {:?}",
            console.out
        );
    }

    #[test]
    fn a_preflight_of_a_tree_that_has_run_is_not_new_and_reads_the_warm_record() {
        let case = Case::new("again");
        let payload = case.payload(&json!({}));
        assert_eq!(preflighted(&payload).0, 0);
        case.laid_out();
        ran_written(&case);
        let (status, console) = preflighted(&payload);
        assert_eq!(status, 0, "{:?}", console.err);
        assert_eq!(console.out[..2], [version_line(), warm_line(None)], "no created, {:?}", console.out);
        assert!(console.out[2].starts_with("gate: remote boot "), "no new work tree: {:?}", console.out);
        assert_sdks_then_tools(&console.out[3..], &[]);

        fs::write(format!("{}.warm", case.work()), HASH).expect("the warm record is written");
        let (_, console) = preflighted(&payload);
        assert_eq!(console.out[1], warm_line(Some(HASH)));

        fs::write(format!("{}.warm", case.work()), format!("{HASH}\n")).expect("the warm record is written");
        let (_, console) = preflighted(&payload);
        assert_eq!(console.out[1], warm_line(None), "a line end is not a hash's, as on the Windows box");
    }

    #[test]
    fn a_preflight_whose_work_lock_is_held_and_whose_tree_is_missing_says_new_and_makes_nothing() {
        let case = Case::new("held-no-tree");
        private_folders(&format!("{}/work", case.root()));
        ran_written(&case);
        let lock = format!("{}.lock", case.work());
        let _held = held_for_test(Path::new(&lock));

        let (status, console) = preflighted(&case.payload(&json!({})));

        assert_eq!(status, 0, "{:?}", console.err);
        assert!(console.out.iter().any(|line| line == NEW_WORK_TREE), "{:?}", console.out);
        assert!(!Path::new(&case.work()).exists(), "nothing is made at the work folder");
        assert!(Path::new(&case.bare()).join("HEAD").is_file(), "the bare repository is made");
    }

    #[test]
    fn a_preflight_whose_work_lock_is_held_and_whose_tree_has_run_is_not_new() {
        let case = Case::new("held-ran");
        case.laid_out();
        ran_written(&case);
        let lock = format!("{}.lock", case.work());
        let _held = held_for_test(Path::new(&lock));

        let (status, console) = preflighted(&case.payload(&json!({})));

        assert_eq!(status, 0, "{:?}", console.err);
        assert!(
            console.out.iter().all(|line| line != NEW_WORK_TREE),
            "a tree with a plain .git/HEAD and a ran record is not new: {:?}",
            console.out
        );
    }

    #[test]
    fn a_folder_at_the_work_lock_s_name_passes_with_no_line_about_the_lock() {
        let case = Case::new("lock-folder");
        private_folders(&format!("{}/work", case.root()));
        let lock = format!("{}.lock", case.work());
        fs::create_dir(&lock).expect("a folder takes the lock's name");

        let (status, console) = preflighted(&case.payload(&json!({})));

        assert_eq!(status, 0, "{:?}", console.err);
        assert!(console.err.iter().all(|line| !line.contains(&lock)), "{:?}", console.err);
        assert!(Path::new(&lock).is_dir(), "the folder is left to the run");
        assert!(!Path::new(&case.work()).exists(), "nothing is made at the work folder");
    }

    #[test]
    fn a_pair_preflight_whose_work_lock_is_held_still_makes_its_bares() {
        let case = Case::new("held-pair");
        private_folders(&format!("{}/work", case.root()));
        let lock = format!("{}.lock", case.work());
        let _held = held_for_test(Path::new(&lock));

        let (status, console) = preflighted(&case.payload(&pair()));

        assert_eq!(status, 0, "{:?}", console.err);
        for bare in [case.bare(), case.lib_bare()] {
            assert!(Path::new(&bare).join("HEAD").is_file(), "{bare} is made");
        }
        assert!(!Path::new(&case.work()).exists(), "no tree is made while the lock is held");
    }

    /// Readies `case`'s root and its `slots/` at mode 0700 with a count file of `count` slots and a hold's claim in slot
    /// 0, its lock held by the returned open as a live hold holds it.
    fn held_by_a_hold(case: &Case, count: u32) -> HeldLock {
        let slots = format!("{}/slots", case.root());
        private_folders(&slots);
        fs::write(format!("{}/slots.json", case.root()), json!({ "v": 1, "slots": count }).to_string()).expect("the count file is written");
        let hold = Claim::Hold(HoldClaim {
            holder: "github-actions repo ci/test run 7".to_owned(),
            ceiling: 600,
            pid: 42,
            started: "2026-10-27T10:00:00Z".to_owned(),
        });
        fs::write(format!("{slots}/0.json"), hold.text()).expect("the hold's claim is written");
        match take_lock(Path::new(&format!("{slots}/0.lock"))).expect("the hold's lock is taken") {
            Locked::Held(lock) => Some(lock),
            Locked::Busy => None,
        }
        .expect("no one else holds the hold's lock")
    }

    /// `case`'s payload with the drain session `id`.
    fn sessioned(case: &Case, id: &str) -> Payload {
        case.payload(&json!({ "Session": id, "Pc": "pc1", "Repo": "repo" }))
    }

    /// The box slots lines of `lines`.
    fn slots_lines(lines: &[String]) -> Vec<BoxSlots> {
        lines
            .iter()
            .filter(|line| line.starts_with(BOX_SLOTS_LINE))
            .map(|line| BoxSlots::of_line(line).expect("the box slots line reads"))
            .collect()
    }

    #[test]
    fn a_passing_preflight_says_the_builder_s_held_slots_after_its_sdks_and_tools_lines() {
        let case = Case::new("slots-pass");
        let _hold = held_by_a_hold(&case, 2);

        let (status, console) = preflighted(&sessioned(&case, "s1"));

        assert_eq!(status, 0, "{:?}", console.err);
        let (last, before) = console.out.split_last().expect("the preflight says its lines");
        assert!(slots_lines(before).is_empty(), "said last: {:?}", console.out);
        let said = BoxSlots::of_line(last).expect("the last line is the box slots line");
        assert_eq!(said.count, Some(2), "{last}");
        assert_eq!(said.holders.iter().map(|holder| holder.slot).collect::<Vec<_>>(), [0, 1], "{last}");
        assert!(
            matches!(&said.holders[0].claim, Claim::Hold(hold) if hold.pid == 42 && hold.ceiling == 600),
            "{last}"
        );
        assert_eq!(said.holders[1].claim.session(), Some("s1"), "{last}");
    }

    #[test]
    fn a_full_refusal_says_the_builder_s_held_slots_after_the_version_line() {
        let case = Case::new("slots-full");
        let _hold = held_by_a_hold(&case, 1);

        let (status, console) = preflighted(&sessioned(&case, "s1"));

        assert_eq!(status, crate::run::REFUSED_STATUS, "{:?}", console.err);
        assert_eq!(console.out.len(), 2, "{:?}", console.out);
        assert_eq!(console.out[0], version_line());
        let said = BoxSlots::of_line(&console.out[1]).expect("the box slots line reads");
        assert_eq!((said.count, said.holders.len()), (Some(1), 1), "{:?}", console.out);
        assert_eq!(
            console.err.last().map(String::as_str),
            Some("gate: remote builder is full: 1 of 1 slots held"),
            "{:?}",
            console.err
        );
    }

    #[test]
    fn a_sessionless_preflight_says_the_builder_s_held_slots_and_takes_none() {
        let case = Case::new("slots-sessionless");
        let _hold = held_by_a_hold(&case, 1);

        let (status, console) = preflighted(&case.payload(&json!({})));

        assert_eq!(
            status, 0,
            "a preflight with no session takes no slot, so a full builder passes it: {:?}",
            console.err
        );
        let said = slots_lines(&console.out);
        assert_eq!(said.len(), 1, "{:?}", console.out);
        assert_eq!(said[0].holders.len(), 1, "only the hold: {:?}", console.out);
        assert_eq!(console.out.last(), Some(&said[0].line()), "said last");
    }

    #[test]
    fn a_stray_claim_name_beside_a_live_claim_is_no_holder_of_the_look() {
        let case = Case::new("slots-stray");
        let _hold = held_by_a_hold(&case, 1);
        let slots = format!("{}/slots", case.root());
        fs::copy(format!("{slots}/0.json"), format!("{slots}/00.json")).expect("the stray claim name is written");

        let (status, console) = preflighted(&case.payload(&json!({})));

        assert_eq!(status, 0, "{:?}", console.err);
        let said = slots_lines(&console.out);
        assert_eq!(said.len(), 1, "{:?}", console.out);
        assert_eq!(
            said[0].holders.iter().map(|holder| holder.slot).collect::<Vec<_>>(),
            [0],
            "{:?}",
            console.out
        );
        assert_eq!(said[0].unreadable, 0, "{:?}", console.out);
    }

    #[test]
    fn a_slots_link_or_file_fails_the_look_and_says_no_box_slots_line() {
        for (name, made) in [("slots-link", true), ("slots-file", false)] {
            let case = Case::new(name);
            let root = case.root();
            private_folders(&root);
            fs::write(format!("{root}/slots.json"), json!({ "v": 1, "slots": 1 }).to_string()).expect("the count file is written");
            if made {
                let elsewhere = format!("{root}/elsewhere");
                private_folders(&elsewhere);
                symlink(&elsewhere, format!("{root}/slots")).expect("the link is made");
            } else {
                fs::write(format!("{root}/slots"), "").expect("the file is written");
            }

            let (status, console) = preflighted(&case.payload(&json!({})));

            assert_eq!(status, 0, "{name}: {:?}", console.err);
            assert!(slots_lines(&console.out).is_empty(), "{name}: {:?}", console.out);
            assert!(
                console.err.iter().any(|line| line.starts_with("gate: slots look failed: ")),
                "{name}: {:?}",
                console.err
            );
        }
    }

    #[test]
    fn a_preflight_under_a_root_without_slots_says_no_box_slots_line() {
        let case = Case::new("slots-none");

        let (status, console) = preflighted(&sessioned(&case, "s1"));

        assert_eq!(status, 0, "{:?}", console.err);
        assert!(slots_lines(&console.out).is_empty(), "{:?}", console.out);
    }

    /// Runs git with `args` to set a case up, its output dropped; fails the case unless git exits 0.
    #[expect(
        clippy::disallowed_methods,
        reason = "the spawn lock is the Windows gate's; this sets a case's repository up"
    )]
    fn git_in_case(args: &[&str]) {
        let status = Command::new("git")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("git starts");
        assert!(status.success(), "git {args:?}: {status}");
    }

    #[test]
    fn a_git_folder_that_is_no_repository_says_new_work_tree_and_leaves_a_repository_above_alone() {
        let case = Case::new("parent-repo");
        git_in_case(&["init", "-q", case.base.to_str().expect("the temp folder is UTF-8")]);
        let config = case.base.join(".git").join("config");
        let before = fs::read(&config).expect("the parent's config is read");
        let dot_git = format!("{}/.git", case.work());
        private_folders(&dot_git);

        let (status, console) = preflighted(&case.payload(&json!({})));

        assert_eq!(status, 0, "{:?}", console.err);
        assert!(console.out.iter().any(|line| line == NEW_WORK_TREE), "{:?}", console.out);
        assert_eq!(
            fs::read_dir(&dot_git).expect("the .git is listed").count(),
            0,
            "the half-made .git is left to the run"
        );
        assert_eq!(
            fs::read(&config).expect("the parent's config is read"),
            before,
            "the parent repository is not touched"
        );
    }

    #[test]
    fn a_git_step_that_names_no_repository_finds_none_above_the_work_folders() {
        let case = Case::new("ceiling");
        git_in_case(&["init", "-q", case.base.to_str().expect("the temp folder is UTF-8")]);
        let (root, parent) = (case.root(), format!("{}/work", case.root()));
        private_folders(&parent);

        let git = Git::of(&root, Path::new(&parent));
        let ran = git.run("git rev-parse", &["rev-parse", "--git-dir"]).expect("git runs");
        assert!(
            !ran.status.success(),
            "the repository above the root is not found: {}",
            String::from_utf8_lossy(&ran.stdout)
        );
    }

    /// Checks the preflight of `case` is refused with the folder line for `folder` and `why`, status 1.
    fn assert_folder_refused(case: &Case, folder: &str, why: &str) {
        assert_folder_refused_with(&case.payload(&json!({})), folder, why);
    }

    /// [`assert_folder_refused`] for the preflight of `payload`.
    fn assert_folder_refused_with(payload: &Payload, folder: &str, why: &str) {
        let (status, console) = preflighted(payload);
        assert_eq!(status, 1, "{:?}", console.out);
        assert_eq!(console.err, [format!("gate: remote could not create the folder {folder}: {why}")]);
    }

    #[test]
    fn a_link_at_the_work_folders_parent_is_refused_and_its_target_untouched() {
        let case = Case::new("linked-parent");
        let target = case.base.join("elsewhere");
        fs::create_dir_all(&target).expect("the link's target is made");
        private_folders(&case.root());
        let parent = format!("{}/work", case.root());
        symlink(&target, &parent).expect("the link is made");

        assert_folder_refused(&case, &parent, "it is a symbolic link");
        assert_eq!(
            fs::read_dir(&target).expect("the target is read").count(),
            0,
            "nothing is made through the link"
        );
    }

    #[test]
    fn a_link_at_the_bare_repository_is_refused_and_its_target_untouched() {
        let case = Case::new("linked-bare");
        let target = case.base.join("elsewhere.git");
        fs::create_dir_all(&target).expect("the link's target is made");
        private_folders(&format!("{}/work", case.root()));
        symlink(&target, case.bare()).expect("the link is made");

        assert_folder_refused(&case, &case.bare(), "it is a symbolic link");
        assert_eq!(
            fs::read_dir(&target).expect("the target is read").count(),
            0,
            "nothing is made through the link"
        );
    }

    #[test]
    fn a_file_where_the_work_folder_belongs_is_refused_and_kept() {
        let case = Case::new("file-work");
        private_folders(&format!("{}/work", case.root()));
        fs::write(case.work(), "kept\n").expect("the file is written");

        assert_folder_refused(&case, &case.work(), "it is not a folder");
        assert_eq!(fs::read(case.work()).expect("the file is read"), b"kept\n");
    }

    #[test]
    fn a_stale_warm_record_beside_a_missing_tree_is_not_said_and_left_to_the_run() {
        let case = Case::new("stale-warm");
        private_folders(&format!("{}/work", case.root()));
        let warm = format!("{}.warm", case.work());
        fs::write(&warm, HASH).expect("the warm record is written");

        let (status, console) = preflighted(&case.payload(&json!({})));
        assert_eq!(status, 0, "{:?}", console.err);
        assert_eq!(
            console.out[..3],
            [created_line(&case.bare()), version_line(), warm_line(None)],
            "{:?}",
            console.out
        );
        assert_eq!(fs::read_to_string(&warm).expect("the record is read"), HASH, "the record stays");
    }

    #[test]
    fn a_link_at_the_work_folder_is_refused_and_its_target_untouched() {
        let case = Case::new("linked-work");
        let target = case.base.join("elsewhere");
        fs::create_dir_all(&target).expect("the link's target is made");
        private_folders(&format!("{}/work", case.root()));
        symlink(&target, case.work()).expect("the link is made");

        let (status, console) = preflighted(&case.payload(&json!({})));
        assert_eq!(status, 1, "{:?}", console.out);
        assert_eq!(
            console.err,
            [format!("gate: remote could not create the folder {}: it is a symbolic link", case.work())]
        );
        assert_eq!(
            fs::read_dir(&target).expect("the target is read").count(),
            0,
            "nothing is made through the link"
        );
    }

    #[test]
    fn an_interrupted_command_record_makes_the_tree_new() {
        let case = Case::new("interrupted");
        let payload = case.payload(&json!({}));
        assert_eq!(preflighted(&payload).0, 0);
        case.laid_out();
        ran_written(&case);
        fs::write(format!("{}.command", case.work()), "x").expect("the record is written");

        let (_, console) = preflighted(&payload);
        assert_eq!(console.out[2], NEW_WORK_TREE, "{:?}", console.out);
    }

    #[test]
    fn a_root_others_may_write_in_is_refused_as_not_locked_down() {
        let case = Case::new("open-root");
        let root = case.root();
        fs::create_dir(&root).expect("the root is made");
        fs::set_permissions(&root, fs::Permissions::from_mode(0o777)).expect("the root is opened to everyone");

        let (status, console) = preflighted(&case.payload(&json!({})));
        assert_eq!(status, 1);
        assert_eq!(console.out, [version_line()]);
        let why = format!("{root} is not owned by {} or is open to others", user_name(effective_uid()));
        assert_eq!(console.err, [root_unsafe_line(&why, WORK_ROOT_STEP)]);
        assert!(!PathBuf::from(&root).join("work").exists(), "nothing is made in a refused root");
    }

    /// Checks the preflight of the case `name` with the folder `folder` of it made at 0775 is refused as not locked
    /// down, naming the folder to remove.
    fn assert_open_folder_refused(name: &str, folder: fn(&Case) -> String) {
        let case = Case::new(name);
        let path = folder(&case);
        private_folders(&path);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o775)).expect("the folder is opened to the group");

        let (status, console) = preflighted(&case.payload(&json!({})));
        assert_eq!(status, 1);
        assert_eq!(console.out, [version_line()]);
        let line =
            format!("gate: the builder's work root is not locked down: {path} is writable by others; remove {path} and the box makes it again");
        assert_eq!(console.err, [line]);
    }

    #[test]
    fn a_bare_repository_others_may_write_is_refused_naming_it_to_remove() {
        assert_open_folder_refused("open-bare", Case::bare);
    }

    #[test]
    fn a_work_folder_others_may_write_is_refused_naming_it_to_remove() {
        assert_open_folder_refused("open-work", Case::work);
    }

    #[test]
    fn a_tree_whose_git_others_may_write_is_left_alone_for_the_run() {
        let case = Case::new("open-git");
        let payload = case.payload(&json!({}));
        case.laid_out();
        let dot_git = format!("{}/.git", case.work());
        fs::set_permissions(&dot_git, fs::Permissions::from_mode(0o775)).expect("the .git is opened to the group");
        let alternates = format!("{dot_git}/objects/info/alternates");
        fs::remove_file(&alternates).expect("the alternates file is removed");

        let (status, console) = preflighted(&payload);

        assert_eq!(status, 0, "{:?}", console.err);
        assert!(!Path::new(&alternates).exists(), "the tree is not readied");
        let mode = fs::symlink_metadata(&dot_git).expect("the .git is looked at").permissions().mode() & 0o777;
        assert_eq!(mode, 0o775, "the .git is left as it is");
    }

    #[test]
    fn a_bare_repository_outside_the_root_is_a_usage_error() {
        let case = Case::new("bare-outside");
        let bare = format!("{}/other/repo.git", case.root());
        let (status, console) = preflighted(&case.payload(&json!({ "Bare": bare })));
        assert_eq!(status, 2);
        assert_eq!(
            console.err,
            [format!("gate: box payload Bare must be <root>/<name>.git to lock its root down: {bare}")]
        );
        assert!(!PathBuf::from(case.root()).exists(), "nothing is made");
    }

    #[test]
    fn a_work_root_holding_a_colon_is_a_usage_error_and_nothing_is_made() {
        let case = Case::rooted("colon-root", "gate:remote");
        let (status, console) = preflighted(&case.payload(&json!({})));
        assert_eq!(status, 2, "{:?}", console.out);
        assert_eq!(
            console.err,
            [format!(
                "gate: box payload Work must be <root>/work/<key> with no ':' in <root>, which GIT_CEILING_DIRECTORIES cannot hold: {}",
                case.work()
            )]
        );
        assert!(console.out.is_empty(), "{:?}", console.out);
        assert!(!PathBuf::from(case.root()).exists(), "nothing is made");
    }

    #[test]
    fn a_job_of_another_work_folder_is_a_usage_error() {
        let case = Case::new("job");
        let (status, console) = preflighted(&case.payload(&json!({ "Job": "gate-remote-other-0123456789ab" })));
        assert_eq!(status, 2);
        assert_eq!(
            console.err,
            ["gate: box payload Job is not this work folder's job name: gate-remote-other-0123456789ab"]
        );
    }

    /// The pair of the leaf `repo` and the sibling `lib`.
    fn pair() -> Value {
        json!({ "Pair": { "Leaf": "repo", "Siblings": ["lib"] } })
    }

    impl Case {
        /// The sibling `lib`'s bare repository, beside the main one.
        fn lib_bare(&self) -> String {
            format!("{}/lib.git", self.root())
        }

        /// Writes the work folder's layout record as `text`.
        fn layout_written(&self, text: &str) {
            private_folders(&format!("{}/work", self.root()));
            fs::write(format!("{}.layout", self.work()), text).expect("the layout record is written");
        }
    }

    #[test]
    fn a_pair_s_first_preflight_readies_every_bare_and_no_tree_and_is_new() {
        let case = Case::new("pair");
        let (status, console) = preflighted(&case.payload(&pair()));
        assert_eq!(status, 0, "{:?}", console.err);
        let out = &console.out;
        assert_eq!(
            out[..5],
            [
                created_line(&case.bare()),
                created_line(&case.lib_bare()),
                version_line(),
                warm_line(None),
                NEW_WORK_TREE.to_owned()
            ],
            "{out:?}"
        );
        assert!(out[5].starts_with("gate: remote boot "), "{out:?}");
        for bare in [case.bare(), case.lib_bare()] {
            assert!(PathBuf::from(&bare).join("HEAD").is_file(), "{bare} is made");
        }
        assert!(!Path::new(&case.work()).join("repo").exists(), "the run lays the trees out");
    }

    #[test]
    fn a_pair_s_bare_that_cannot_be_made_names_its_repo() {
        let case = Case::new("pair-bare");
        private_folders(&case.root());
        fs::write(case.lib_bare(), "kept\n").expect("a file takes the sibling's bare repository's name");

        assert_folder_refused_with(&case.payload(&pair()), &case.lib_bare(), "it is not a folder");
        assert_eq!(fs::read(case.lib_bare()).expect("the file is read"), b"kept\n");
    }

    #[test]
    fn a_layout_record_naming_the_pair_is_not_a_new_work_tree() {
        let case = Case::new("pair-kept");
        let payload = case.payload(&pair());
        assert_eq!(preflighted(&payload).0, 0);
        case.layout_written("pair repo lib");
        ran_written(&case);

        let (status, console) = preflighted(&payload);
        assert_eq!(status, 0, "{:?}", console.err);
        assert_eq!(console.out[..2], [version_line(), warm_line(None)], "{:?}", console.out);
        assert!(console.out[2].starts_with("gate: remote boot "), "no new work tree: {:?}", console.out);
    }

    #[test]
    fn a_pair_whose_sibling_tree_has_no_git_is_warm_none_and_not_a_new_work_tree_as_on_windows() {
        let case = Case::new("pair-sibling-no-git");
        let payload = case.payload(&pair());
        assert_eq!(preflighted(&payload).0, 0);
        case.layout_written("pair repo lib");
        ran_written(&case);
        let hash = "a".repeat(64);
        fs::write(format!("{}.warm", case.work()), &hash).expect("the warm record is written");
        for name in ["repo", "lib"] {
            fs::create_dir_all(Path::new(&case.work()).join(name).join(".git")).expect("the tree's .git is made");
        }
        let (status, console) = preflighted(&payload);
        assert_eq!(status, 0, "{:?}", console.err);
        assert_eq!(console.out[..2], [version_line(), warm_line(Some(hash.as_str()))], "{:?}", console.out);
        assert!(console.out[2].starts_with("gate: remote boot "), "both trees whole: {:?}", console.out);

        fs::remove_dir(Path::new(&case.work()).join("lib").join(".git")).expect("the sibling's .git is removed");
        let (status, console) = preflighted(&payload);
        assert_eq!(status, 0, "{:?}", console.err);
        assert_eq!(console.out[..2], [version_line(), warm_line(None)], "{:?}", console.out);
        assert!(
            console.out[2].starts_with("gate: remote boot "),
            "the sibling's .git missing: {:?}",
            console.out
        );
    }

    #[test]
    fn a_pair_s_bare_whose_git_init_fails_says_the_windows_box_s_step() {
        let case = Case::new("pair-init-fails");
        let git = crate::git::test_program::real_git();
        let shim = case.base.join("git-shim");
        // The sibling's `git init --bare` says an error and fails; every other step is the real git's.
        let script = format!(
            "#!/bin/sh\ncase \" $* \" in\n*\" init --bare \"*lib.git*) echo 'fatal: cannot init' >&2; exit 128;;\nesac\nexec '{}' \"$@\"\n",
            git.display()
        );
        fs::write(&shim, script).expect("the shim is written");
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o700)).expect("the shim is made runnable");
        crate::git::test_program::set(&shim);

        let (status, console) = preflighted(&case.payload(&pair()));
        assert_ne!(status, 0, "{:?}", console.err);
        assert_eq!(
            console.err.last().map(String::as_str),
            Some("gate: remote git init --bare failed for lib (status 128)"),
            "{:?}",
            console.err
        );
        assert!(console.err.iter().all(|line| !line.contains("for lib failed")), "{:?}", console.err);
    }

    #[test]
    fn a_layout_record_of_another_layout_has_the_run_clear_the_work_folder() {
        let case = Case::new("relaid");
        for (extra, record) in [(pair(), "single"), (json!({}), "pair repo lib")] {
            case.layout_written(record);
            let (status, console) = preflighted(&case.payload(&extra));
            assert_eq!(status, 0, "{record}: {:?}", console.err);
            assert!(console.out.iter().any(|line| line == NEW_WORK_TREE), "{record}: {:?}", console.out);
            assert!(
                !Path::new(&case.work()).join(".git").exists(),
                "{record}: no tree is readied for the run to clear"
            );
        }
    }

    /// A hang guard for a preflight thread the test must hear from: far past the wait it releases, never reached by a
    /// preflight that works.
    const BARE_LOCK_HANG_GUARD: Duration = Duration::from_mins(5);

    #[test]
    fn a_missing_bare_is_made_said_created_and_its_lock_file_left() {
        let case = Case::new("bare-missing");
        let bare = case.bare();

        let (status, console) = preflighted(&case.payload(&json!({})));

        assert_eq!(status, 0, "{:?}", console.err);
        assert_eq!(console.out[0], created_line(&bare), "{:?}", console.out);
        assert!(is_whole_bare(Path::new(&bare)), "the bare is made");
        assert!(Path::new(&format!("{bare}.lock")).is_file(), "the lock file is left");
    }

    #[test]
    fn a_whole_bare_whose_lock_another_holds_passes_at_once_and_says_nothing() {
        let case = Case::new("bare-whole-held");
        let bare = case.bare();
        private_folders(&format!("{bare}/objects"));
        private_folders(&format!("{bare}/refs"));
        fs::write(format!("{bare}/HEAD"), "ref: refs/heads/main\n").expect("the bare's HEAD is written");
        fs::write(format!("{bare}/config"), "[receive]\n\tautogc = false\n").expect("the bare's config is written");
        let _held = held_for_test(Path::new(&format!("{bare}.lock")));

        let (status, console) = preflighted(&case.payload(&json!({})));

        assert_eq!(status, 0, "{:?}", console.err);
        assert_eq!(console.out[0], version_line(), "nothing created: {:?}", console.out);
        assert!(is_whole_bare(Path::new(&bare)), "the whole bare is left");
    }

    /// The `receive.autogc` lines the bare repository `bare` itself holds.
    #[expect(
        clippy::disallowed_methods,
        reason = "the spawn lock is the Windows gate's; this reads a case's repository"
    )]
    fn own_auto_gc(bare: &str) -> String {
        let read = Command::new("git")
            .args([&format!("--git-dir={bare}"), "config", "--local", "--get-all", "receive.autogc"])
            .stdin(Stdio::null())
            .output()
            .expect("git starts");
        String::from_utf8_lossy(&read.stdout).trim().to_owned()
    }

    #[test]
    fn a_new_bare_has_auto_gc_turned_off() {
        let case = Case::new("autogc-new");

        let (status, console) = preflighted(&case.payload(&json!({})));

        assert_eq!(status, 0, "{:?}", console.err);
        assert_eq!(own_auto_gc(&case.bare()), "false");
    }

    #[test]
    fn an_existing_bare_has_auto_gc_turned_off() {
        let case = Case::new("autogc-existing");
        let bare = case.bare();
        let git_dir = format!("--git-dir={bare}");
        assert_eq!(preflighted(&case.payload(&json!({}))).0, 0, "the bare is made");
        for before in ["unset", "true", "no number or word git reads"] {
            if before == "unset" {
                git_in_case(&[&git_dir, "config", "--unset-all", "receive.autogc"]);
            } else {
                git_in_case(&[&git_dir, "config", "receive.autogc", before]);
            }

            let (status, console) = preflighted(&case.payload(&json!({})));

            assert_eq!(status, 0, "{before}: {:?}", console.err);
            assert_eq!(console.out[0], version_line(), "{before}: nothing created: {:?}", console.out);
            assert_eq!(own_auto_gc(&bare), "false", "{before}: {:?}", console.err);
        }
    }

    #[test]
    fn a_second_preflight_leaves_the_bare_s_config_unwritten() {
        let case = Case::new("autogc-unwritten");
        assert_eq!(preflighted(&case.payload(&json!({}))).0, 0, "the bare is made");
        assert_eq!(own_auto_gc(&case.bare()), "false", "the first preflight set it");
        let config = PathBuf::from(case.bare()).join("config");
        let read = || {
            let looked = fs::metadata(&config).expect("the bare's config is looked at");
            let bytes = fs::read(&config).expect("the bare's config is read");
            (bytes, looked.ino(), looked.mtime(), looked.mtime_nsec())
        };
        let before = read();

        let (status, console) = preflighted(&case.payload(&json!({})));

        assert_eq!(status, 0, "{:?}", console.err);
        assert_eq!(read(), before);
    }

    #[test]
    fn a_config_lock_left_in_a_whole_bare_is_one_line_and_the_preflight_passes() {
        let case = Case::new("autogc-locked");
        let bare = case.bare();
        assert_eq!(preflighted(&case.payload(&json!({}))).0, 0, "the bare is made");
        git_in_case(&[&format!("--git-dir={bare}"), "config", "receive.autogc", "true"]);
        let lock = format!("{bare}/config.lock");
        fs::write(&lock, "").expect("a git's lock is left");

        let (status, console) = preflighted(&case.payload(&json!({})));

        assert_eq!(status, 0, "{:?}", console.err);
        let said: Vec<&String> = console.err.iter().filter(|line| line.contains("clean-up")).collect();
        assert_eq!(said.len(), 1, "one line: {:?}", console.err);
        let why = said[0].strip_prefix("gate: remote bare repo: cannot turn off git's own clean-up: ");
        assert!(why.is_some_and(|why| why.contains("could not lock config file")), "{said:?}");
        assert_eq!(console.out[0], version_line(), "the preflight goes on: {:?}", console.out);
        assert!(Path::new(&lock).is_file(), "the lock is left");
    }

    #[test]
    fn an_empty_folder_at_the_bare_is_made_whole_and_said_created() {
        let case = Case::new("bare-empty");
        let bare = case.bare();
        private_folders(&bare);

        let (status, console) = preflighted(&case.payload(&json!({})));

        assert_eq!(status, 0, "{:?}", console.err);
        assert_eq!(console.out[0], created_line(&bare), "{:?}", console.out);
        assert!(is_whole_bare(Path::new(&bare)), "the bare is made whole");
        assert!(Path::new(&format!("{bare}.lock")).is_file(), "the lock file is left");
    }

    #[test]
    fn a_no_head_bare_with_its_init_lock_files_is_made_whole_and_both_are_gone() {
        let case = Case::new("bare-locks");
        let bare = case.bare();
        private_folders(&bare);
        let head_lock = format!("{bare}/HEAD.lock");
        let config_lock = format!("{bare}/config.lock");
        fs::write(&head_lock, "half").expect("HEAD.lock is written");
        fs::write(&config_lock, "half").expect("config.lock is written");

        let (status, console) = preflighted(&case.payload(&json!({})));

        assert_eq!(status, 0, "{:?}", console.err);
        assert_eq!(console.out[0], created_line(&bare), "{:?}", console.out);
        assert!(is_whole_bare(Path::new(&bare)), "the bare is made whole");
        assert!(!Path::new(&head_lock).exists(), "HEAD.lock is gone");
        assert!(!Path::new(&config_lock).exists(), "config.lock is gone");
        assert!(Path::new(&format!("{bare}.lock")).is_file(), "the lock file is left");
    }

    #[test]
    fn a_bare_lock_held_until_the_bare_is_made_whole_passes_with_nothing_created() {
        let case = Case::new("bare-lock-released");
        let bare = case.bare();
        private_folders(&bare);
        let lock = format!("{bare}.lock");
        let held = held_for_test(Path::new(&lock));
        let payload = case.payload(&json!({}));
        let (sender, receiver) = mpsc::channel();
        let waiting = thread::spawn(move || {
            when_bare_lock_busy(move || {
                sender.send(()).expect("the test hears the busy lock");
            });
            preflighted(&payload)
        });
        receiver
            .recv_timeout(BARE_LOCK_HANG_GUARD)
            .expect("the preflight finds the bare lock held");
        let made = Path::new(&bare);
        fs::write(made.join("HEAD"), "ref: refs/heads/main\n").expect("the bare's HEAD is written");
        fs::create_dir(made.join("objects")).expect("the bare's objects folder is made");
        fs::create_dir(made.join("refs")).expect("the bare's refs folder is made");
        drop(held);

        let (status, console) = waiting.join().expect("the preflight thread ends");

        assert_eq!(status, 0, "{:?}", console.err);
        assert_eq!(console.out[0], version_line(), "nothing created: {:?}", console.out);
        assert!(is_whole_bare(made), "the bare the test made is left whole");
        assert!(Path::new(&lock).is_file(), "the lock file is left");
    }

    #[test]
    fn a_bare_lock_held_past_the_bound_fails_with_the_busy_line() {
        let case = Case::new("bare-lock-bound");
        let bare = case.bare();
        private_folders(&bare);
        let _held = held_for_test(Path::new(&format!("{bare}.lock")));
        let root = case.root();
        let git = Git::of(&root, Path::new(&root));
        let mut console = Console::captured();

        let failed = bare_made_within(&git, &bare, None, &mut console, Duration::ZERO).expect_err("the held lock outlives the wait");

        assert_eq!(
            failed.lines,
            [format!(
                "gate: remote {} is being made by another preflight and was not whole within 0 s",
                escaped(&bare)
            )]
        );
        assert_eq!(failed.status, crate::lines::FAILED_STATUS);
        assert!(console.out.is_empty(), "nothing is said: {:?}", console.out);
        assert!(!is_whole_bare(Path::new(&bare)), "the bare is left as it was");
    }

    /// The bare becomes whole while its holder keeps the lock past the wait: the preflight goes on with it, saying
    /// nothing when it is set already, and one line, with no second wait, when it is not.
    #[test]
    fn a_bare_lock_held_past_the_bound_passes_once_the_bare_is_whole() {
        for (name, config, said) in [
            ("bare-held-set", "[receive]\n\tautogc = false\n", 0),
            ("bare-held-unset", "[core]\n\tbare = true\n", 1),
        ] {
            let case = Case::new(name);
            let bare = case.bare();
            private_folders(&bare);
            let _held = held_for_test(Path::new(&format!("{bare}.lock")));
            let made = PathBuf::from(&bare);
            when_bare_lock_busy(move || {
                fs::write(made.join("config"), config).expect("the bare's config is written");
                fs::create_dir(made.join("objects")).expect("the bare's objects folder is made");
                fs::create_dir(made.join("refs")).expect("the bare's refs folder is made");
                fs::write(made.join("HEAD"), "ref: refs/heads/main\n").expect("the bare's HEAD is written");
            });
            let root = case.root();
            let mut console = Console::captured();

            let readied = bare_readied_within(&Git::of(&root, Path::new(&root)), &bare, None, &mut console, Duration::ZERO);

            assert_eq!(readied.map_err(|failed| failed.lines), Ok(()), "{name}");
            assert!(console.out.is_empty(), "{name}: nothing created: {:?}", console.out);
            assert_eq!(console.err.len(), said, "{name}: {:?}", console.err);
            let line = "gate: remote bare repo: cannot turn off git's own clean-up: ";
            assert!(console.err.iter().all(|err| err.starts_with(line)), "{name}: {:?}", console.err);
        }
    }

    #[test]
    fn a_pair_s_sibling_bare_that_is_an_empty_folder_is_made_whole() {
        let case = Case::new("pair-empty-bare");
        let lib = case.lib_bare();
        private_folders(&lib);

        let (status, console) = preflighted(&case.payload(&pair()));

        assert_eq!(status, 0, "{:?}", console.err);
        assert_eq!(console.out[..2], [created_line(&case.bare()), created_line(&lib)], "{:?}", console.out);
        assert!(is_whole_bare(Path::new(&case.bare())), "the main bare is made");
        assert!(is_whole_bare(Path::new(&lib)), "the sibling bare is made whole");
    }

    #[test]
    fn a_folder_at_the_bare_lock_s_name_fails_the_preflight_saying_why() {
        let case = Case::new("bare-lock-folder");
        let bare = case.bare();
        private_folders(&bare);
        let lock = format!("{bare}.lock");
        private_folders(&lock);

        let (status, console) = preflighted(&case.payload(&json!({})));

        assert_eq!(status, 1, "{:?}", console.err);
        assert!(console.out.is_empty(), "nothing is said: {:?}", console.out);
        assert_eq!(console.err.len(), 1, "{:?}", console.err);
        let prefix = format!("gate: remote could not open the bare lock {}: ", escaped(&lock));
        assert!(console.err[0].starts_with(&prefix), "{:?}", console.err);
        assert!(!is_whole_bare(Path::new(&bare)), "the bare is left as it was");
        assert_eq!(fs::read_dir(&bare).expect("the bare is listed").count(), 0, "the bare is left empty");
    }

    #[test]
    fn a_link_at_a_half_made_bare_s_head_lock_is_left_and_its_target_kept() {
        let case = Case::new("bare-head-lock-link");
        let bare = PathBuf::from(case.bare());
        private_folders(bare.to_str().expect("the temp folder is UTF-8"));
        let target = case.base.join("kept");
        fs::write(&target, "kept bytes").expect("the target is written");
        let link = bare.join("HEAD.lock");
        symlink(&target, &link).expect("the link is made");

        half_made_lock_removed(&link).expect("the link is left, not failed on");

        assert_eq!(
            fs::read(&target).expect("the target is read"),
            b"kept bytes",
            "the target keeps its bytes"
        );
        let looked = fs::symlink_metadata(&link).expect("the link is still there");
        assert!(looked.file_type().is_symlink(), "the link itself is left: {looked:?}");
        assert_eq!(
            fs::read_link(&link).expect("the link is read"),
            target,
            "the link still points at the target"
        );
    }
}
