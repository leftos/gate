//! The run made ready for its command: its locks and its layout, its slot, its inputs check, its restores and its login shell.

use std::io::{self, BufRead};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gate_args::BoxSeams;
use gate_wire::drain::refused_lines;
use gate_wire::slots::Taken;
use gate_wire::{Payload, Refusal, busy_line, checkout_done_line, checkout_start_line, escaped, layout_text, refused_line};

use gate_watchdog::Pump;

use crate::console::{Console, Forwarding, GAT, LineSink, Output, Stamp, Stream};
use crate::drain::{self, Unpassed};
use crate::files::HeldLock;
use crate::git::{Git, RunGit};
#[cfg(test)]
use crate::heartbeat;
use crate::heartbeat::Periods;
use crate::inputs::{self, Unmatched};
use crate::lfs::RunLfs;
use crate::lines::{Along, FAILED_STATUS, GONE_STATUS, Godot, Login, Translation, USAGE_STATUS, login_path_line, rosetta_lines, translation};
use crate::packages;
use crate::process::GroupRecord;
use crate::run_lock::{self, WorkLock};
use crate::slots::{self, Untaken};
use crate::tools;

use super::asked::{REFUSED_STATUS, Repo, Request, root_checked};
use super::brought_back::{Packs, RunOutputs, noted};
use super::checkout::{back_refs_cleared, checked_out_said, venvs_cleared};
use super::commanded::resolved_blender;
use super::layout::{
    earlier_run_cleared, group_record, inside_work, laid_out, layout_checked, lock_untaken, not_inside, not_laid_out, place_of, swept,
};
use super::temp::{RunTemp, folders_for, temp_removed};
use super::{DrainSeams, back_commits_failed, failure, lock_bound, refused, said, said_as};

/// What the work folder's layout reads of a run, so a step that lays the folder out without a run's request lays it
/// out as a run does.
pub(crate) struct Laying<'a> {
    /// The work folder, `<root>/work/<key>`.
    pub(crate) work: &'a str,
    /// The folder holding the work folders, `<root>/work`.
    pub(crate) parent: &'a Path,
    /// The work folder's key.
    pub(crate) key: &'a str,
    /// The main repo, checked out in the work folder, or in `<work>/<leaf>` on a pair run.
    pub(crate) main: &'a Repo<'a>,
    /// Each sibling of a pair run, in the payload's order; none on a run of one repo.
    pub(crate) siblings: &'a [Repo<'a>],
}

impl<'a> Laying<'a> {
    /// Every repo laid out, the main one first.
    pub(crate) fn repos(&self) -> impl Iterator<Item = &'a Repo<'a>> + use<'a> {
        std::iter::once(self.main).chain(self.siblings)
    }

    /// The layout the work folder is laid out in, as its record says it ([`layout_text`]).
    pub(super) fn layout(&self) -> String {
        let siblings = self.siblings.iter().filter_map(|repo| repo.name.as_deref()).collect();
        layout_text(self.main.name.as_deref(), siblings)
    }
}

