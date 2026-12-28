//! The command step: the request's rest read, the command run, and the cross build after it.

use std::fs;
use std::io::BufRead;
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use gate_wire::{CROSS_STEP_START, CrossBuild, Payload, escaped};

use crate::command::{self, CrossEnd, Hold, Launch, run_command};
use crate::console::{GAT, LineSink, Output};
use crate::cross;
use crate::heartbeat;
use crate::lines::{CommandEnd, FAILED_STATUS, Godot, Login, command_status};
use crate::outputs;
use crate::probe;

use super::asked::Request;
use super::brought_back::{cut_ended, killed_brought_back, noted, of_its_own, pack_after_kill, stopped_brought_back, synced_back};
use super::layout::{run_stopped, stop_marked};
use super::readying::{LoginShell, Ready, Sources, prepared};
use super::temp::{RunTemp, temp_removed};
use super::{Watches, back_commits_failed, run_lock_held, said};

/// [`run`](super::run), the login shell's `PATH` read from `login` and the PC's outputs manifest from `input`, in the Windows box's
/// order: the run readied ([`prepared`]), the heartbeat beating from the subfolder's check; the command run
/// ([`run_command`]); the back commit made and pushed when the command reached an end of its own, then, after a
/// passing command, its outputs brought back ([`synced_back`]), all of it under the run's `--lock` when it asks for
/// one, taken just before the command and let go once [`commanded`] returns ([`run_lock_held`]); then the run's temp
/// folder removed
/// ([`temp_removed`]) and the heartbeat stopped ([`heartbeat::stop`]), the pack kept to the run's end
/// ([`Packs::kept`](super::brought_back::Packs::kept)) still held; then the client probed ([`Output::client_gone_probe`]) and a client found gone by
/// then ruled once more ([`cut_ended`]), so a full pack whose client went after the command's own ruling, a write
/// failed or its pipes hung up, is replaced by the failed run's set before an `outputs` call can take it (a client
/// lost after that probe cannot be seen); then the kept pack, the slot and the work lock let go, in that order.
pub(super) fn run_reading<S: LineSink + 'static>(
    payload: &Payload,
    output: &Arc<Output<S>>,
    watches: &Watches,
    login: LoginShell,
    input: &mut dyn BufRead,
) -> u8 {
    let sources = Sources {
        login,
        start: heartbeat::start,
        input,
        drain: watches.drain,
        lock_wait: watches.lock_wait,
    };
    let mut ready = match prepared(payload, output, watches.periods, sources) {
        Ok(ready) => ready,
        Err(status) => return status,
    };
    // Held from just before the command to the end of its back commit, cross build and pack; on every way out of
    // `commanded` it is let go here, before the temp folder, the heartbeat and the work lock.
    let run_lock = match run_lock_held(&ready, output, watches) {
        Ok(run_lock) => run_lock,
        Err(status) => return unstarted(ready, output, status),
    };
    let (end, status) = commanded(&ready, output, watches);
    drop(run_lock);
    if let Some(temp) = ready.temp.take() {
        temp_removed(temp, output);
    }
    if let Some(pump) = ready.pump.take() {
        heartbeat::stop(pump);
    }
    // The pump's stop writes no last beat, so the client is probed here, after it: a client whose pipes hung up with
    // no write since is seen gone. Then the same rule as the command's own end, run once more, with the kept pack
    // still held under its shared lock. A cut there is made once ([`Packs::cut`]).
    let _ = output.client_gone_probe();
    let status = cut_ended(&ready, output, watches, end, status);
    // After the back commit: each LFS scratch folder removed, then each store's lock let go.
    ready.lfs.close(&mut |line| noted(output, GAT, line));
    let Ready { packs, slot, lock, .. } = ready;
    // The kept pack goes first, its shared lock with it, once nothing more can replace it. The slot goes while the
    // work lock is still held, as the Windows box lets it go: a second call of the session that takes the lock next
    // keeps a claim no end of this run removes. The rest of the run goes with `ready`, after the lock.
    drop(packs);
    drop(slot);
    drop(lock);
    status
}

/// Ends the run `ready` whose command never started with `status`, letting go what [`run_reading`] lets go at a
/// run's end, in the same order: its temp folder, its heartbeat, its LFS state, then its slot and its work lock.
fn unstarted<S: LineSink>(mut ready: Ready<'_>, output: &Output<S>, status: u8) -> u8 {
    if let Some(temp) = ready.temp.take() {
        temp_removed(temp, output);
    }
    if let Some(pump) = ready.pump.take() {
        heartbeat::stop(pump);
    }
    ready.lfs.close(&mut |line| noted(output, GAT, line));
    let Ready { packs, slot, lock, .. } = ready;
    drop(packs);
    drop(slot);
    drop(lock);
    status
}

