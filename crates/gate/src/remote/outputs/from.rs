//! What a routed run reads from and writes to the record of the outputs the PC holds of its worktree
//! ([`v1::OutputsFrom`]): whether it asks for every output that differs from the PC's, and its claim that it brought
//! them all back; and whether an unfinished install in it vetoes a `--no-build` run or a send of the PC's build. Every
//! rewrite of the record, with the read it is made from, is made under the worktree's records lock ([`hold_records`]); the
//! veto alone reads it without ([`vetoed_in`]), as the record is replaced whole by one move.

use std::path::Path;

use gate_router::{
    BuildSettings, BuildTarget, build_settings, builds_in_place, dotnet_builds, is_usable_host, names_bin_folder, sdk_build_target, without_no_build,
};
use gate_state::v1::{self, OutputsFrom, OutputsFromRead, Unfinished, Whole};

use super::{Brought, Ran, Sent, clear_pending, pending, rewalk};
use crate::no_build::{UNKNOWN_HOST, named_project_key};
use crate::outputs::glob::Globs;
use crate::outputs::hash::sha256_of;
use crate::outputs::manifest::Manifest;
use crate::remote::client::Attempt;
use crate::remote::payload::run_nonce;
use crate::remote::{RemoteCall, hold_records};

/// The [`Unfinished::build`] of a build of the whole worktree, in place.
pub(crate) const TREE: &str = "tree";
/// The start of the [`Unfinished::build`] of a build of one project, in place, its key ([`named_project_key`]) after it.
pub(crate) const PROJECT: &str = "project ";
/// The start of the [`Unfinished::build`] of a dotnet build that is not in place ([`builds_in_place`]), whose `bin` may be
/// another folder than the one a build in place writes, the hash of its folder and words ([`words_hash`]) after it.
pub(crate) const ELSEWHERE: &str = "elsewhere ";
/// The start of the [`Unfinished::build`] of any other command, the same hash after it.
pub(crate) const COMMAND: &str = "command ";

/// What a run read of the record before it walked its outputs for the manifest.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::remote) struct Read {
    /// The record's id: while it stands, nothing else changed the worktree's outputs since.
    id: String,
    /// Whether the record's whole set was the run's own: of its builder, its work folder and its list.
    was_mine: bool,
    /// Whether the pending marker stood, so that one there at the run's end may say what an earlier run left.
    marked: bool,
}

/// Reads the record for `attempt`'s manifest, writing a fresh one over anything that is no record of the format, and
/// keeps what it read on the attempt ([`Attempt::outputs_read`]). Whether the record has the run ask for every output
/// that differs from the PC's ([`full_send`]). A lock that cannot be had, or a fresh record that cannot be written, is
/// said, and the run then asks for every one and claims nothing ([`claim`]).
pub(in crate::remote) fn at_manifest(attempt: &mut Attempt<'_, '_>) -> bool {
    let call = attempt.call;
    match read_or_fresh(call) {
        Ok(record) => {
            let read = Read {
                was_mine: is_own(call, &record),
                marked: pending(&v1::outputs_pending_path(call.state_dir, call.base_key())),
                id: record.id,
            };
            let full = full_send(&read, &record.mixed);
            attempt.outputs_read = Some(read);
            full
        }
        Err(line) => {
            attempt.say(line);
            true
        }
    }
}

/// The record of `call`'s worktree, or the fresh one written where none of the format stands: a new id, no whole set
/// and nothing unfinished. Else the line saying why there is none.
fn read_or_fresh(call: &RemoteCall<'_>) -> Result<OutputsFrom, String> {
    let _records = hold_records(call.state, call.base_key())?;
    let path = v1::outputs_from_path(call.state_dir, call.base_key());
    if let OutputsFromRead::Record(record) = v1::outputs_from_read(&path) {
        return Ok(record);
    }
    let fresh = OutputsFrom {
        id: run_nonce(),
        whole: None,
        mixed: Vec::new(),
    };
    written(&path, &fresh)?;
    Ok(fresh)
}

