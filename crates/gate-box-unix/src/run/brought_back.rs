//! What a run brings back at each of its ends: its back commits and its outputs pack.

use std::cell::{Cell, RefCell};
use std::fs;
use std::io::{self, BufRead};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gate_inputs::failure::Caps;
use gate_inputs::manifest::{Listing, Manifest};
use gate_wire::{BACK_COMMITS_FAILED, BoxKill, back_commits_line, back_none_line, escaped};

use crate::back::{self, BackFailed};
use crate::command::Launch;
use crate::console::{GAT, LineSink, Output, Stamp};
use crate::cross;
use crate::git::CLOSED_STATUS;
use crate::lines::{CommandEnd, FAILED_STATUS};
use crate::outputs::{self, Asked};

use super::asked::Request;
use super::commanded::{Crossed, cross_built, cross_ended, parked};
use super::layout::run_stopped;
use super::readying::Ready;
use super::{Watches, back_commits_failed, failure, said, said_as};

/// A run's outputs as they stand before its command, as the Windows box's `RunOutputs` holds them: the PC's manifest
/// or why it could not be read, said only once the command has passed, and the listing of the files under the globs
/// taken before the command, under `OutputsFull` too, `None` when it could not be taken.
pub struct RunOutputs {
    /// The PC's manifest, or why it could not be read.
    pub manifest: Result<Manifest, String>,
    /// The listing taken before the command; `None` until then and when it could not be taken.
    pub listing: Option<Listing>,
}

impl RunOutputs {
    /// Reads the PC's manifest from `input`, up to its first newline ([`outputs::read_manifest`]), then removes the
    /// output folder's old archives ([`outputs::prune`]), saying each line through `output`.
    pub(super) fn read<S: LineSink>(asked: &Asked<'_>, input: &mut dyn BufRead, output: &Output<S>) -> RunOutputs {
        let manifest = outputs::read_manifest(input);
        for line in outputs::prune(asked, SystemTime::now()) {
            noted(output, GAT, &line);
        }
        RunOutputs { manifest, listing: None }
    }

    /// Takes the listing of the files under `asked`'s globs in `work` ([`outputs::listing`]), saying through `output`
    /// that it could not be taken.
    pub(super) fn list<S: LineSink>(&mut self, asked: &Asked<'_>, work: &Path, output: &Output<S>) {
        let (listing, line) = outputs::listing(asked, work);
        if let Some(line) = line {
            noted(output, GAT, &line);
        }
        self.listing = listing;
    }
}

/// What a run's packs leave for its last step ([`cut_ended`]).
#[derive(Default)]
pub(super) struct Packs {
    /// Whether the failed run's set of a cut run was packed, or its pack tried ([`cut_brought_back`]): it is made once.
    cut: Cell<bool>,
    /// The last pack that did not fail, whether or not it wrote an archive, held under its pack's shared lock until the
    /// run's end, so one whose client went after it is replaced by the failed run's set before an `outputs` call can
    /// send it ([`brought_back`], [`cut_once`], [`run_reading`](super::commanded::run_reading)). A pack whose archive is gone after its trim, removed
    /// over the budget among them, is not kept; one whose trim failed with its archive still there is.
    pub(super) kept: RefCell<Option<outputs::Brought>>,
}