/// A run ready for its command: the work lock held until this is dropped, the snapshot checked out, and the folder
/// the command runs in.
pub struct Ready<'p> {
    /// What the run read of its payload.
    pub request: Request<'p>,
    /// What the run's packs leave for its last step ([`cut_ended`](super::brought_back::cut_ended)). Declared first, so on an unwind too the kept pack
    /// and its shared lock go before the slot and the work lock, in [`run_reading`](super::commanded::run_reading)'s order.
    pub(super) packs: Packs,
    /// The session's builder slot, let go once the run is done ([`slots::Release`]); `None` when it holds none.
    /// Declared after [`Ready::packs`] and before [`Ready::lock`] and [`Ready::admitted`], so it is dropped after the
    /// kept pack and before the lock, an unwind's drop included: the slot goes while the work lock and the session are
    /// still held, so no call of the session waiting on the lock takes it while this run's claim is still to go.
    pub(crate) slot: Option<slots::Release>,
    /// When a critical run got the builder, in UTC, as its claim says; `None` for any other run.
    pub(crate) builder_since: Option<String>,
    /// The run's LFS content, covered by the checkout and held through the back commit: each covered repo's store lock
    /// and its scratch folder, which every step of that repo's git is pinned to ([`RunLfs::storage_of`]); closed at
    /// the run's end ([`run_reading`](super::commanded::run_reading)). Declared before [`Ready::lock`], so on an unwind too the scratch folders go
    /// and the store locks are let go before the work lock, in [`run_reading`](super::commanded::run_reading)'s order.
    pub(crate) lfs: RunLfs,
    /// The work lock, held.
    pub lock: HeldLock,
    /// The folder the command runs in: the work folder, or its subfolder.
    pub place: PathBuf,
    /// The heartbeat, beating since before the checkout; `None` when its thread could not start, which ends the
    /// heartbeats, never the run. Stopped at the run's end with [`heartbeat::stop`]; dropped, it is only told to stop.
    pub pump: Option<Pump>,
    /// How often the run's watches look.
    pub periods: Periods,
    /// The login shell's `PATH` the git steps ran along and the command runs along; `None` for the box's own.
    pub login_path: Option<String>,
    /// The login shell's `GATE_GODOT_ROOT`, the folder of the builder's Godot installs; `None` when it is unset or
    /// empty, or the login shell could not be read, so Godot is missing.
    pub godot_root: Option<String>,
    /// The program of the run's chosen Blender install, resolved before the restores under the login shell's
    /// `GATE_BLENDER_ROOT` ([`resolved_blender`]); `Ok(None)` with no chosen version, `Err` with the line the command
    /// ends 127 on when it did not resolve.
    pub blender: Result<Option<String>, String>,
    /// The run's own temp folder, the command's `TMPDIR`, removed at the run's end ([`temp_removed`]); `None` when the
    /// caller's `Env` sets `TMPDIR`.
    pub temp: Option<RunTemp>,
    /// The builder-wide `NuGet` scratch folder ([`nuget_scratch_for`](super::temp::nuget_scratch_for)), the command's `NUGET_SCRATCH`, never removed.
    pub nuget_scratch: String,
    /// The PC's outputs manifest and the listing taken before the command, for a run with output globs; `None`
    /// without.
    pub outputs: Option<RunOutputs>,
    /// The run's hold of its drain session, its end stamped once the run is done ([`drain::passed`]).
    #[expect(dead_code, reason = "a guard, held for its drop, which stamps the session's end")]
    pub(crate) admitted: drain::Admitted,
}

/// Where a run reads the login shell's `PATH` and `GATE_GODOT_ROOT` from: [`process::login_shell`](crate::process::login_shell), or a test's own.
pub type LoginShell = fn() -> Result<Login, String>;