/// Writes `record` at `path`, whose caller holds the worktree's records lock; else the line saying why it cannot be written.
pub(in crate::remote) fn written(path: &Path, record: &OutputsFrom) -> Result<(), String> {
    v1::write_outputs_from(path, record).map_err(|error| format!("gate: cannot write {}: {error}", path.display()))
}

/// Whether `record` names a whole set of `call`'s own builder and work folder, under the list `call` has ([`whole_of`]).
pub(in crate::remote) fn is_own(call: &RemoteCall<'_>, record: &OutputsFrom) -> bool {
    is_whole_of(record, &whole_of(call))
}

/// Whether `id` is the id `attempt`'s run read before its manifest: nothing else changed the outputs since. Never for a run
/// that could not read the record.
pub(in crate::remote) fn is_the_one_read(attempt: &Attempt<'_, '_>, id: &str) -> bool {
    attempt.outputs_read.as_ref().is_some_and(|read| read.id == id)
}

/// The record's id now, where it is not the one `attempt`'s run read before its manifest: something else changed the
/// outputs, or may have. `None` also for a run that could not read the record, and where no record of the format stands. No
/// lock is taken: a claim under the id is made only where the record still has it under the records lock.
pub(in crate::remote) fn moved_to(attempt: &Attempt<'_, '_>) -> Option<String> {
    let read = attempt.outputs_read.as_ref()?;
    match v1::outputs_from_read(&v1::outputs_from_path(attempt.call.state_dir, attempt.call.base_key())) {
        OutputsFromRead::Record(record) if record.id != read.id => Some(record.id),
        _ => None,
    }
}

/// Whether the record `attempt`'s run read before its manifest named a whole set of its own.
pub(in crate::remote) fn was_whole(attempt: &Attempt<'_, '_>) -> bool {
    attempt.outputs_read.as_ref().is_some_and(|read| read.was_mine)
}

/// Whether `record` names the whole set `own`: of its builder, compared without regard to ASCII case, in its work folder and
/// under the same list of the worktree's own file, or under none in both. A set brought back under another list lacks what
/// the two lists differ in.
fn is_whole_of(record: &OutputsFrom, own: &Whole) -> bool {
    record
        .whole
        .as_ref()
        .is_some_and(|whole| whole.builder.trim().eq_ignore_ascii_case(own.builder.trim()) && whole.folder == own.folder && whole.list == own.list)
}

/// Whether a run that read `read`, with the installs `mixed` unfinished, asks for every output that differs from the
/// PC's: unless the whole set was its own and nothing is unfinished, since what a build left alone on the builder may be
/// a file the PC lacks. A full send is never wrong, only slower.
fn full_send(read: &Read, mixed: &[Unfinished]) -> bool {
    !read.was_mine || !mixed.is_empty()
}

/// Whether `call`'s run may claim the worktree's outputs or remove a pending marker: not one whose outputs or bins the route
/// withheld, as its builder may have built bins the PC lacks.
pub(in crate::remote) fn may_claim(call: &RemoteCall<'_>) -> bool {
    !(call.outputs_withheld || call.bins_withheld)
}

/// Claims that `attempt`'s run brought the worktree's outputs back whole, for a run that did: in one hold of the records
/// lock, and only while the record's id is the one the run read before its manifest ([`at_manifest`]), the record names
/// the run's builder and work folder, loses the unfinished installs the run made good ([`Claim::covers`]), and the
/// pending marker at `marker` is removed. A record that moved is claimed under the id it has now where a second walk finds
/// the outputs as the run's `manifest` has them ([`rewalk::claimable`]). Any other that moved, or that the run could not
/// read, is left with the marker, so the next run is full, and so is one that cannot be written, which is said, as is a
/// marker that cannot be removed.
pub(super) fn claim(attempt: &mut Attempt<'_, '_>, marker: Option<&Path>, manifest: &Manifest) {
    let Some(read) = &attempt.outputs_read else {
        return;
    };
    let ended = match claimed(attempt.call, &read.id, marker) {
        Ok(false) => match rewalk::claimable(attempt, manifest) {
            Some((id, _worktree)) => claimed(attempt.call, &id, marker).map(drop),
            None => Ok(()),
        },
        ended => ended.map(drop),
    };
    if let Err(line) = ended {
        attempt.say(line);
    }
}