/// The status the run `ready`, whose command ended as `end` and whose run gave `status`, ends on: the one place a
/// started command's gone client is ruled (decision 1), after every other step. With the client there, `status`. With
/// it gone, or a command cut ([`CommandEnd::Cut`]): a ceiling kill keeps its own status, 124, and packs nothing more
/// (GATE-827), and a command that never started keeps its own; a runner failure, or a kill whose client went before
/// its lines, packs nothing, as its group may still be there or the work lock lost, and ends closed; any other end has
/// its failed run's set packed once ([`cut_once`]), for the PC's later `outputs` call and with no time margin, as the
/// PC has already cut the call, and ends closed, [`CLOSED_STATUS`]. The pack kept to here ([`Packs::kept`]) stays held
/// unless a cut replaced it: the run's end rules again with it held, then lets it go ([`run_reading`](super::commanded::run_reading)).
pub(super) fn cut_ended<S: LineSink + 'static>(ready: &Ready<'_>, output: &Arc<Output<S>>, watches: &Watches, end: CommandEnd, status: u8) -> u8 {
    if !output.client_gone() && end != CommandEnd::Cut {
        return status;
    }
    match end {
        CommandEnd::Killed(_) | CommandEnd::NotStarted => status,
        CommandEnd::Failed | CommandEnd::Gone => CLOSED_STATUS,
        CommandEnd::Exited(_) | CommandEnd::Signalled(_) | CommandEnd::Cut => cut_once(ready, output, watches),
    }
}

/// The failed run's set of the cut run `ready` packed, unless it was already ([`Packs::cut`]): the run's kept pack
/// ([`Packs::kept`]) removed first and the set packed in its place ([`discarded_for_cut`]), else, with none kept, one
/// the trim already removed among them, the set packed ([`cut_brought_back`]); the closed status.
fn cut_once<S: LineSink + 'static>(ready: &Ready<'_>, output: &Arc<Output<S>>, watches: &Watches) -> u8 {
    if ready.packs.cut.get() {
        return CLOSED_STATUS;
    }
    let kept = ready.packs.kept.take();
    match (kept, &ready.request.outputs) {
        (Some(brought), Some(asked)) => discarded_for_cut(ready, (asked, brought), output, watches),
        _ => cut_brought_back(ready, output, watches),
    }
}

/// Packs the failed run's set of the run `ready`, whose command started and whose client then went: its test reports
/// and failure outputs as a failed command's are ([`Asked::failed_run`] under [`Caps::BUILT_IN`]), whatever the
/// command's status, with no back commit left out, then the output folder trimmed to `watches`' budget, both whatever
/// the client, for the PC's `outputs` call that waits for it ([`packed_said`], [`trimmed`]). Nothing for a run that
/// asks for no outputs or whose failed run set is empty. The run ends as a closed connection, [`CLOSED_STATUS`],
/// whatever the pack gives. Made once a run ([`Packs::cut`]): a pack's cut ([`gone_pack`]) and the run's last step
/// ([`cut_once`]) call it.
fn cut_brought_back<S: LineSink + 'static>(ready: &Ready<'_>, output: &Arc<Output<S>>, watches: &Watches) -> u8 {
    ready.packs.cut.set(true);
    if let (Some(asked), Some(read)) = (&ready.request.outputs, &ready.outputs)
        && let Some(reports) = asked.failed_run(Caps::BUILT_IN)
        && let Ok(brought) = packed_said(ready, (&reports, read), Ok(Vec::new()), output, watches)
    {
        // A cut run ends closed, so the trim's own status is only said, to no one.
        let _ = trimmed(&reports, &brought, output, watches);
    }
    CLOSED_STATUS
}

/// Whether a command the box killed for `kill`, in a run whose verb started at `started` under the payload's ceiling
/// of `ceiling` seconds, has its failure outputs packed, as the Windows box's `pack_after_kill` rules: only for a
/// ceiling kill (tagged `timed-out`), and only while at least the larger of 60 s and the ceiling remains before the
/// box's estimate of the PC's backstop of the run call, five ceilings and 60 s from `started`, so the PC's backstop
/// never cuts the call during the pack.
pub(super) fn pack_after_kill(kill: BoxKill, started: Instant, ceiling: Option<u64>) -> bool {
    let Some(ceiling) = ceiling.map(Duration::from_secs) else {
        return false;
    };
    let minute = Duration::from_secs(60);
    let backstop = ceiling.saturating_mul(5).saturating_add(minute);
    kill == BoxKill::TimedOut && started.elapsed().saturating_add(ceiling.max(minute)) <= backstop
}