/// Readies the run of `payload` for its command, saying its lines through `output`: the payload read ([`Request::read`]),
/// each failure one line and [`USAGE_STATUS`]; what this builder does not build refused with its tag and a line said
/// together, [`REFUSED_STATUS`]; a box running under Rosetta refused `install` the same way
/// ([`crate::lines::rosetta_lines`]), and one whose `sysctl.proc_translated` cannot be read said and taken as native; the
/// work root, `<root>/work` and `Bare` checked as the preflight checks them
/// ([`root_checked`]); the work lock taken, waited for while another run holds it, one still held refused `busy` with
/// the busy line, one that cannot be opened failing with [`FAILED_STATUS`]; an earlier run's group record whose group
/// still runs refused `busy`, and one whose
/// group is gone removed ([`earlier_group_cleared`](super::layout::earlier_group_cleared)); the lock files a git step cut short left removed ([`swept`]), else
/// refused `layout`;
/// the subfolder placed inside the work folder, else refused with [`USAGE_STATUS`] once the earlier run's back ref is
/// deleted; the work folder's files checked ([`layout_checked`]) and it laid out ([`laid_out`]), refused `layout` when
/// it cannot be; the snapshot fetched and checked out ([`checked_out`](super::checkout::checked_out)); and the subfolder found in it, a folder inside
/// the work folder once its links are followed, else [`USAGE_STATUS`]; then the builder's `NuGet` scratch folder readied
/// ([`nuget_scratch_for`](super::temp::nuget_scratch_for)) and the run's temp folder made ([`temp_for`](super::temp::temp_for)), either refused `layout` when it cannot be;
/// then the repo's dotnet tools restored when a manifest changed, no other tool restore of the builder running meanwhile
/// ([`tools::update`]), then the packages of a pnpm, bun or npm command restored when its lockfile's folder changed
/// ([`packages::update`]), each with the run's temp folder as its `TMPDIR`, a restore that fails refused `tools` once
/// that temp folder is removed ([`temp_removed`]); the `NuGet` scratch folder never is. Each git step's process group is recorded in
/// `<work>.pgid` under the run's job while it runs. The heartbeat starts once the subfolder is placed, before the layout
/// and the checkout, beating every `periods.heartbeat` ([`heartbeat::start`]). The login shell's `PATH` is read from
/// `login` just before the first git step, after every refusal said before it ([`login_read`]). No start marker
/// is said. The heartbeat starts with `sources`' `start`, and one that cannot start is said and the run goes on
/// without it; a run with output globs reads the PC's outputs manifest from its `input` ([`locked`]).
///
/// # Errors
///
/// The status the run ends on, its lines said.
pub(super) fn prepared<'p, S: LineSink + 'static>(
    payload: &'p Payload,
    output: &Arc<Output<S>>,
    periods: Periods,
    sources: Sources<'_>,
) -> Result<Ready<'p>, u8> {
    let request = Request::read(payload).map_err(|line| said(output, &[&line], USAGE_STATUS))?;
    if let Some(unbuilt) = request.unbuilt {
        return Err(refused(output, &request, unbuilt.refusal, &unbuilt.line(&request.main.bare)));
    }
    match translation(crate::command::proc_translated()) {
        Translation::Native => {}
        Translation::Unread(line) => {
            // A note: the run goes on, and a client gone finds out at the next line.
            let _ = output.say(Stream::Err, GAT, &line);
        }
        Translation::Rosetta => {
            let [tag, line] = rosetta_lines(request.nonce);
            return Err(said_as(output, &[(Stamp::Bare, &tag), (GAT, &line)], REFUSED_STATUS));
        }
    }
    // A usage error says no back commits line; a root or a bare repository the box cannot use, as a lock it cannot
    // open, is a pair run's back commits never made, as the Windows box says it.
    root_checked(&request).map_err(|(line, status)| match status {
        FAILED_STATUS => back_commits_failed(output, &request, said(output, &[&line], status)),
        _ => said(output, &[&line], status),
    })?;
    // Held until the run ends, its command and back commit done, so a drain counts the run as going.
    let admitted = admitted(payload, &request, &sources.drain.seams(), output)?;
    // A session whose slot lapsed and was taken takes a free one, else the run is refused as its preflight would be.
    let taken = slot_taken(payload, &request, &sources.drain.seams(), output)?;
    let lock = work_locked(output, &request, periods, sources.lock_wait)?;
    // Made once the lock is held and only when the session holds a claim, so a second call of the session refused busy
    // leaves the live run's slot alone, and dropped at every later end of the run, before its admission and so while
    // its session is held: the session's builder slot is let go.
    let slot = taken.holds.then(|| slots::Release::at_end(Path::new(&request.root), payload));
    match locked(&request, &lock, output, periods, sources) {
        Ok(Placed {
            place,
            pump,
            login_path,
            godot_root,
            blender,
            temp,
            nuget_scratch,
            outputs,
            lfs,
        }) => Ok(Ready {
            request,
            slot,
            builder_since: taken.admitted,
            lock,
            place,
            pump,
            periods,
            login_path,
            godot_root,
            blender,
            temp,
            nuget_scratch,
            outputs,
            packs: Packs::default(),
            admitted,
            lfs,
        }),
        // A refusal sends the PC to run the command itself; any other end, whatever its status, is a pair run's back
        // commits never made.
        Err(Unready::Refused) => Err(REFUSED_STATUS),
        Err(Unready::Ended(status)) => Err(back_commits_failed(output, &request, status)),
    }
}