/// The claim [`claim`] makes for `call`'s run under the id `id`, and whether the record had it; else the line saying what
/// failed.
fn claimed(call: &RemoteCall<'_>, id: &str, marker: Option<&Path>) -> Result<bool, String> {
    let _records = hold_records(call.state, call.base_key())?;
    let path = v1::outputs_from_path(call.state_dir, call.base_key());
    match v1::outputs_from_read(&path) {
        OutputsFromRead::Record(record) if record.id == id => {
            written(&path, &claimed_over(call, record))?;
            cleared(marker).map(|()| true)
        }
        _ => Ok(false),
    }
}

/// `record` with the claim of `call`'s run made, which brought the worktree's outputs back whole ([`Claim::over`]).
pub(in crate::remote) fn claimed_over(call: &RemoteCall<'_>, record: OutputsFrom) -> OutputsFrom {
    Claim::of(call).over(record)
}

/// Whether the box of a failed run that carried `sent` found no file to bring back, for a run with failure output globs
/// alone: it said it `brought` nothing for a manifest that was built, and `ran` left no name out.
pub(super) fn failed_with_nothing(sent: &Sent<'_>, ran: &Ran<'_>, brought: Option<&Brought>) -> bool {
    sent.globs.is_empty() && sent.built.is_ok() && matches!(brought, Some(Brought::Nothing)) && !ran.names_skipped
}

/// Removes the pending marker at `marker` for `attempt`'s run, passing or failed, which has failure output globs alone and
/// whose box packed nothing, where [`may_unmark`] says so. What fails is said.
pub(super) fn unmark(attempt: &mut Attempt<'_, '_>, marker: Option<&Path>) {
    if let Err(line) = unmarked(attempt, marker) {
        attempt.say(line);
    }
}

/// The removal [`unmark`] makes; else the line saying what failed.
fn unmarked(attempt: &Attempt<'_, '_>, marker: Option<&Path>) -> Result<(), String> {
    let call = attempt.call;
    let _records = hold_records(call.state, call.base_key())?;
    match v1::outputs_from_read(&v1::outputs_from_path(call.state_dir, call.base_key())) {
        OutputsFromRead::Record(record) if may_unmark(attempt, is_the_one_read(attempt, &record.id)) => cleared(marker),
        _ => Ok(()),
    }
}

/// Whether `attempt`'s run, which claims nothing as it has failure output globs alone, may remove the pending marker once
/// it left nothing out: where no marker stood at its manifest, so the run wrote this one itself, the outputs are `unmoved`
/// since, and the route withheld none of its files ([`may_claim`]). Any other marker says what the next run must bring
/// back, whosever the whole set is.
pub(in crate::remote) fn may_unmark(attempt: &Attempt<'_, '_>, unmoved: bool) -> bool {
    let wrote_it = attempt.outputs_read.as_ref().is_some_and(|read| !read.marked);
    may_claim(attempt.call) && unmoved && wrote_it
}

/// Removes the pending marker at `marker`, if any; else the line saying why it cannot be removed.
pub(in crate::remote) fn cleared(marker: Option<&Path>) -> Result<(), String> {
    marker.map_or(Ok(()), clear_pending).map_err(|why| format!("gate: {why}"))
}

/// The whole set of `call`'s builder and work folder, under its list.
pub(in crate::remote) fn whole_of(call: &RemoteCall<'_>) -> Whole {
    Whole {
        builder: call.builder.alias.clone(),
        folder: call.key.to_owned(),
        list: call.outputs_list.map(str::to_owned),
    }
}

/// The configuration, framework and runtime of the unfinished install `entry`'s run.
pub(crate) fn settings_of(entry: &Unfinished) -> BuildSettings {
    BuildSettings {
        configuration: entry.configuration.clone(),
        framework: entry.framework.clone(),
        runtime: entry.runtime.clone(),
    }
}