/// Packs the test reports and failure outputs of the run `ready`, whose command the box killed at its ceiling, as a
/// failed command's are ([`Asked::failed_run`] under [`Caps::BUILT_IN`], [`brought_back`]), with no back commit to
/// leave out, the output folder trimmed to `watches`' budget; nothing, and no line, for a run that asks for no outputs
/// or whose failed run set is empty. The run ends killed whatever the pack gives or the client does: a client gone at
/// the pack is ruled by [`gone_pack`], one gone later by the run's last step ([`cut_ended`]). Only a kill
/// [`pack_after_kill`] allows comes here.
pub(super) fn killed_brought_back<S: LineSink + 'static>(ready: &Ready<'_>, output: &Arc<Output<S>>, watches: &Watches) {
    if let (Some(asked), Some(read)) = (&ready.request.outputs, &ready.outputs)
        && let Some(reports) = asked.failed_run(Caps::BUILT_IN)
    {
        // A killed command ends killed, so the pack's own status is only said.
        let _ = brought_back(ready, (&reports, read), None, output, watches, Packing::Killed);
    }
}

/// The status of the run `ready` a `box stop` marked, whose command ended by itself with `status` or whose back commit the
/// stop cut short: `status`, or [`FAILED_STATUS`] when it was 0, with no back commit and no cross build; a pair run says
/// [`BACK_COMMITS_FAILED`], and the failed run's set is packed as a failed command's is ([`failed_set_packed`]).
pub(super) fn stopped_brought_back<S: LineSink + 'static>(ready: &Ready<'_>, output: &Arc<Output<S>>, status: u8, watches: &Watches) -> u8 {
    let status = if status == 0 { FAILED_STATUS } else { status };
    let status = back_commits_failed(output, &ready.request, status);
    failed_set_packed(ready, output, None, watches);
    status
}

/// Packs the failed run's set of the run `ready` ([`Asked::failed_run`] under [`Caps::BUILT_IN`]), the main repo's back
/// commit `main` left out only for a run no stop marker names, as a marked run's git steps are refused; its own status
/// is only said. Nothing for a run that asks for no outputs or whose failed run set is empty.
fn failed_set_packed<S: LineSink + 'static>(ready: &Ready<'_>, output: &Arc<Output<S>>, main: Option<&str>, watches: &Watches) {
    let (Some(asked), Some(read)) = (&ready.request.outputs, &ready.outputs) else {
        return;
    };
    let Some(reports) = asked.failed_run(Caps::BUILT_IN) else {
        return;
    };
    let main = if run_stopped(&ready.request) { None } else { main };
    // The run ends on its own status, so the pack's own is only said.
    let _ = brought_back(ready, (&reports, read), main, output, watches, Packing::Failed);
}

/// Whether the command that ended as `end` reached an end of its own, an exit or a signal the box did not send, which
/// alone is followed by a back commit: one the box killed for its ceiling or backstop, whose client is gone, that never
/// started or that the box could not see to its end makes none, as the PC applies nothing of it; one the box killed at
/// its ceiling early enough still has its failure outputs packed ([`killed_brought_back`], [`pack_after_kill`]), and
/// one cut once it started has its failed run's set packed by the run's last step ([`cut_ended`]). A `box stop`'s
/// `SIGTERM` reads as any other signal here; what tells a stopped run, whose command makes no back commit either, is
/// its stop marker ([`run_stopped`]), looked at beside this ([`commanded`](super::commanded::commanded)).
pub(super) fn of_its_own(end: CommandEnd) -> bool {
    matches!(end, CommandEnd::Exited(_) | CommandEnd::Signalled(_))
}