/// The work lock of `request`, waited for while another run holds it ([`run_lock::work_lock`]), `lock_wait` the seam
/// in place of its bound and `periods` the period of its beats. Else the status the run ends on, its lines said: a lock
/// still held past the wait refused `busy`, a client gone meanwhile [`GONE_STATUS`], and one that cannot be opened
/// refused `layout` or failed, a pair run's back commits then never made.
fn work_locked<S: LineSink>(output: &Output<S>, request: &Request<'_>, periods: Periods, lock_wait: Option<Duration>) -> Result<HeldLock, u8> {
    let bound = run_lock::work_bound(lock_wait, periods.heartbeat);
    match run_lock::work_lock(Path::new(request.lock), request.key, bound, output, GAT) {
        WorkLock::Held(lock) => Ok(lock),
        WorkLock::Busy => Err(refused(output, request, Refusal::Busy, &busy_line(request.key))),
        WorkLock::Gone => Err(GONE_STATUS),
        WorkLock::Untaken(error) => Err(match not_laid_out(output, request, lock_untaken(&error, request.lock)) {
            Unready::Refused => REFUSED_STATUS,
            Unready::Ended(status) => back_commits_failed(output, request, status),
        }),
    }
}

/// The login shell's `PATH`, `GATE_GODOT_ROOT` and `GATE_BLENDER_ROOT` read from `login`; `None`, with the box's own
/// `PATH` kept, no Godot or Blender root and [`login_path_line`] said, when it cannot be read.
pub(super) fn login_read<S: LineSink>(output: &Output<S>, login: LoginShell) -> Option<Login> {
    login_result(output, login).ok()
}

/// [`login_read`], `Err` with why the login shell could not be read in place of `None`.
fn login_result<S: LineSink>(output: &Output<S>, login: LoginShell) -> Result<Login, String> {
    login().inspect_err(|why| {
        // A note: the run goes on, and a client gone finds out at the next line.
        let _ = output.say(Stream::Err, GAT, &login_path_line(why));
    })
}

/// The run's git for `request`, holding the work lock `lock`, found along `login_path`, its lines said through
/// `output` and each step's group recorded in `<work>.pgid` under the run's job: the checkout's and the back commit's
/// alike, so both run with the same pins. A step is refused once the run's stop marker names its job, but for one that
/// writes the shared bare repository other than the back commit's push, which is refused at its spawn like any other
/// step.
pub(crate) fn run_git<'a, S: LineSink + 'static>(
    request: &'a Request<'_>,
    lock: &'a HeldLock,
    login_path: Option<&'a str>,
    output: &'a Arc<Output<S>>,
) -> RunGit<'a, S> {
    let record = GroupRecord::new(PathBuf::from(group_record(request.work)), request.job, lock).stoppable(request.work, request.job);
    RunGit::new(
        Git::of(&request.root, request.parent).along(login_path),
        request.lock,
        output,
        Some(record),
        GAT,
    )
}

/// How a run starts its heartbeat: [`heartbeat::start`], or a test's own.
type StartBeat = fn(Arc<dyn Forwarding>, Duration) -> io::Result<Pump>;

/// Where a run reads what its payload does not hold: the login shell's `PATH`, how its heartbeat starts, the input
/// the PC's outputs manifest follows the request line on, the drain's clock the run is admitted by, and how long it waits
/// for the work folder's lock and the tool restore's in place of their bounds (the latter [`tools::RESTORE_LOCK_WAIT`]),
/// `None` for those bounds.
pub(super) struct Sources<'i> {
    pub(super) login: LoginShell,
    pub(super) start: StartBeat,
    pub(super) input: &'i mut dyn BufRead,
    pub(super) drain: DrainSeams,
    pub(super) lock_wait: Option<Duration>,
}