/// Why a `--no-build` run or send of `configuration` does not trust the PC's `bin` folders, `None` when it does: `record`
/// names an install that did not finish of any build but one of another configuration ([`touches`]), and the reason
/// names the builder of the last such entry, or [`UNKNOWN_HOST`] for no usable host and for a record that cannot be read.
fn vetoed(record: &OutputsFromRead, configuration: Option<&str>) -> Option<String> {
    let host = match record {
        OutputsFromRead::Record(record) => {
            let entry = record.mixed.iter().rfind(|entry| touches(entry, configuration))?;
            Some(entry.host.as_str()).filter(|host| is_usable_host(host)).unwrap_or(UNKNOWN_HOST)
        }
        OutputsFromRead::Unreadable => UNKNOWN_HOST,
        OutputsFromRead::Missing | OutputsFromRead::Alias(_) => return None,
    };
    Some(format!("an outputs install from {host} did not finish"))
}

/// [`vetoed`] over the outputs-from record of the worktree of the work-folder key `key`, under the state root `state`. No lock
/// is taken: the record is replaced whole by one move, and a local run must not wait here.
pub(crate) fn vetoed_in(state: &Path, key: &str, configuration: Option<&str>) -> Option<String> {
    vetoed(&v1::outputs_from_read(&v1::outputs_from_path(state, key)), configuration)
}

/// Whether the unfinished install `entry` may have left the bins of `configuration` half installed: unless both name a
/// configuration and the two differ, ignoring letter case. What a command built is not known, so its entry always may.
/// Framework, runtime and project are not compared, since a referenced project's bins are half installed too.
pub(crate) fn touches(entry: &Unfinished, configuration: Option<&str>) -> bool {
    let another = matches!(
        (&entry.configuration, configuration),
        (Some(named), Some(asked)) if named.to_lowercase() != asked.to_lowercase()
    );
    entry.build.starts_with(COMMAND) || !another
}

/// What a run that brought its outputs back whole claims.
struct Claim<'c> {
    whole: Whole,
    /// What its command built ([`build_kind`]), and under which settings.
    build: String,
    settings: BuildSettings,
    /// The output globs its files came back under.
    globs: &'c [String],
}