/// The status of the run `ready`, whose command ended with `status`, once its back commits were made and pushed
/// ([`back::back_commit`]): `status`, a pair run saying each repo's commit on one line ([`back_commits_line`]); a back
/// commit that failed says, on a pair run, [`BACK_COMMITS_FAILED`], then `gate: remote sync-back failed: <why>`, and
/// gives [`FAILED_STATUS`] for a command that exited 0, else `status`. Once the back commits are pushed, a command
/// that exited 0 with output globs has its cross build run, when the payload asks for one, as `launch` started the
/// command ([`cross_built`]), then its outputs brought back ([`brought_back`]), which gives its status; a failed
/// command has only its test reports and failure outputs brought back ([`Asked::failed_run`] under
/// [`Caps::BUILT_IN`]), with no cross build, and ends on its own status whatever the pack gives, and one with no glob
/// naming a `TestResults` folder, a failed sync-back or a cross build that did not pass packs nothing. A command the
/// box killed never reaches here: its failure outputs are packed with no back commit ([`killed_brought_back`]), nor does
/// one of a run already marked by a `box stop` ([`stopped_brought_back`]), which also ends a run marked during its back
/// commit; one marked after it ends failed, its failed run's set packed, or on its cross build's stopped look
/// ([`outputs_brought`]). A
/// client gone at a pack is ruled there ([`brought_back`]); one gone at any other point, during the back commit or the
/// cross build among them, has the failed run's set packed, after the line of a back commit that failed, and the run's
/// status set, by the run's last step ([`cut_ended`]).
pub(super) fn synced_back<S: LineSink + 'static>(
    ready: &Ready<'_>,
    output: &Arc<Output<S>>,
    status: u8,
    watches: &Watches,
    launch: &Launch<'_>,
) -> u8 {
    let commits = match back_committed(ready, output, status, watches) {
        Ok(commits) => commits,
        Err(ended) => return ended,
    };
    commits_said(&ready.request, &commits, output, status);
    let main = commits.first().and_then(Option::as_deref);
    outputs_brought(ready, output, (status, main), watches, launch)
}

/// The back commits of the run `ready`, whose command ended with `status`, made and pushed ([`back::back_commit`]);
/// else the status the run ends on, its lines said: a failure as the client went, said to no one; a step that failed
/// says, on a pair run, [`BACK_COMMITS_FAILED`], then `gate: remote sync-back failed: <why>`, and gives
/// [`FAILED_STATUS`] for a command that exited 0, else `status`. A step that failed once a `box stop` marked the run says
/// no sync-back line and ends the run as a stopped one ([`stopped_brought_back`]). A client gone has the failed run's
/// set packed after these lines, by the run's last step ([`cut_ended`]).
fn back_committed<S: LineSink + 'static>(
    ready: &Ready<'_>,
    output: &Arc<Output<S>>,
    status: u8,
    watches: &Watches,
) -> Result<Vec<Option<String>>, u8> {
    let request = &ready.request;
    match back::back_commit(ready, output) {
        Ok(commits) => Ok(commits),
        // Said to no one: the client is gone.
        Err(BackFailed::Gone(failed)) => Err(failure(output, &failed)),
        Err(BackFailed::Step(_)) if run_stopped(request) => Err(stopped_brought_back(ready, output, status, watches)),
        Err(BackFailed::Step(why)) => {
            let failed = if status == 0 { FAILED_STATUS } else { status };
            let line = format!("gate: remote sync-back failed: {why}");
            let lines: &[&str] = if request.siblings.is_empty() {
                &[&line]
            } else {
                &[BACK_COMMITS_FAILED, &line]
            };
            Err(said(output, lines, failed))
        }
    }
}

/// Says the back commits `commits` of `request`: a pair run's on one line ([`back_commits_line`]), and the line
/// [`back_none_line`] names, bare, for a run of one repo whose command left the tree as the snapshot had it.
fn commits_said<S: LineSink>(request: &Request<'_>, commits: &[Option<String>], output: &Output<S>, status: u8) {
    if !request.siblings.is_empty() {
        let named: Vec<(&str, Option<&str>)> = request
            .repos()
            .zip(commits)
            .map(|(repo, commit)| (repo.name.as_deref().unwrap_or_default(), commit.as_deref()))
            .collect();
        said(output, &[&back_commits_line(&named)], status);
    } else if commits.first().is_none_or(Option::is_none) {
        // Nothing for the PC to bring back.
        let line = back_none_line(request.nonce);
        said_as(output, &[(Stamp::Bare, &line)], status);
    }
}