/// [`prepared`] with no input past the request line and the heartbeat started with [`heartbeat::start`]: a test's
/// way to ready a run that asks for no outputs.
#[cfg(test)]
pub(super) fn prepare<'p, S: LineSink + 'static>(
    payload: &'p Payload,
    output: &Arc<Output<S>>,
    periods: Periods,
    login: LoginShell,
) -> Result<Ready<'p>, u8> {
    let sources = Sources {
        login,
        start: heartbeat::start,
        input: &mut io::empty(),
        drain: DrainSeams::default(),
        lock_wait: Some(Duration::ZERO),
    };
    prepared(payload, output, periods, sources)
}

/// How a run ends before its command, its lines said.
pub(crate) enum Unready {
    /// Refused, with [`REFUSED_STATUS`]: the PC runs the command itself.
    Refused,
    /// Ended with this status, a git step's own 75 among them.
    Ended(u8),
}

/// [`prepared`] once the work lock `lock` of `request` is held: the place the command runs in, the heartbeat's pump,
/// beating every `periods.heartbeat` once started with `sources`' `start`, the login shell's `PATH` and
/// `GATE_GODOT_ROOT` read from its `login`, the builder's `NuGet` scratch folder ([`nuget_scratch_for`](super::temp::nuget_scratch_for)) and the run's
/// temp folder ([`temp_for`](super::temp::temp_for)), both readied after the checks and before the tool restore, the temp folder alone removed
/// when a restore ends the run and the scratch folder never;
/// else how the run ends, refused or with a status, its lines said. A run with output globs reads the PC's manifest
/// from `sources`' `input` once the heartbeat has started and before the layout and the checkout, without waiting past
/// its newline, and prunes the old archives ([`RunOutputs::read`]); after the tool restore it lists the files under
/// the globs, under `OutputsFull` too ([`RunOutputs::list`]). A run without globs reads nothing past its request line.
fn locked<S: LineSink + 'static>(
    request: &Request<'_>,
    lock: &HeldLock,
    output: &Arc<Output<S>>,
    periods: Periods,
    Sources {
        login,
        start,
        input,
        lock_wait,
        ..
    }: Sources<'_>,
) -> Result<Placed, Unready> {
    let laying = request.laying();
    // Before the sweep, so a git an earlier run left running keeps its lock files.
    earlier_run_cleared(&laying, request.job).map_err(|not| not_laid_out(output, request, not))?;
    // Before the run's first git step, so no lock file an earlier run's ended git left fails it.
    swept(&laying).map_err(|not| not_laid_out(output, request, not))?;
    // Refused before the layout, so a payload naming a folder outside the work folder changes nothing there; the
    // earlier run's back ref goes, as the checkout's would, so the client finds none to fetch.
    let Some(place) = place_of(request.tree(), request.subfolder) else {
        said(output, &[&not_inside(request.subfolder)], USAGE_STATUS);
        let login_path = login_read(output, login).map(|login| login.path);
        let git = run_git(request, lock, login_path.as_deref(), output);
        back_refs_cleared(&git, &laying).map_err(|failed| Unready::Ended(failure(output, &failed)))?;
        return Err(Unready::Ended(USAGE_STATUS));
    };
    // A heartbeat that cannot start ends the heartbeats, never the run. On an error below the pump is dropped, which
    // tells it to stop, and the box exits right after.
    let pump = start(Arc::clone(output) as Arc<dyn Forwarding>, periods.heartbeat)
        .inspect_err(|error| {
            // A note: the run goes on, and a client gone finds out at the next line.
            let _ = output.say(Stream::Err, GAT, &gate_watchdog::start_failed_line(&error));
        })
        .ok();
    // Read while the heartbeat beats and before the layout and the checkout, so the client can take its time hashing
    // the PC's files.
    let mut outputs = request.outputs.as_ref().map(|asked| RunOutputs::read(asked, input, output));
    let fresh = layout_checked(&laying).map_err(|not| not_laid_out(output, request, not))?;
    let login = login_result(output, login);
    // Resolved before the tool and package restores, so a run whose Blender does not resolve restores nothing.
    let blender = resolved_blender(request.blender, login.as_ref().map_err(String::as_str));
    let (login_path, godot_root) = login.map_or((None, None), |login| (Some(login.path), login.godot_root));
    let git = run_git(request, lock, login_path.as_deref(), output);
    laid_out(&laying, &git, &fresh).map_err(|not| not_laid_out(output, request, not))?;
    inputs_matched(request, lock, output)?;
    // A note for the client's checkout lines: the run goes on, and a client gone finds out at the next line.
    let _ = output.say(Stream::Err, GAT, &checkout_start_line(request.nonce));
    let checking_out = Instant::now();
    let mut lfs = checked_out_said(request, &git, output)?;
    // A note as the start line is: the run goes on, and a client gone finds out at the next line.
    let _ = output.say(Stream::Err, GAT, &checkout_done_line(request.nonce, checking_out.elapsed().as_secs_f64()));
    // From here every way out lets the run's LFS state go first, as the checkout's failures do, a removal that fails
    // said; `Drop` is only the unwind's backstop.
    if !place.is_dir() {
        lfs_let_go(&mut lfs, output);
        let line = format!("gate: remote subfolder {} does not exist in the snapshot", escaped(request.subfolder));
        return Err(Unready::Ended(said(output, &[&line], USAGE_STATUS)));
    }
    // A link the snapshot holds may lead the place out of the work folder, which only the checkout shows.
    if !inside_work(request.tree(), &place) {
        lfs_let_go(&mut lfs, output);
        return Err(Unready::Ended(said(output, &[&not_inside(request.subfolder)], USAGE_STATUS)));
    }
    let (nuget_scratch, mut temp) = folders_for(request, output).inspect_err(|_| lfs_let_go(&mut lfs, output))?;
    let along = restore_along(request, &place, login_path.as_deref(), &nuget_scratch, temp.as_ref());
    venvs_cleared(request, &git, output);
    let locks = tools::Locks {
        work: lock,
        restore: lock_bound(pump.is_some(), periods, lock_wait.unwrap_or(tools::RESTORE_LOCK_WAIT)),
    };
    // A Blender that did not resolve skips the restores: the command then says why and ends 127 before it starts.
    let restored = if blender.is_err() {
        Ok(())
    } else {
        tools::update(request, &place, &locks, along, output)
            .and_then(|()| tools::update_pre(request, &place, lock, along, output))
            .and_then(|()| packages::update(request, &place, lock, along, &git, output))
    };
    restored.inspect_err(|_| restore_failed(&mut temp, &mut lfs, output))?;
    if let (Some(asked), Some(outputs)) = (&request.outputs, outputs.as_mut()) {
        outputs.list(asked, Path::new(request.tree()), output);
    }
    Ok(Placed {
        place,
        pump,
        login_path,
        godot_root,
        blender,
        temp,
        nuget_scratch,
        outputs,
        lfs,
    })
}