impl<'c> Claim<'c> {
    /// The claim of `call`'s run.
    fn of(call: &RemoteCall<'c>) -> Claim<'c> {
        Claim {
            whole: whole_of(call),
            build: build_of(call),
            settings: build_settings(call.given),
            globs: call.outputs,
        }
    }

    /// `record` with the claim made: its id kept, the whole set the run's, and no unfinished install the run covers.
    fn over(self, mut record: OutputsFrom) -> OutputsFrom {
        record.mixed.retain(|entry| !self.covers(entry));
        record.whole = Some(self.whole);
        record
    }

    /// Whether the run made the unfinished install `entry` good: under the same configuration, framework and runtime, it
    /// ran the same command, which brings back what that one did, or it made the same build, or the whole worktree's in
    /// place, under globs that reach the bins that build writes ([`reaches_bin`]).
    fn covers(&self, entry: &Unfinished) -> bool {
        let same = self.build == entry.build;
        let same_command = same && entry.build.starts_with(COMMAND);
        let rebuilt = same || self.build == TREE;
        self.settings.same_as(&settings_of(entry)) && (same_command || (rebuilt && reaches_bin(self.globs, entry.build.strip_prefix(PROJECT))))
    }
}

/// What `call`'s command builds ([`build_kind`]).
pub(in crate::remote) fn build_of(call: &RemoteCall<'_>) -> String {
    build_kind(call.given, Path::new(call.root), call.subfolder)
}

/// Whether the builder ran `attempt`'s command without the `--no-build` it was given, and so built: the route dropped the
/// word, and no send of the PC's build landed in its place.
pub(in crate::remote) fn dropped_no_build(attempt: &Attempt<'_, '_>) -> bool {
    match attempt.call.send {
        Some(_) => !attempt.send_landed(),
        None => attempt.call.dropped_no_build,
    }
}

/// What `attempt`'s builder built ([`build_kind`]): by the words the run was given without their `--no-build` for one that
/// lost it ([`dropped_no_build`]), else as [`build_of`] says. Never by the words the builder ran, whose stamp no claim
/// carries.
pub(in crate::remote) fn built_by(attempt: &Attempt<'_, '_>) -> String {
    let call = attempt.call;
    if dropped_no_build(attempt) {
        return build_kind(&without_no_build(call.given.to_vec()), Path::new(call.root), call.subfolder);
    }
    build_of(call)
}

/// What a command of the words `given`, run in the folder `subfolder` of the worktree at `root`, builds, as
/// [`Unfinished::build`] names it: `elsewhere <hash>` for a dotnet build that is not in place ([`builds_in_place`]);
/// `tree` for an SDK dotnet build of a solution, or of nothing named at the worktree's root; `project <key>` for any
/// other dotnet build that names one project there; else `command <hash>`, either hash [`words_hash`]'s.
pub(crate) fn build_kind(given: &[String], root: &Path, subfolder: &str) -> String {
    let builds = dotnet_builds(given);
    if builds && !builds_in_place(given) {
        return format!("{ELSEWHERE}{}", words_hash(given, subfolder));
    }
    let tree = match sdk_build_target(given) {
        Some(BuildTarget::Solution) => true,
        Some(BuildTarget::Unnamed) => subfolder.is_empty(),
        Some(BuildTarget::Other) | None => false,
    };
    if tree {
        return TREE.to_owned();
    }
    let project = builds.then(|| named_project_key(given, root)).flatten();
    project.map_or_else(|| format!("{COMMAND}{}", words_hash(given, subfolder)), |key| format!("{PROJECT}{key}"))
}

/// The SHA-256 of a command's folder `subfolder` below the worktree's root, a `/` at its end aside, and its words `given`,
/// since the same words elsewhere build something else: a routed run's folder ends without the `/` git ends it with.
pub(crate) fn words_hash(given: &[String], subfolder: &str) -> String {
    let text = format!("{}\0{}", subfolder.trim_end_matches('/'), given.join("\0"));
    match sha256_of(text.as_bytes()) {
        Ok((hash, _)) => hash,
        Err(error) => unreachable!("text in memory cannot be read: {error}"),
    }
}

/// Whether one of the output globs `globs` brings back the `bin` folder of the project keyed `project`, or with none
/// names any `bin` folder ([`names_bin_folder`]). A glob that names no `bin` folder reaches a project's when it matches a
/// file in it.
fn reaches_bin(globs: &[String], project: Option<&str>) -> bool {
    let naming = globs.iter().filter(|glob| names_bin_folder(glob));
    let Some(key) = project else {
        return naming.count() > 0;
    };
    let bin = if key == "." { "bin".to_owned() } else { format!("{key}/bin") };
    let bins: Vec<String> = naming.flat_map(|glob| up_to_bins(glob)).collect();
    let selects = |globs: &[String], path: &str| Globs::new(globs).is_ok_and(|globs| globs.selects(path));
    selects(&bins, &bin) || selects(globs, &format!("{bin}/gate.dll"))
}

/// `glob` cut after each of its segments that is `bin`: globs of the folders it reaches into.
fn up_to_bins(glob: &str) -> Vec<String> {
    let segments: Vec<&str> = glob.split(['/', '\\']).collect();
    segments
        .iter()
        .enumerate()
        .filter(|(_, segment)| segment.eq_ignore_ascii_case("bin"))
        .map(|(index, _)| segments[..=index].join("/"))
        .collect()
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot read its folder must fail loudly")]
mod tests {
    use super::{
        BuildSettings, Claim, OutputsFrom, OutputsFromRead, Read, Unfinished, Whole, build_kind, full_send, is_whole_of, reaches_bin, vetoed,
    };

    fn words(text: &str) -> Vec<String> {
        text.split(' ').map(str::to_owned).collect()
    }

    fn globs(list: &[&str]) -> Vec<String> {
        list.iter().map(|glob| (*glob).to_owned()).collect()
    }

    /// An install of `build` under `-c Release` that did not finish.
    fn unfinished(build: &str) -> Unfinished {
        Unfinished {
            id: "1".repeat(32),
            host: "builder".to_owned(),
            build: build.to_owned(),
            configuration: Some("Release".to_owned()),
            framework: None,
            runtime: None,
        }
    }

    /// The whole set of `builder` in the work folder `folder`, under the list of the digest `list`.
    fn whole(builder: &str, folder: &str, list: Option<&str>) -> Whole {
        Whole {
            builder: builder.to_owned(),
            folder: folder.to_owned(),
            list: list.map(str::to_owned),
        }
    }

    fn record(mixed: Vec<Unfinished>) -> OutputsFrom {
        OutputsFrom {
            id: "0".repeat(32),
            whole: Some(whole("Mac-1", "app-1a2b3c4d", None)),
            mixed,
        }
    }

    /// The claim of a run on `builder` of `build` under `-c <configuration>`, its files under `globs`.
    fn claim<'c>(build: &str, configuration: &str, globs: &'c [String]) -> Claim<'c> {
        Claim {
            whole: whole("builder", "app-1a2b3c4d-2", Some("aa")),
            build: build.to_owned(),
            settings: BuildSettings {
                configuration: Some(configuration.to_owned()),
                ..BuildSettings::default()
            },
            globs,
        }
    }