/// The status of the run `ready`, whose command ended with `status` and whose main repo's back commit is `main`, once
/// its outputs are brought back: a command that failed, or a command that passed whose run a `box stop` marked and
/// which asks for no cross build, ends before any cross build with the failed run's set packed ([`failed_end`]); a
/// passing command's cross build runs first ([`cross_built`]), then its outputs ([`brought_back`]); a cross build whose
/// end leaves 0 for a run now marked gives [`FAILED_STATUS`] ([`cross_ended`]); `status` for a run asking for no outputs.
fn outputs_brought<S: LineSink + 'static>(
    ready: &Ready<'_>,
    output: &Arc<Output<S>>,
    (status, main): (u8, Option<&str>),
    watches: &Watches,
    launch: &Launch<'_>,
) -> u8 {
    let request = &ready.request;
    if let Some(ended) = failed_end(ready, output, (status, main), watches) {
        return ended;
    }
    let (Some(asked), Some(read)) = (&request.outputs, &ready.outputs) else {
        return status;
    };
    match request.cross.as_ref().map(|cross| cross_built(launch, cross, output)) {
        None | Some(Crossed::Passed) => {
            if let Some(park) = watches.park_pack.as_deref() {
                parked(park, output);
            }
            brought_back(ready, (asked, read), main, output, watches, Packing::Passed)
        }
        Some(Crossed::Ended(ended)) => cross_ended(request, ended),
        Some(Crossed::Gone) => CLOSED_STATUS,
    }
}

/// Whether the run `ready`, whose command ended with `status` and whose main repo's back commit is `main`, ends before
/// any cross build with the failed run's set packed ([`failed_set_packed`]), and the status it ends on: a command that
/// failed, or a command that passed whose run a `box stop` marked and which asks for no cross build. `None` while the
/// run goes on, to its cross build and its outputs.
fn failed_end<S: LineSink + 'static>(
    ready: &Ready<'_>,
    output: &Arc<Output<S>>,
    (status, main): (u8, Option<&str>),
    watches: &Watches,
) -> Option<u8> {
    let request = &ready.request;
    let stopped = status == 0 && run_stopped(request);
    if status == 0 && !stopped {
        return None;
    }
    if stopped && request.cross.is_some() {
        return None;
    }
    failed_set_packed(ready, output, main, watches);
    Some(if stopped { FAILED_STATUS } else { status })
}

