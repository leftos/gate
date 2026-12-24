//! Back commits and outputs packing.

use std::io;
use std::path::Path;
use std::sync::PoisonError;
use std::time::{Duration, SystemTime};

use gate_router::escaped;
use gate_wire::BACK_COMMITS_FAILED;

use crate::boxside::outputs::{self, Asked};
use crate::boxside::preflight::Failed;
use crate::boxside::run::{Beat, CLOSED_STATUS, FAILED_STATUS, REFUSED_STATUS, Request, WorkGit, cut, wait_for_path};
use crate::boxside::stamping;
use crate::console::Console;
use crate::outputs::manifest::{Listing, Manifest};
use crate::remote::{Refusal, refused_line};

#[cfg(doc)]
use crate::boxside::run::client_gone;

/// A run's outputs step as it goes: what the run asks for, the PC's manifest or why it could not be read, and the
/// listing taken before the command, `None` until then and when it could not be taken.
pub(super) struct RunOutputs<'a> {
    asked: &'a Asked<'a>,
    manifest: Result<Manifest, String>,
    listing: Option<Listing>,
}

impl<'a> RunOutputs<'a> {
    /// Reads the PC's manifest from stdin, up to its first newline, then removes the output folder's old archives,
    /// saying each that could not be removed.
    pub(super) fn read(asked: &'a Asked<'a>, beat: &Beat<'_>, console: &mut Console) -> RunOutputs<'a> {
        let manifest = outputs::read_manifest(io::stdin().lock());
        for line in outputs::prune(asked, SystemTime::now()) {
            beat.say(console, &line);
        }
        RunOutputs {
            asked,
            manifest,
            listing: None,
        }
    }

    /// Takes the listing before the command in `work` ([`outputs::listing`]), under `OutputsFull` too, saying it could
    /// not be taken.
    pub(super) fn list(&mut self, work: &Path, beat: &Beat<'_>, console: &mut Console) {
        let (listing, line) = outputs::listing(self.asked, work);
        if let Some(line) = line {
            beat.say(console, &line);
        }
        self.listing = listing;
    }

    /// Packs the outputs `asked` of a command run in `work`, the run's own or a failed command's test reports, leaving
    /// out `skip`, the back commit's paths or why they could not be read, and says how it went: 0, or 1 when the
    /// outputs are not brought back, the run's own archive among them when it alone is over the box's outputs budget.
    fn bring_back(&self, asked: &Asked<'_>, work: &Path, skip: Result<Vec<String>, String>, beat: &Beat<'_>, console: &mut Console) -> u32 {
        let delay = beat.seams.pack_delay_ms.map(Duration::from_millis);
        let brought = skip.and_then(|skip| outputs::bring_back(asked, &self.manifest, self.listing.as_ref(), work, (&skip, delay)));
        match brought {
            Ok(brought) => {
                if let Some(skipped) = &brought.skipped {
                    beat.say(console, skipped);
                }
                for left in &brought.left {
                    beat.say(console, left);
                }
                if let Some(size) = &brought.size {
                    beat.say_protocol(console, size);
                }
                beat.say_protocol(console, &brought.line);
                self.trim_outputs(brought.line != outputs::NOTHING_PACKED, beat, console)
            }
            Err(reason) => {
                beat.say(console, &outputs::not_brought_back(&reason));
                FAILED_STATUS
            }
        }
    }

    /// Brings the output folder back within the box's budget once a pack wrote an archive, saying each archive that
    /// could not be removed; the run's own archive alone over the budget, or gone before the trim, leaves its outputs
    /// not brought back. 0, or 1 when the run's own archive is not brought back.
    fn trim_outputs(&self, wrote_archive: bool, beat: &Beat<'_>, console: &mut Console) -> u32 {
        if !wrote_archive {
            return 0;
        }
        let trimmed = outputs::trim(Path::new(self.asked.folder), &self.asked.archive, outputs::budget(beat.seams));
        for line in &trimmed.lines {
            beat.say(console, line);
        }
        match &trimmed.reason {
            Some(reason) => {
                beat.say(console, &outputs::not_brought_back(reason));
                FAILED_STATUS
            }
            None => 0,
        }
    }
}

/// The status a run cut after its command exited with `status` ends on, read once its failed run's set is packed:
/// [`CLOSED_STATUS`] for a gone client, else the command's own, a failure for one that passed.
pub(super) fn cut_status(status: u32, beat: &Beat<'_>) -> u32 {
    if beat.client_gone() {
        CLOSED_STATUS
    } else if status == 0 {
        FAILED_STATUS
    } else {
        status
    }
}

/// How the run ends once its back commit failed for `failed`, after a command that ended with `status`: its back
/// commits said failed, then its sync-back failure said, then the failed run's set of its `outputs` packed when the
/// run was cut meanwhile, its client gone or a stop set; the run ends on the command's status, a failure for one that
/// passed, or `Err` for a client gone during the back commit, its line said.
pub(super) fn back_commit_failed(
    (failed, status): (BackFailed, u32),
    (request, git): (&Request<'_>, &WorkGit),
    (outputs, work): (Option<&RunOutputs<'_>>, &Path),
    beat: &Beat<'_>,
    console: &mut Console,
) -> Result<u32, u32> {
    back_commits_failed(request, beat, console);
    // The line first, then the pack, as the passing arm's failed read of the back commit's paths does.
    let ended = failed.or_end(console).map(|message| {
        stamping::err(console, &format!("gate: remote sync-back failed: {message}"));
        if status == 0 { FAILED_STATUS } else { status }
    });
    if cut(beat) {
        reports_brought_back((request, git), (outputs, None), work, beat, console);
    }
    ended
}

/// How the run ends once its back commit `commit` is pushed, after a command that ended with `status`, its `outputs`, if
/// any, packed. A passing command packs its outputs, leaving out the back commit's paths; a failing one, or one whose
/// run was cut, packs its failed run's set ([`reports_brought_back`]): nothing a cut run brings back is installed, so
/// its outputs are not asked for, and a passing one cut ends as a cut run before its back commit does
/// ([`cut_status`]). `Err` when the client went while the back commit's paths were read: its line said, then its
/// failed run's set packed.
pub(super) fn outputs_packed(
    (status, commit): (u32, Option<&str>),
    (request, git): (&Request<'_>, &WorkGit),
    (outputs, work): (Option<&RunOutputs<'_>>, &Path),
    beat: &Beat<'_>,
    console: &mut Console,
) -> Result<u32, u32> {
    match outputs {
        // Read after the push and only for outputs, so failing to read them fails the outputs, never the sync-back.
        Some(outputs) if status == 0 && !cut(beat) => {
            let read = back_skip(request, git, commit, beat, console);
            // A run cut while the paths were read, whatever the read gave, packs its failed run's set, none left out,
            // and ends as a cut run, or on the read's own end for a client gone meanwhile, its line said.
            if cut(beat) {
                reports_brought_back((request, git), (Some(outputs), None), work, beat, console);
                return read.map(|_| cut_status(status, beat));
            }
            match read {
                Ok(skip) => Ok(outputs.bring_back(outputs.asked, work, skip, beat, console)),
                Err(code) => {
                    reports_brought_back((request, git), (Some(outputs), None), work, beat, console);
                    Err(code)
                }
            }
        }
        // A run cut after its back commit ends as one cut before it does.
        Some(outputs) if status == 0 => {
            reports_brought_back((request, git), (Some(outputs), None), work, beat, console);
            Ok(cut_status(status, beat))
        }
        Some(outputs) => {
            reports_brought_back((request, git), (Some(outputs), commit), work, beat, console);
            Ok(status)
        }
        // A passing run cut after its back commit ends as a cut run whether it asked for outputs or not; a failing one
        // ends on its own status either way.
        None => Ok(if status == 0 && cut(beat) { cut_status(status, beat) } else { status }),
    }
}

/// Packs the test reports and failure outputs of a failed command of `request` run in `work`, or of one the box's
/// ceiling killed ([`outputs::Asked::failed_run`]), the failure outputs held to the box's caps ([`outputs::failure_caps`]), leaving
/// out the paths of the back commit `commit`, read with `git`, as a passing command's outputs are packed: none for a
/// killed command, which makes no back commit, and none for a cut run ([`cut`]), whose paths are not read; nothing,
/// and no line, for a run without `outputs`, or when no output glob names a `TestResults` folder and the run has no
/// failure output globs. The command ends on its own status, or killed, whatever the pack says, a client gone while
/// the paths are read or during the pack included.
pub(super) fn reports_brought_back(
    (request, git): (&Request<'_>, &WorkGit),
    (outputs, commit): (Option<&RunOutputs<'_>>, Option<&str>),
    work: &Path,
    beat: &Beat<'_>,
    console: &mut Console,
) {
    let Some(outputs) = outputs else {
        return;
    };
    let Some(reports) = outputs.asked.failed_run(outputs::failure_caps(beat.seams)) else {
        return;
    };
    // The PC syncs nothing back of a cut run, so the back commit's paths are not left out, and not read; a run cut
    // while they are read packs with none left out, whatever the read gave.
    let skip = if cut(beat) {
        Ok(Vec::new())
    } else {
        let read = back_skip(request, git, commit, beat, console);
        match read {
            _ if cut(beat) => Ok(Vec::new()),
            Ok(skip) => skip,
            Err(_) => return,
        }
    };
    // A failed command ends on its own status, so the pack's own is only said.
    let _ = outputs.bring_back(&reports, work, skip, beat, console);
}

/// A run that ended before its command with `status`, its lines said: on a pair run, the box's back commits `failed`
/// line follows them ([`back_commits_failed`]), so a pair run the box did not refuse never ends without a back commits
/// line; returns `status` unchanged.
pub(super) fn ended_before(status: u32, request: &Request<'_>, beat: &Beat<'_>, console: &mut Console) -> u32 {
    back_commits_failed(request, beat, console);
    status
}

/// The paths the back commit `commit` changes, which the outputs leave out, none without a commit, or why they could
/// not be read; `Err` with the status the run ends on when the client closed the connection meanwhile, its line said.
/// A run cut while they are read may end the read either way, so each caller reads the cut again after it.
fn back_skip(
    request: &Request<'_>,
    git: &WorkGit,
    commit: Option<&str>,
    beat: &Beat<'_>,
    console: &mut Console,
) -> Result<Result<Vec<String>, String>, u32> {
    let Some(commit) = commit else {
        return Ok(Ok(Vec::new()));
    };
    if let Some(park) = beat.seams.park_back_paths.as_deref() {
        wait_for_path(park, console);
    }
    match git.back_paths(request, commit, console) {
        Ok(paths) => Ok(Ok(paths)),
        Err(failed) => failed.or_end(console).map(Err),
    }
}

/// On a pair run, says `gate: remote back commits: failed` under the box's output lock, for a run whose back commits
/// were not all pushed: the PC applies nothing, and a back commits line the command printed itself is no longer the
/// last.
pub(super) fn back_commits_failed(request: &Request<'_>, beat: &Beat<'_>, console: &mut Console) {
    let _held = beat.lock.lock().unwrap_or_else(PoisonError::into_inner);
    no_back_commits(request, console);
}

/// On a pair run, says `gate: remote back commits: failed`, for a run that ended before its command without a refusal;
/// the caller holds the box's output lock, or nothing else writes to the box's output yet.
pub(super) fn no_back_commits(request: &Request<'_>, console: &mut Console) {
    // A warm-up brings nothing back, so it never says how its back commits went.
    if !request.siblings.is_empty() && request.warm_hash.is_none() {
        stamping::err(console, BACK_COMMITS_FAILED);
    }
}

/// Says the failed step's line; its status.
pub(super) fn said(console: &mut Console, failed: &Failed) -> u32 {
    stamping::err(console, &failed.line);
    failed.status
}

/// Refuses the run `layout` for `why`: its refusal tag, then the line naming the main repo and why
/// ([`crate::remote::layout_line`]), said together under the box's output lock, so the PC runs the command itself; 75.
pub(super) fn layout_refused(request: &Request<'_>, why: &str, beat: &Beat<'_>, console: &mut Console) -> u32 {
    let _held = beat.lock.lock().unwrap_or_else(PoisonError::into_inner);
    stamping::protocol(console, &refused_line(request.nonce, Refusal::Layout));
    stamping::err(console, &crate::remote::layout_line(request.repo_name(), &escaped(why)));
    REFUSED_STATUS
}

/// The line a pair run says once every back commit is pushed ([`gate_wire::back_commits_line`]): for each of
/// `request`'s repos, the main one first, its name and its back commit of `commits`.
pub(super) fn back_commits_line(request: &Request<'_>, commits: &[Option<String>]) -> String {
    let named: Vec<(&str, Option<&str>)> = request
        .repos()
        .zip(commits)
        .map(|(repo, commit)| (repo.name.as_deref().unwrap_or_default(), commit.as_deref()))
        .collect();
    gate_wire::back_commits_line(&named)
}

/// Why the back commit, or the reading of its paths, failed.
pub(super) enum BackFailed {
    /// A step failed, for this reason, which the run says as its sync-back failure.
    Step(String),
    /// The client closed the connection while a step's output was forwarded: the run ends here ([`client_gone`]).
    ClientGone(Failed),
}

impl BackFailed {
    /// Why a step failed, or, for a client gone, `Err` with the status the run ends on, its line said.
    fn or_end(self, console: &mut Console) -> Result<String, u32> {
        match self {
            BackFailed::Step(message) => Ok(message),
            BackFailed::ClientGone(failed) => Err(said(console, &failed)),
        }
    }
}