    #[test]
    fn a_whole_set_is_a_run_s_own_by_builder_in_any_letter_case_and_by_work_folder() {
        for (alias, folder, own) in [
            ("Mac-1", "app-1a2b3c4d", true),
            ("mac-1", "app-1a2b3c4d", true),
            ("builder", "app-1a2b3c4d", false),
            ("mac-1", "app-1a2b3c4d-2", false),
        ] {
            assert_eq!(is_whole_of(&record(Vec::new()), &whole(alias, folder, None)), own, "{alias} in {folder}");
        }
        let none = OutputsFrom {
            whole: None,
            ..record(Vec::new())
        };
        assert!(!is_whole_of(&none, &whole("mac-1", "app-1a2b3c4d", None)), "no whole set");
    }

    #[test]
    fn a_whole_set_is_a_run_s_own_only_under_the_same_list_or_under_none_in_both() {
        for (recorded, run, own) in [
            (None, None, true),
            (None, Some("aa"), false),
            (Some("aa"), None, false),
            (Some("aa"), Some("aa"), true),
            (Some("aa"), Some("bb"), false),
        ] {
            let under = |list| whole("mac-1", "app-1a2b3c4d", list);
            let record = OutputsFrom {
                whole: Some(under(recorded)),
                ..record(Vec::new())
            };
            assert_eq!(is_whole_of(&record, &under(run)), own, "{recorded:?} for a run under {run:?}");
        }
    }

    #[test]
    fn an_unfinished_install_vetoes_every_configuration_but_another_one() {
        let of = |entries: Vec<Unfinished>| OutputsFromRead::Record(record(entries));
        let one = || of(vec![unfinished("tree")]);
        let without = || {
            of(vec![Unfinished {
                configuration: None,
                ..unfinished("tree")
            }])
        };
        let on = |host: &str, configuration: &str| Unfinished {
            host: host.to_owned(),
            configuration: Some(configuration.to_owned()),
            ..unfinished("tree")
        };
        let builder = Some("builder");
        for (name, read, configuration, host) in [
            ("no entry", of(Vec::new()), Some("Release"), None),
            ("the same configuration", one(), Some("Release"), builder),
            ("another letter case", one(), Some("rELEASE"), builder),
            ("another configuration", one(), Some("Debug"), None),
            ("an entry that names none", without(), Some("Debug"), builder),
            ("a run that sets none", one(), None, builder),
            (
                "a command of another configuration",
                of(vec![unfinished("command 00")]),
                Some("Debug"),
                builder,
            ),
            (
                "the last that vetoes",
                of(vec![on("first", "Release"), on("last", "Release")]),
                Some("Release"),
                Some("last"),
            ),
            (
                "one of another configuration",
                of(vec![on("first", "Release"), on("last", "Debug")]),
                Some("Release"),
                Some("first"),
            ),
            (
                "an unusable host",
                of(vec![on("-oProxy", "Release")]),
                Some("Release"),
                Some("the builder"),
            ),
            ("unreadable", OutputsFromRead::Unreadable, Some("Release"), Some("the builder")),
            ("missing", OutputsFromRead::Missing, Some("Release"), None),
            ("a bare alias", OutputsFromRead::Alias("builder".to_owned()), Some("Release"), None),
        ] {
            let expected = host.map(|host| format!("an outputs install from {host} did not finish"));
            assert_eq!(vetoed(&read, configuration), expected, "{name}");
        }
    }