/// How the command of the run `ready` ended, and the status the run gives once it has run, sampled from `watches`'
/// sampler: the command's own ([`command_status`]), the back commit made only after an end of its own
/// ([`of_its_own`]) of a run no `box stop` marked ([`stopped_brought_back`] ends a marked one) and the outputs trimmed
/// to `watches`' budget; a command the box killed at its ceiling early enough
/// has its failure outputs packed after its kill line and tag ([`killed_brought_back`]) and still ends killed, and any
/// other kill packs nothing ([`pack_after_kill`]). Whatever path the run took, a client gone is ruled last, in one
/// place ([`cut_ended`]), which the run's end applies once more with the end returned here ([`run_reading`]). A run
/// with a chosen Godot version runs with the install of it under the login shell's `GATE_GODOT_ROOT`
/// ([`probe::installed_godot`]), or with Godot missing when there is no root or no such install. A run with a chosen
/// Blender version runs with the install [`locked`](super::readying::locked) resolved it to ([`resolved_blender`]), or, when it did not
/// resolve, ends 127 before its command saying why.
pub(super) fn commanded<S: LineSink + 'static>(ready: &Ready<'_>, output: &Arc<Output<S>>, watches: &Watches) -> (CommandEnd, u8) {
    let request = &ready.request;
    let login_path = ready.login_path.as_deref();
    let installed;
    let godot = match request.godot {
        None => Godot::Unchosen,
        Some(version) => {
            installed = ready
                .godot_root
                .as_deref()
                .and_then(|root| probe::installed_godot(root, version))
                .map(|program| program.to_string_lossy().into_owned());
            installed.as_deref().map_or(Godot::Missing, Godot::Installed)
        }
    };
    let blender = &ready.blender;
    let launch = Launch {
        words: &request.command,
        place: &ready.place,
        work: request.work,
        job: request.job,
        nonce: request.nonce,
        env: &request.env,
        login_path,
        tmp: ready.temp.as_ref().map(RunTemp::tmpdir),
        nuget_scratch: Some(&ready.nuget_scratch),
        godot,
        blender: blender.as_ref().map(Option::as_deref).map_err(String::as_str),
        blender_names: &request.blender_names,
        lock: &ready.lock,
        timeout: request.timeout,
        hold: ready.builder_since.as_deref().map(|since| Hold {
            since,
            limit: watches.critical_limit,
            test_now: watches.drain.now,
            root: &request.root,
            window: watches.load_window,
        }),
        host: request.host,
        sample: ready.periods.sample,
        sampler: watches.sampler,
        pump: ready.pump.as_ref(),
    };
    let end = run_command(&launch, output);
    if let Some(park) = watches.park_outputs.as_deref() {
        parked(park, output);
    }
    let status = command_status(end);
    let status = if of_its_own(end) && run_stopped(request) {
        stopped_brought_back(ready, output, status, watches)
    } else if of_its_own(end) {
        synced_back(ready, output, status, watches, &launch)
    } else {
        let status = back_commits_failed(output, request, status);
        // Only a ceiling kill early enough packs: a pack after the backstop, or too near the PC's own backstop of the
        // run call, could outlast that backstop.
        if let CommandEnd::Killed(kill) = end
            && pack_after_kill(kill, watches.started, request.timeout)
        {
            killed_brought_back(ready, output, watches);
        }
        status
    };
    (end, cut_ended(ready, output, watches, end, status))
}

/// The program of the Blender install a run whose chosen version is `blender` uses, resolved once for the run: the
/// install that version resolves to under the Blender root of the login shell read as `login`, its `--version` run
/// along that shell's `PATH` ([`probe::installed_blender`]); `Ok(None)` with no version. `Err` with the line
/// `gate: could not resolve blender <version>: <why>` when it does not resolve: `the login shell could not be read:
/// <error>` when `login` is the error it could not be read with, `GATE_BLENDER_ROOT is not set` with no root.
pub(super) fn resolved_blender(blender: Option<&str>, login: Result<&Login, &str>) -> Result<Option<String>, String> {
    let Some(version) = blender else {
        return Ok(None);
    };
    login
        .map_err(|error| format!("the login shell could not be read: {error}"))
        .and_then(|login| {
            let root = login.blender_root.as_deref().ok_or_else(|| "GATE_BLENDER_ROOT is not set".to_owned())?;
            probe::installed_blender(root, version, Some(&login.path))
        })
        .map(|program| Some(program.to_string_lossy().into_owned()))
        .map_err(|why| format!("gate: could not resolve blender {version}: {}", escaped(&why)))
}

/// How often a parked run looks for the path it waits on ([`parked`]).
const PARK_STEP: Duration = Duration::from_millis(20);

/// The longest a parked run waits ([`parked`]).
const PARK_LIMIT: Duration = Duration::from_secs(600);