/// What the restores of `request` ([`locked`]), whose command starts in `place`, are found along: the login shell's
/// `PATH` `login_path` and the run's temp folder `temp` as their `TMPDIR`, when there are, and the builder's `NuGet`
/// scratch folder `scratch`, with no Godot, no ceiling and no Blender, as each restore removes every blender name from
/// what it inherits.
fn restore_along<'a>(
    request: &'a Request<'_>,
    place: &'a Path,
    login_path: Option<&'a str>,
    scratch: &'a str,
    temp: Option<&'a RunTemp>,
) -> Along<'a> {
    Along {
        folder: place,
        path: login_path,
        tmp: temp.map(RunTemp::tmpdir),
        nuget_scratch: Some(scratch),
        godot: Godot::Unchosen,
        blender: None,
        blender_names: &request.blender_names,
        ceiling: None,
    }
}

/// The run's LFS state `lfs` closed ([`RunLfs::close`]) on a way out of [`locked`] after its checkout, as
/// [`checked_out`](super::checkout::checked_out) closes it on its own failures: each scratch folder removed, a removal that fails noted.
pub(super) fn lfs_let_go<S: LineSink>(lfs: &mut RunLfs, output: &Output<S>) {
    lfs.close(&mut |line| noted(output, GAT, line));
}