    #[test]
    fn a_run_sends_full_unless_the_whole_set_was_its_own_and_nothing_is_unfinished() {
        let read = |was_mine| Read {
            id: "0".repeat(32),
            was_mine,
            marked: false,
        };
        assert!(!full_send(&read(true), &[]), "its own whole set");
        assert!(full_send(&read(false), &[]), "another's");
        assert!(full_send(&read(true), &[unfinished("tree")]), "an unfinished install");
    }

    #[test]
    fn a_claim_drops_the_unfinished_installs_it_covers_and_keeps_the_id_and_the_others() {
        let globs = globs(&["**/bin/**"]);
        let (own, other) = (unfinished("project src/app"), unfinished("project src/lib"));

        let after = claim("project src/app", "release", &globs).over(record(vec![own, other.clone()]));

        assert_eq!(after.id, "0".repeat(32), "a claim keeps the id");
        assert_eq!(
            after.whole,
            Some(whole("builder", "app-1a2b3c4d-2", Some("aa"))),
            "the run's list named in place of the one that stood"
        );
        assert_eq!(after.mixed, [other]);
    }

    #[test]
    fn a_claim_covers_an_install_of_the_same_build_or_any_after_a_build_of_the_whole_tree() {
        let bins = globs(&["**/bin/**"]);
        for (build, entry, covered) in [
            ("tree", "tree", true),
            ("tree", "project src/app", true),
            ("tree", "command 00", true),
            ("project src/app", "project src/app", true),
            ("project src/app", "project src/lib", false),
            ("project src/app", "tree", false),
            ("command 00", "command 00", true),
            ("command 00", "command 11", false),
        ] {
            assert_eq!(claim(build, "Release", &bins).covers(&unfinished(entry)), covered, "{build} over {entry}");
        }
        assert!(!claim("tree", "Debug", &bins).covers(&unfinished("tree")), "another configuration");
        for changed in [
            Unfinished {
                framework: Some("net10.0".to_owned()),
                ..unfinished("tree")
            },
            Unfinished {
                runtime: Some("win-x64".to_owned()),
                ..unfinished("tree")
            },
            Unfinished {
                configuration: None,
                ..unfinished("tree")
            },
        ] {
            assert!(!claim("tree", "Release", &bins).covers(&changed), "{changed:?}");
        }
    }

    /// The same command brings back what the cut one did under whatever globs it has, while a build of a project or the tree
    /// is made good only by globs that reach its bins.
    #[test]
    fn a_claim_covers_an_install_of_its_own_command_whatever_its_globs() {
        let data = globs(&[".tmp/*.jsonl"]);
        for (build, entry, covered) in [
            ("command 00", "command 00", true),
            ("command 00", "command 11", false),
            ("tree", "command 00", false),
            ("tree", "tree", false),
            ("project src/app", "project src/app", false),
        ] {
            assert_eq!(claim(build, "Release", &data).covers(&unfinished(entry)), covered, "{build} over {entry}");
        }
        assert!(
            !claim("command 00", "Debug", &data).covers(&unfinished("command 00")),
            "another configuration"
        );
    }

    #[test]
    fn globs_reach_a_project_s_bin_where_they_match_it() {
        for (glob, project, reached) in [
            ("**/bin/**", Some("src/app"), true),
            ("**/bin/**", Some("."), true),
            ("**/bin/Release/*.exe", Some("src/app"), true),
            ("src/App/bin/**", Some("src/app"), true),
            ("src/App/**", Some("src/app"), true),
            ("src/Lib/bin/**", Some("src/app"), false),
            ("bin/**", Some("src/app"), false),
            ("**/bin/**/TestResults/**", Some("src/app"), false),
            ("src/Lib/bin/**", None, true),
            ("**/TestResults/**", None, false),
            ("out/**", None, false),
        ] {
            assert_eq!(reaches_bin(&globs(&[glob]), project), reached, "{glob} for {project:?}");
        }
    }