/// Parks the run on `path`: with `--test-box-park-outputs`, right after its command ends, before its back commit and
/// every pack decision; with `--test-box-park-pack`, just before a passing run's pack, after its cross build; with
/// [`Watches::park_trim`], once its own pack is written, before its trim. Makes
/// `<path>.parked`, its failure said, then waits until `path` exists, at most [`PARK_LIMIT`].
pub(super) fn parked<S: LineSink>(path: &Path, output: &Output<S>) {
    let mut parked = path.as_os_str().to_owned();
    parked.push(".parked");
    if let Err(error) = fs::File::create(&parked) {
        let line = format!("gate: remote park seam cannot create {}: {error}", Path::new(&parked).display());
        noted(output, GAT, &line);
    }
    let began = Instant::now();
    while !path.exists() && began.elapsed() < PARK_LIMIT {
        thread::sleep(PARK_STEP);
    }
}

/// The status the cross build that ended as `ended` leaves the run `request`: a run a `box stop` marked by now ends
/// [`FAILED_STATUS`] even when the cross build exited by a code, as a build that trapped the stop's signal does, with
/// the lines the cross build already said.
pub(super) fn cross_ended(request: &Request<'_>, ended: u8) -> u8 {
    if ended == 0 && run_stopped(request) { FAILED_STATUS } else { ended }
}

/// How a run's cross build leaves the run ([`cross_built`]).
pub(super) enum Crossed {
    /// It passed: the outputs are brought back.
    Passed,
    /// The run ends on this status, its outputs not brought back.
    Ended(u8),
    /// Its client went before or during it: the run is cut, its failed run's set packed by the run's last step
    /// ([`cut_ended`]).
    Gone,
}

/// Runs the cross build `build` as `launch` started the command ([`command::run_cross`]): [`Crossed::Passed`] once it
/// passed, the line saying how long it took said; else the status the run ends on, its outputs not brought back
/// ([`Crossed::Ended`]), or [`Crossed::Gone`] for a client gone before or during it. A cross build that
/// exited by a non-zero code says it failed and [`outputs::not_brought_back`]'s line, and leaves the passing command's
/// 0, a run a `box stop` marked by then ending [`FAILED_STATUS`] ([`cross_ended`]); one a signal ended, that could not
/// start or that the box could not see to its end says the same lines and gives [`FAILED_STATUS`]; one the box killed gives
/// [`KILLED_STATUS`](crate::lines::KILLED_STATUS) after its kill line and tag, as the box's kill of the command does.
/// A run a `box stop` marked before this starts no cross build and says no start line of one: it says the line of a
/// command stopped before it started ([`command::stopped_line`]), then the failed cross build's lines, and gives
/// [`FAILED_STATUS`], as one the marker refuses at its spawn does after its start line.
pub(super) fn cross_built<S: LineSink + 'static>(launch: &Launch<'_>, build: &CrossBuild, output: &Arc<Output<S>>) -> Crossed {
    if output.client_gone() {
        return Crossed::Gone;
    }
    if matches!(stop_marked(launch.work, launch.job), Ok(true)) {
        noted(output, GAT, &command::stopped_line(launch.job));
        return cross_failed(build, command_status(CommandEnd::Failed), FAILED_STATUS, output);
    }
    noted(output, GAT, &cross_start_line(&build.rid, &build.words));
    let (cross_status, status) = match command::run_cross(launch, &build.words, output) {
        CrossEnd::Passed(took) => {
            noted(output, GAT, &cross::passed_line(&build.rid, took.as_secs_f64()));
            return Crossed::Passed;
        }
        CrossEnd::Failed(cross_status) => (cross_status, 0),
        CrossEnd::Ended(cross_status) => (cross_status, FAILED_STATUS),
        CrossEnd::Killed => return Crossed::Ended(crate::lines::KILLED_STATUS),
        CrossEnd::Gone => return Crossed::Gone,
    };
    cross_failed(build, cross_status, status, output)
}

/// Says that the cross build `build` failed with `cross_status` and that its outputs are not brought back; the run ends
/// on `status`.
fn cross_failed<S: LineSink>(build: &CrossBuild, cross_status: u8, status: u8, output: &Output<S>) -> Crossed {
    let not_brought = outputs::not_brought_back(cross::FAILED_REASON);
    Crossed::Ended(said(output, &[&cross::failed_line(&build.rid, cross_status), &not_brought], status))
}

/// The line the box says before it starts a cross build for `rid` with `words`, each word as it is run: the PC's
/// failure scan counts no `out` or `err` line after it ([`gate_wire::is_cross_step_start`]).
fn cross_start_line(rid: &str, words: &[String]) -> String {
    format!("{CROSS_STEP_START}{rid}: {}", words.join(" "))
}