/// What a restore that ends the run leaves of [`locked`]'s work cleaned up: the run's temp folder `temp` removed
/// ([`temp_removed`]), then its LFS state `lfs` closed ([`lfs_let_go`]).
fn restore_failed<S: LineSink>(temp: &mut Option<RunTemp>, lfs: &mut RunLfs, output: &Output<S>) {
    if let Some(temp) = temp.take() {
        temp_removed(temp, output);
    }
    lfs_let_go(lfs, output);
}

/// What [`locked`] readies for the command: its place, the heartbeat's pump, the login shell's `PATH` and
/// `GATE_GODOT_ROOT`, the run's Blender as it resolved ([`resolved_blender`]), the run's temp folder, its outputs as
/// they stand before the command, and its LFS content.
struct Placed {
    place: PathBuf,
    pump: Option<Pump>,
    login_path: Option<String>,
    godot_root: Option<String>,
    blender: Result<Option<String>, String>,
    temp: Option<RunTemp>,
    nuget_scratch: String,
    outputs: Option<RunOutputs>,
    lfs: RunLfs,
}

/// Checks the run's `InputsDigest`, when it has one, against the work folder's inputs record and the copies it holds,
/// and rewrites each tree's exclude file from it ([`inputs::unmatched`]), once the work folder is laid out and before
/// the checkout: the work folder's own for one repo, each of a pair's trees', the main repo's first, for a pair. A
/// record missing, unreadable, of another digest or naming a path below no tree, a copy changed or gone, or an exclude
/// file that cannot be written refuses the run `inputs`, its tag and line said together, so the PC runs the command
/// itself. The exclude files are written only while the work lock `lock` is shown still held; else the run fails with
/// status 1, its line said, as its other record writes do. A folder moved aside from an exclude file's name is said and
/// the run goes on.
pub(super) fn inputs_matched<S: LineSink>(request: &Request<'_>, lock: &HeldLock, output: &Output<S>) -> Result<(), Unready> {
    let Some(sent) = request.inputs_digest else {
        return Ok(());
    };
    let trees: Vec<&str> = request.repos().filter_map(|repo| repo.name.as_deref()).collect();
    match inputs::unmatched(request.work, &trees, sent, lock) {
        Ok(moved_aside) => {
            for line in moved_aside {
                // A note: the run goes on, and a client gone finds out at the next line.
                let _ = output.say(Stream::Err, GAT, &line);
            }
            Ok(())
        }
        Err(Unmatched::Inputs(why)) => {
            let line = format!(
                "gate: remote inputs of work folder {} are not the ones sent: {}",
                request.key,
                escaped(&why)
            );
            refused(output, request, Refusal::Inputs, &line);
            Err(Unready::Refused)
        }
        Err(Unmatched::LockLost(why)) => {
            let line = if trees.is_empty() {
                format!("gate: remote could not write {}/.git/info/exclude: {why}", request.work)
            } else {
                format!(
                    "gate: remote could not write the exclude files of the pair's trees in {}: {why}",
                    request.work
                )
            };
            Err(Unready::Ended(said(output, &[&line], FAILED_STATUS)))
        }
    }
}