    #[test]
    fn a_build_is_named_by_what_its_words_build() {
        let folder = std::env::current_dir().expect("the test has a working folder");
        let kind = |text: &str, subfolder: &str| build_kind(&words(text), &folder, subfolder);
        for (text, subfolder, expected) in [
            ("dotnet build App.slnx -c Release", "", "tree"),
            ("dotnet build App.slnx", "src/", "tree"),
            ("dotnet test", "", "tree"),
            (r"dotnet build src\App\App.csproj", "", "project src/app"),
            ("dotnet run --project src/App", "", "project src/app"),
            ("dotnet build App.csproj", "", "project ."),
        ] {
            assert_eq!(kind(text, subfolder), expected, "{text} in {subfolder:?}");
        }
        let hashed = |text: &str, subfolder: &str| {
            let kind = kind(text, subfolder);
            assert!(kind.strip_prefix("command ").is_some_and(|hash| hash.len() == 64), "{text}: {kind}");
            kind
        };
        let tool = hashed("tool.exe pack all", "");
        assert_eq!(hashed("tool.exe pack all", ""), tool, "the same words are the same build");
        assert_ne!(hashed("tool.exe pack one", ""), tool, "other words");
        assert_ne!(hashed("tool.exe pack all", "src/"), tool, "the same words in another folder");
        assert_eq!(
            hashed("tool.exe pack all", "src/"),
            hashed("tool.exe pack all", "src"),
            "one folder however it ends"
        );
        hashed("dotnet build", "src/");
        hashed("dotnet build no-such-folder", "");
        hashed("dotnet test src/App.csproj --no-build", "");
    }

    #[test]
    fn a_build_that_is_not_in_place_is_named_elsewhere_by_its_folder_and_words() {
        let folder = std::env::current_dir().expect("the test has a working folder");
        let kind = |text: &str, subfolder: &str| build_kind(&words(text), &folder, subfolder);
        for text in [
            "dotnet build App.sln -c Release -p:Configuration=Release",
            "dotnet build App.sln -c Release -o out",
            r"dotnet build src\App\App.csproj -c Release -o out",
        ] {
            let built = kind(text, "");
            assert!(built.strip_prefix("elsewhere ").is_some_and(|hash| hash.len() == 64), "{text}: {built}");
            assert_ne!(kind(text, "src"), built, "{text} in another folder");
            assert_eq!(kind(text, "src/"), kind(text, "src"), "{text} in one folder however it ends");
        }
    }

    /// Only under globs that reach a `bin` folder, and never by the build of one project.
    #[test]
    fn a_claim_covers_a_build_elsewhere_by_the_same_words_or_by_a_build_of_the_whole_tree_under_its_settings() {
        let folder = std::env::current_dir().expect("the test has a working folder");
        let (bins, out) = (globs(&["**/bin/**"]), globs(&["out/**"]));
        let elsewhere = build_kind(&words("dotnet build App.sln -c Release -p:Configuration=Release"), &folder, "");
        let other = build_kind(&words("dotnet build App.sln -c Release -o out"), &folder, "");
        for (build, configuration, globs, covered) in [
            (elsewhere.as_str(), "Release", &bins, true),
            (&elsewhere, "Release", &out, false),
            (&other, "Release", &bins, false),
            ("tree", "Release", &bins, true),
            ("tree", "Release", &out, false),
            ("tree", "Debug", &bins, false),
            ("project src/app", "Release", &bins, false),
        ] {
            assert_eq!(
                claim(build, configuration, globs).covers(&unfinished(&elsewhere)),
                covered,
                "{build} -c {configuration} under {globs:?}"
            );
        }
    }

    #[test]
    fn a_build_elsewhere_vetoes_its_own_configuration_alone() {
        let read = OutputsFromRead::Record(record(vec![unfinished("elsewhere 00")]));

        assert!(vetoed(&read, Some("release")).is_some(), "its own");
        assert_eq!(vetoed(&read, Some("Debug")), None, "another");
    }
}