/// The status of the run `ready` once its outputs `asked`, a passing command's or a failed one's test reports, read
/// before the command as `read`, are brought back from the main repo's tree alone, as the Windows box's `RunOutputs`
/// brings them: the paths the main repo's back commit `main` changes read first ([`back::back_paths`]), none without
/// one, and left out; then the pack ([`outputs::bring_back`]), its skipped line, when there is one, and its
/// `gate-remote-outputs:` line said; then, when it wrote an archive, the output folder trimmed to `watches`' budget
/// ([`outputs::trim`]), each line said, the archive held under its pack's lock through the trim and on to the run's last
/// step ([`Packs::kept`]). 0, or [`FAILED_STATUS`] with [`outputs::not_brought_back`]'s line when the outputs are not
/// brought back, but 0 when a cross build's set is refused for a program the PC cannot run, which leaves the passing
/// command's status. A client gone before or while the paths are read ([`skip_read`]), or found gone after the pack,
/// is ruled here by `packing` ([`gone_pack`]); one that goes later, and the run's status once its client went, are
/// the run's last step's ([`cut_ended`]). `watches`' pack delay stands in for a slow pack.
pub(super) fn brought_back<S: LineSink + 'static>(
    ready: &Ready<'_>,
    (asked, read): (&Asked<'_>, &RunOutputs),
    main: Option<&str>,
    output: &Arc<Output<S>>,
    watches: &Watches,
    packing: Packing,
) -> u8 {
    // Decide, pack, decide again, trim.
    let skip = skip_read(ready, main, output);
    match gone_pack(packing, output) {
        Some(GonePack::Cut) => return cut_brought_back(ready, output, watches),
        Some(GonePack::Closed) => return CLOSED_STATUS,
        None => {}
    }
    let packed = packed_said(ready, (asked, read), skip, output, watches);
    match (gone_pack(packing, output), packed) {
        (None, Ok(brought)) => {
            #[cfg(feature = "test-seams")]
            if let Some(park) = watches.park_trim.as_deref() {
                parked(park, output);
            }
            let status = trimmed(asked, &brought, output, watches);
            // Held to the run's end, which puts the failed run's set in its place for a client gone meanwhile, while
            // its archive may still be at its name, whatever the trim gave. One whose archive is gone (`NotFound`),
            // removed by the trim over the budget or gone any other way, is not held: a cut packs the failed run's set
            // with nothing to discard. Any other error of the look keeps it held. A plain look at the name: the box
            // owns the output folder.
            let gone = brought.wrote_archive()
                && matches!(
                    fs::symlink_metadata(Path::new(asked.folder).join(&asked.archive)),
                    Err(error) if error.kind() == io::ErrorKind::NotFound
                );
            *ready.packs.kept.borrow_mut() = (!gone).then_some(brought);
            status
        }
        (None, Err(status)) => status,
        (Some(GonePack::Cut), Ok(brought)) => discarded_for_cut(ready, (asked, brought), output, watches),
        // A pack that failed as the client went still leaves the failed run's set for the PC.
        (Some(GonePack::Cut), Err(_)) => cut_brought_back(ready, output, watches),
        (Some(GonePack::Closed), _) => CLOSED_STATUS,
    }
}

/// What a client gone does to a pack ([`gone_pack`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GonePack {
    /// The run is cut: any pack already written is removed, and the failed run's set is packed with nothing left out
    /// and no git read, then trimmed ([`cut_brought_back`], [`discarded_for_cut`]).
    Cut,
    /// The run ends with nothing more packed or trimmed.
    Closed,
}

/// The one rule for a pack of `packing` whose client is found gone, before its pack or after it: `None` while the
/// client is there. A started command's own pack, a passing or a failed one's, is cut; a ceiling kill's packs nothing
/// more (GATE-827). A client gone after the last look here is the run's last step's to rule ([`cut_ended`]).
fn gone_pack<S: LineSink>(packing: Packing, output: &Output<S>) -> Option<GonePack> {
    if !output.client_gone() {
        return None;
    }
    Some(match packing {
        Packing::Passed | Packing::Failed => GonePack::Cut,
        Packing::Killed => GonePack::Closed,
    })
}

/// The paths the main repo's back commit `main` changes, which a pack leaves out ([`back::back_paths`]), none
/// without one, or why they could not be read. A client already gone is never read for, so a cut run makes no git
/// read; what is read for a client that goes meanwhile is ruled by [`gone_pack`].
fn skip_read<S: LineSink + 'static>(ready: &Ready<'_>, main: Option<&str>, output: &Arc<Output<S>>) -> Result<Vec<String>, String> {
    let commit = match main {
        Some(commit) if !output.client_gone() => commit,
        _ => return Ok(Vec::new()),
    };
    // Read after the push and only for outputs, so failing to read them fails the outputs, never the sync-back.
    match back::back_paths(ready, output, commit) {
        Ok(paths) => Ok(paths),
        Err(BackFailed::Gone(failed)) => {
            // Said to no one: the client is gone, and the pack is cut.
            let _ = failure(output, &failed);
            Ok(Vec::new())
        }
        Err(BackFailed::Step(why)) => Err(why),
    }
}