/// The run of `request`, from `payload`, passed through the drain ([`drain::passed`]) as the session `payload` names,
/// with its command's words joined by spaces and its job, the drain's clock as `seams` set it: the guard, held until the
/// run ends. A line the drain said, a drain moved aside, is said stamped `gat`. Else the status the run ends on, its
/// lines said: a refusal's `drain` tag, place and barrier lines, bare, and [`REFUSED_STATUS`]; a drain lock another
/// process held past its retry, the `busy` tag and [`gate_wire::drain::builder_busy_line`], bare, and
/// [`REFUSED_STATUS`]; a drain that could not be read or written fails the run as a lock that could not be taken does,
/// its back commits never made.
fn admitted<S: LineSink>(payload: &Payload, request: &Request<'_>, seams: &BoxSeams, output: &Output<S>) -> Result<drain::Admitted, u8> {
    let command = request.command.join(" ");
    let mut console = Console::captured();
    let passed = drain::passed(&request.root, payload, Some((&command, request.job)), seams, &mut console);
    for line in &console.err {
        // A note: the run goes on, and a client gone finds out at the next line.
        let _ = output.say(Stream::Err, GAT, line);
    }
    passed.map_err(|unpassed| match unpassed {
        Unpassed::Usage(line) => said(output, &[&line], USAGE_STATUS),
        Unpassed::Failed(why) => back_commits_failed(output, request, said(output, &[&drain::failed_line(&why)], FAILED_STATUS)),
        Unpassed::Busy(why) => {
            let tag = refused_line(request.nonce, Refusal::Busy);
            said_as(
                output,
                &[(Stamp::Bare, &tag), (Stamp::Bare, &gate_wire::drain::builder_busy_line(&why))],
                REFUSED_STATUS,
            )
        }
        Unpassed::Refused(refused) => {
            let tag = refused_line(request.nonce, Refusal::Drain);
            let [place, barrier] = refused_lines(refused);
            said_as(
                output,
                &[(Stamp::Bare, &tag), (Stamp::Bare, &place), (Stamp::Bare, &barrier)],
                REFUSED_STATUS,
            )
        }
    })
}

/// Holds the builder slot, or for a critical run the whole builder, of the run of `request`, from `payload`, admitted as the session `payload` names
/// ([`slots::run_taken`]), the drain's clock as `seams` set it: what the session now holds. A line it said, a
/// count file that cannot be read or a drain moved aside, is said stamped `gat`. Else the status the run ends on, its
/// lines said: refused, the refusal's tag and line, bare, and [`REFUSED_STATUS`]; a drain lock another
/// process held past its retry, the `busy` tag and [`gate_wire::drain::builder_busy_line`], bare, and
/// [`REFUSED_STATUS`]; a slot pool that could not be read or written fails the run as a drain that could not be, its back
/// commits never made.
pub(super) fn slot_taken<S: LineSink>(payload: &Payload, request: &Request<'_>, seams: &BoxSeams, output: &Output<S>) -> Result<Taken, u8> {
    let command = request.command.join(" ");
    let mut console = Console::captured();
    let taken = slots::run_taken(&request.root, payload, (&command, request.job), seams, &mut console);
    for line in &console.err {
        // A note: the run goes on, and a client gone finds out at the next line.
        let _ = output.say(Stream::Err, GAT, line);
    }
    taken.map_err(|untaken| match untaken {
        Untaken::Refused(refusal, line) => {
            let tag = refused_line(request.nonce, refusal);
            said_as(output, &[(Stamp::Bare, &tag), (Stamp::Bare, &line)], REFUSED_STATUS)
        }
        Untaken::Busy(why) => {
            let tag = refused_line(request.nonce, Refusal::Busy);
            said_as(
                output,
                &[(Stamp::Bare, &tag), (Stamp::Bare, &gate_wire::drain::builder_busy_line(&why))],
                REFUSED_STATUS,
            )
        }
        Untaken::Failed(why) => back_commits_failed(output, request, said(output, &[&slots::failed_line(&why)], FAILED_STATUS)),
    })
}