/// A started command's pack `brought` of `asked`, made as its client went: the PC has no back commit, so it never
/// fetches a set built against one. The archive is removed, a removal that fails said to no one, and the failed run's
/// set packed in its place ([`cut_brought_back`]); the closed status.
fn discarded_for_cut<S: LineSink + 'static>(
    ready: &Ready<'_>,
    (asked, brought): (&Asked<'_>, outputs::Brought),
    output: &Arc<Output<S>>,
    watches: &Watches,
) -> u8 {
    if let Err(error) = outputs::discarded(asked, brought) {
        let line = format!(
            "gate: remote could not remove the outputs archive {}: {}",
            asked.archive,
            escaped(&error.to_string())
        );
        noted(output, GAT, &line);
    }
    cut_brought_back(ready, output, watches)
}

/// What a pack brings back, which rules what a client found gone does to it ([`brought_back`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Packing {
    /// A passing command's outputs, its back commit's paths left out: cut once its client goes ([`gone_pack`]).
    Passed,
    /// A failed command's test reports and failure outputs, its back commit's paths left out: cut once its client goes
    /// ([`gone_pack`]).
    Failed,
    /// The failure outputs of a command the box killed at its ceiling: a client gone before the pack or before the trim
    /// has nothing more packed or trimmed, and the run ends with the kill's own status, 124 ([`gone_pack`]).
    Killed,
}

/// The pack of `asked` from the main repo's tree of the run `ready`, read before the command as `read`, leaving out
/// `skip` or failing for why the back commit's paths could not be read ([`outputs::bring_back`]), each of its lines
/// said; else the status the run's outputs end on, their line said: [`FAILED_STATUS`] for outputs not brought back, 0
/// for a cross build's set refused for a program the PC cannot run, which leaves the passing command's status.
fn packed_said<S: LineSink + 'static>(
    ready: &Ready<'_>,
    (asked, read): (&Asked<'_>, &RunOutputs),
    skip: Result<Vec<String>, String>,
    output: &Arc<Output<S>>,
    watches: &Watches,
) -> Result<outputs::Brought, u8> {
    let work = Path::new(ready.request.tree());
    let packed = skip.and_then(|skip| outputs::bring_back(asked, &read.manifest, read.listing.as_ref(), work, (&skip, watches.pack_delay)));
    let brought = match packed {
        Ok(brought) => brought,
        Err(reason) => return Err(said(output, &[&outputs::not_brought_back(&reason)], FAILED_STATUS)),
    };
    if let Some(refused) = &brought.refused {
        return Err(said(output, &[refused, &outputs::not_brought_back(cross::REFUSED_REASON)], 0));
    }
    if let Some(skipped) = &brought.skipped {
        noted(output, GAT, skipped);
    }
    for left in &brought.left {
        noted(output, GAT, left);
    }
    if let Some(size) = &brought.size {
        noted(output, Stamp::Bare, size);
    }
    noted(output, Stamp::Bare, &brought.line);
    Ok(brought)
}

/// The status of a run once the pack `brought` of `asked` is done: 0 when it wrote no archive; else the output folder
/// trimmed to `watches`' budget ([`outputs::trim`]) whatever the client, `brought` holding the archive under its pack's
/// lock through the trim, so no other run's trim removes it, each line said; then [`FAILED_STATUS`] with
/// [`outputs::not_brought_back`]'s line when the outputs are not brought back, else 0. A client gone is the run's last
/// step's to rule ([`cut_ended`]).
fn trimmed<S: LineSink>(asked: &Asked<'_>, brought: &outputs::Brought, output: &Output<S>, watches: &Watches) -> u8 {
    if !brought.wrote_archive() {
        return 0;
    }
    let trimmed = outputs::trim(asked, watches.budget);
    for line in &trimmed.lines {
        noted(output, GAT, line);
    }
    match &trimmed.reason {
        Some(reason) => said(output, &[&outputs::not_brought_back(reason)], FAILED_STATUS),
        None => 0,
    }
}

/// Says `line` on stderr as `stamp` says, unless the client is gone: a line the run goes on past.
pub(super) fn noted<S: LineSink>(output: &Output<S>, stamp: Stamp, line: &str) {
    said_as(output, &[(stamp, line)], 0);
}
