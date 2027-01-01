//! An install in the record of the worktree's outputs ([`v1::OutputsFrom`]): opened before its first move, when the record
//! stops naming a whole set and may name the install as unfinished ([`open`]), and settled after its last, when the
//! worktree's nothing-back record, that record and the pending marker are written in one hold of the records lock
//! ([`settle`]). A gate killed between the two leaves a record that trusts none of the files it moved.

use std::collections::HashMap;

use gate_inputs::archive::Item;
use gate_router::{build_settings, dotnet_builds, is_dotnet, names_bin_folder};
use gate_state::v1::{self, OutputsFrom, OutputsFromRead, Unfinished};

use super::{Fetched, Installed, Kind, Unmet};
use crate::no_build::remove_built_here;
use crate::remote::client::Attempt;
use crate::remote::outputs::rewalk::{self, Own};
use crate::remote::outputs::{Bringing, Cause, from};
use crate::remote::payload::run_nonce;
use crate::remote::worktree_lock::Locked;
use crate::remote::{RemoteCall, hold_records};

/// What [`open`] wrote to the record of the worktree's outputs.
#[derive(Debug)]
pub(super) struct Opened {
    /// The record's new id, and that of the install's unfinished entry when it added one.
    id: String,
    /// Whether the id it replaced was the one the run read before its manifest, so nothing else changed the outputs since.
    unmoved: bool,
}

/// How an install ended, as [`settle`] writes it down.
#[derive(Debug)]
pub(super) struct Outcome {
    /// Whether it left the PC every output the box packed ([`Installed::complete`]).
    pub(super) complete: bool,
    /// Whether a refetch of the same archive would be refused the same way ([`Kind::Deterministic`]).
    refused: bool,
    /// Whether every move ended and no member under a `bin` folder was left out for a reason that makes it incomplete.
    bins_whole: bool,
    /// The members it moved into place or left there as they were, by their paths' simple uppercase, each with what it must
    /// still be when the outputs are walked again.
    own: HashMap<String, Own>,
}

impl Outcome {
    /// The outcome of an install whose every move ended, its members in place `own`.
    pub(super) fn of(installed: &Installed, own: HashMap<String, Own>) -> Outcome {
        let left_out = |(path, skip): &(String, super::Skip)| skip.keeps_marker() && names_bin_folder(path);
        Outcome {
            complete: installed.complete(),
            refused: false,
            bins_whole: !installed.skipped.iter().any(left_out),
            own,
        }
    }

    /// The outcome of an install that ended short, as `unmet` says.
    pub(super) fn unmet(unmet: &Unmet) -> Outcome {
        Outcome {
            complete: false,
            refused: matches!(unmet, Unmet::Refused(refused) if refused.kind == Kind::Deterministic),
            bins_whole: false,
            own: HashMap::new(),
        }
    }
}

/// Opens `attempt`'s install, about to move `items`, in the record of the worktree's outputs, in one hold of the records
/// lock: the record gets a new id and names no whole set, and one that moves a file under a `bin` folder for a command
/// that may build ([`may_build`]), or that built as its `--no-build` was dropped ([`from::dropped_no_build`]), is named as
/// unfinished, the built-here record removed first, since the bins are no longer those of a build here. `opened` is what
/// it wrote, left as it was for an install with nothing to move, which opens nothing. The caller holds the worktree's
/// lock.
///
/// # Errors
///
/// Why it cannot be opened, before any file was moved: the install then moves none and keeps the command's status.
pub(super) fn open(attempt: &Attempt<'_, '_>, items: &[Item], opened: &mut Option<Opened>) -> Result<(), Unmet> {
    if !items.is_empty() {
        let bins = items.iter().any(|item| names_bin_folder(&item.entry.path));
        *opened = Some(opened_in_record(attempt, bins).map_err(Unmet::Unlocked)?);
    }
    Ok(())
}

/// The opening [`open`] writes for an install that moves a file under a `bin` folder or not, as `bins` says; else why it
/// cannot be written.
fn opened_in_record(attempt: &Attempt<'_, '_>, bins: bool) -> Result<Opened, String> {
    let call = attempt.call;
    let base = call.base_key();
    let _records = hold_records(call.state, base).map_err(|line| line.strip_prefix("gate: ").unwrap_or(&line).to_owned())?;
    let path = v1::outputs_from_path(call.state_dir, base);
    let (unmoved, mut mixed) = match v1::outputs_from_read(&path) {
        OutputsFromRead::Record(record) => (from::is_the_one_read(attempt, &record.id), record.mixed),
        // The run's own reading wrote a record over any of these before its manifest, so nothing it knew of is lost here.
        OutputsFromRead::Missing | OutputsFromRead::Alias(_) | OutputsFromRead::Unreadable => (false, Vec::new()),
    };
    let id = run_nonce();
    if bins && (may_build(call.given) || from::dropped_no_build(attempt)) {
        remove_built_here(&v1::built_here_path(call.state_dir, base)).map_err(|error| format!("cannot remove the built-here record: {error}"))?;
        add(&mut mixed, unfinished(attempt, &id));
    }
    let record = OutputsFrom {
        id: id.clone(),
        whole: None,
        mixed,
    };
    v1::write_outputs_from(&path, &record).map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    Ok(Opened { id, unmoved })
}

/// Whether the command of the words `given` may write build outputs: a dotnet build, or any command that is not dotnet's,
/// whose words say nothing of what it does.
fn may_build(given: &[String]) -> bool {
    dotnet_builds(given) || !is_dotnet(given)
}

/// The entry of `attempt`'s install, opened under the id `id`: what the builder built, under the settings the run was given.
fn unfinished(attempt: &Attempt<'_, '_>, id: &str) -> Unfinished {
    let call = attempt.call;
    let settings = build_settings(call.given);
    Unfinished {
        id: id.to_owned(),
        host: call.builder.alias.clone(),
        build: from::built_by(attempt),
        configuration: settings.configuration,
        framework: settings.framework,
        runtime: settings.runtime,
    }
}

/// Adds `entry` to `mixed` in place of any of the same build under the same settings, so installs of one build cut again
/// and again leave one entry.
fn add(mixed: &mut Vec<Unfinished>, entry: Unfinished) {
    let settings = from::settings_of(&entry);
    mixed.retain(|other| other.build != entry.build || !from::settings_of(other).same_as(&settings));
    mixed.push(entry);
}

/// Settles `attempt`'s install of `fetched`, which ended as `outcome` says, and lets the worktree's `locks` go. In one hold
/// of the records lock, and in this order, so a kill between two of them leaves the worktree trusted no more than it is:
///
/// - The worktree's nothing-back record, left as the run's end will leave it ([`Attempt::leave_nothing_back_held`]), so a
///   send of this PC's build that waited for the worktree never reads files the install left mixed.
/// - The record of the worktree's outputs ([`Settling::settled`]).
/// - The pending marker, removed where [`Settling::clears_marker`] says so.
///
/// Before that hold, an install that would claim the whole set but for a change of the outputs made since the run read them
/// walks them again ([`Settling::walked`]), under the worktree's lock alone, as the walk hashes.
///
/// What fails is said. An install that never had the worktree's lock moved nothing and leaves the nothing-back record to
/// the run's end.
pub(super) fn settle(attempt: &mut Attempt<'_, '_>, fetched: &Fetched<'_>, outcome: &Outcome, opened: Option<&Opened>, locks: Vec<Locked>) {
    if locks.is_empty() && !outcome.refused {
        return;
    }
    let mut settling = Settling {
        fetched,
        outcome,
        opened,
        clean_at: None,
    };
    if !locks.is_empty() {
        settling.clean_at = settling.walked(attempt);
    }
    // A park that hung is said, so its case fails.
    #[cfg(feature = "test-seams")]
    if let Err(why) = attempt.park_at("install-claiming") {
        attempt.say(format!("gate: {why}"));
    }
    for line in settling.written(attempt, !locks.is_empty()) {
        attempt.say(line);
    }
    drop(locks);
}

/// An install as [`settle`] judges it: what it fetched, how it ended, what its opening wrote, if it was opened, and the
/// record's id under which a second walk found the outputs changed by nothing but the install, if one did.
struct Settling<'s, 'f> {
    fetched: &'s Fetched<'f>,
    outcome: &'s Outcome,
    opened: Option<&'s Opened>,
    clean_at: Option<String>,
}

impl Settling<'_, '_> {
    /// Walks the outputs once more for an install that would claim the whole set ([`Settling::claims`]) where the record had
    /// another id than the one the run read before the install opened it, or finds one now for an install that opened
    /// nothing: the record's id as the walk began, when the install's own files are as it left them and no other differs from the
    /// run's manifest ([`rewalk::unchanged`]). The caller holds the worktree's lock.
    fn walked(&self, attempt: &mut Attempt<'_, '_>) -> Option<String> {
        if self.opened.is_some_and(|opened| opened.unmoved) || !self.claims(attempt.call) {
            return None;
        }
        let id = from::moved_to(attempt)?;
        let stands = self.opened.is_none_or(|opened| opened.id == id);
        (stands && rewalk::unchanged(attempt, self.fetched.manifest, &self.outcome.own)).then_some(id)
    }

    /// Writes what [`settle`] writes, the nothing-back record only for an install that `held` the worktree's lock: the
    /// lines saying what failed.
    fn written(&self, attempt: &Attempt<'_, '_>, held: bool) -> Vec<String> {
        let call = attempt.call;
        let _records = match hold_records(call.state, call.base_key()) {
            Ok(records) => records,
            Err(line) => return vec![line],
        };
        let brought_back = self.fetched.brought_back(call, self.outcome.complete);
        let (nothing_back, mut said) = if held {
            attempt.leave_nothing_back_held(brought_back)
        } else {
            (false, Vec::new())
        };
        said.extend(self.recorded(attempt, nothing_back).err());
        said
    }

    /// Writes the record of the worktree's outputs as [`Settling::settled`] leaves it, then removes the pending marker
    /// where [`Settling::clears_marker`] says so; else the line saying what failed, a record that cannot be written keeping
    /// the marker. A record that is not of the format, as an older gate leaves it, says nothing of this run: it stays.
    fn recorded(&self, attempt: &Attempt<'_, '_>, nothing_back: bool) -> Result<(), String> {
        let call = attempt.call;
        let path = v1::outputs_from_path(call.state_dir, call.base_key());
        let OutputsFromRead::Record(record) = v1::outputs_from_read(&path) else {
            return Ok(());
        };
        // A park that hung is said, so its case fails.
        #[cfg(feature = "test-seams")]
        attempt.park_at("install-claim-read").map_err(|why| format!("gate: {why}"))?;
        let unmoved = self.opened.map_or_else(
            || from::is_the_one_read(attempt, &record.id),
            |opened| opened.unmoved && opened.id == record.id,
        );
        let claims = (unmoved || self.clean_at.as_ref() == Some(&record.id)) && self.claims(call);
        let settled = self.settled(attempt, record.clone(), (unmoved, claims, nothing_back));
        if settled != record {
            from::written(&path, &settled)?;
        }
        if self.clears_marker(attempt, &settled, (unmoved, claims)) {
            from::cleared(self.fetched.marker)
        } else {
            Ok(())
        }
    }

    /// `record` once the install is settled, `unmoved` saying whether nothing but the install changed the outputs since the
    /// run read them, `claims` whether the run claims the whole set, and `nothing_back` whether the run's build was written
    /// into the nothing-back record. The install's own unfinished entry goes when it was, as the record says the same, or when
    /// every bin came back ([`Outcome::bins_whole`]). A whole set is named by the run's own claim
    /// ([`from::claimed_over`]), or only while unmoved as the one that stood before the install, put back for a complete one
    /// after a send that landed, whose builder built nothing.
    fn settled(&self, attempt: &Attempt<'_, '_>, mut record: OutputsFrom, (unmoved, claims, nothing_back): (bool, bool, bool)) -> OutputsFrom {
        if let Some(opened) = self.opened
            && (nothing_back || self.outcome.bins_whole)
        {
            record.mixed.retain(|entry| entry.id != opened.id);
        }
        if claims {
            return from::claimed_over(attempt.call, record);
        }
        if unmoved && self.puts_back(attempt) {
            record.whole = Some(from::whole_of(attempt.call));
        }
        record
    }

    /// Whether the whole set that stood before the install is put back: it was the run's own, the install is complete, and
    /// the run's send of the PC's build landed, so its builder built nothing and no marker says otherwise.
    fn puts_back(&self, attempt: &Attempt<'_, '_>) -> bool {
        self.outcome.complete && attempt.send_landed() && from::was_whole(attempt)
    }

    /// Whether the install brought the worktree's outputs back whole: a complete one of a passing run with output globs,
    /// unless the route withheld the run's outputs or its bins ([`from::may_claim`]), whose other globs came back while the
    /// PC's bins are stale.
    fn claims(&self, call: &RemoteCall<'_>) -> bool {
        self.outcome.complete && self.fetched.bringing() == Bringing::Outputs && !self.fetched.globs.is_empty() && from::may_claim(call)
    }

    /// Whether the run has failure output globs alone, and every file the box holds under them came back.
    fn brought_failure_files(&self) -> bool {
        self.fetched.globs.is_empty() && self.outcome.complete && !self.fetched.names_skipped
    }

    /// Whether the pending marker goes, the record left as `settled`, `unmoved` and `claims` as [`Settling::settled`] has
    /// them: with the run's claim, on a passing run's refusal a
    /// refetch would repeat where the whole set is the run's own ([`from::is_own`]) and the route withheld none of its files
    /// ([`from::may_claim`]), and for a run with failure output globs alone, which never claims, once a failed command's files
    /// all came back, where the run wrote the marker itself ([`from::may_unmark`]). A command that was cut short keeps it.
    fn clears_marker(&self, attempt: &Attempt<'_, '_>, settled: &OutputsFrom, (unmoved, claims): (bool, bool)) -> bool {
        match self.fetched.bringing() {
            Bringing::Outputs if self.outcome.refused => from::may_claim(attempt.call) && from::is_own(attempt.call, settled),
            Bringing::Outputs => claims,
            Bringing::Reports(_, Cause::Failed) => self.brought_failure_files() && from::may_unmark(attempt, unmoved),
            Bringing::Reports(..) => false,
        }
    }
}

/// The cases drive the client's own attempt, which only the `test-seams` feature builds.
#[cfg(all(test, feature = "test-seams"))]
#[expect(clippy::expect_used, reason = "a test that cannot make its files must fail loudly")]
mod tests {
    use std::collections::HashMap;
    use std::fs::{self, OpenOptions};
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::Path;
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    use gate_state::StateRoot;
    use gate_state::v1::{self, OutputsFrom, OutputsFromRead, Unfinished};
    use gate_win32::{Interrupt, NamedMutex};
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

    use super::{Outcome, open, settle};
    use crate::outputs::glob::Globs;
    use crate::outputs::manifest::Manifest;
    use crate::remote::client::{Attempt, End};
    use crate::remote::git::TEST_HANG_GUARD;
    use crate::remote::hold_records;
    use crate::remote::install::tests::seams::{call_in, landed_send, nowhere, packed_archive, whole_set};
    use crate::remote::install::tests::{BOX_WORK, an_hour_ago, entry, files_below, manifest_hashed, put, scratch, this_run};
    use crate::remote::install::{Fetched, INSTALL, installing};
    use crate::remote::outputs::{Archive, Cause, Narrowed, from};
    use crate::remote::worktree_lock::tests::lock_name;

    /// The work-folder key of every call here, and that of a later folder of the same worktree.
    const KEY: &str = "app-1a2b3c4d";
    const LATER: &str = "app-1a2b3c4d-2";
    /// The id of every record planted here.
    const ID: &str = "00000000000000000000000000000000";
    const BUILD: &str = "dotnet build -c Release";
    const NO_BUILD_TEST: &str = "dotnet test -c Release --no-build";
    const TOOL: &str = "tool.exe pack";
    const BINS: &str = "**/bin/**";
    const REPORTS: &str = "**/TestResults/**";
    const REPORT: &str = "bin/Release/TestResults/a.trx";

    fn words(text: &str) -> Vec<String> {
        text.split(' ').map(str::to_owned).collect()
    }

    /// `given` without its `--no-build`, with the word the router adds for a build.
    fn stamped(given: &[String]) -> Vec<String> {
        let kept = given.iter().filter(|word| *word != "--no-build").cloned();
        kept.chain(["-p:SourceRevisionId=0123abcd".to_owned()]).collect()
    }

    /// The record of a whole set of the call's builder in the work folder `folder`.
    fn whole_in(folder: &str) -> OutputsFrom {
        OutputsFrom {
            id: ID.to_owned(),
            whole: Some(whole_set("builder", folder)),
            mixed: Vec::new(),
        }
    }

    /// An outputs install as a case here varies it, its record that of a whole set of its own before it.
    #[expect(
        clippy::struct_excessive_bools,
        reason = "each flag is an independent fact of the run a case varies, named where it is set"
    )]
    struct Case<'c> {
        given: &'c str,
        /// The files the box packed.
        members: &'c [&'c str],
        /// The run's output globs; none for a run with failure output globs alone.
        globs: &'c [&'c str],
        /// The work folder of the whole set the record names before the run.
        folder: &'c str,
        /// Whether the pending marker stood before the run.
        marked: bool,
        /// How the command ended, for the install of a run that did not pass.
        cut: Option<Cause>,
        /// Whether an install of the same command was cut before the run, its unfinished entry in the record.
        cut_before: bool,
        /// Whether the route dropped the run's bin globs.
        bins_withheld: bool,
        /// Whether the run's `--no-build` was dropped, its bin globs withheld.
        dropped: bool,
        /// The configuration of the nothing-back record that stood before the run, if one did.
        standing: Option<&'c str>,
        /// Whether the run's send of the PC's build landed.
        landed: bool,
        /// The member whose PC file something holds open.
        in_use: Option<&'c str>,
        /// Whether a Ctrl+C comes before the second file's move.
        interrupted: bool,
        names_skipped: bool,
        /// What is done to the record at this path once the run read it.
        meanwhile: fn(&Path),
    }

    /// What a [`Case`] left.
    struct Left {
        end: End,
        complete: bool,
        record: OutputsFromRead,
        files: Vec<String>,
        marked: bool,
        nothing_back: bool,
        /// The configurations the builds of the nothing-back record left name, the last build's first.
        configurations: Vec<String>,
        log: String,
    }

    impl Left {
        /// The work folder of the whole set the record names, and what its unfinished installs built.
        fn said(&self) -> (Option<&str>, Vec<&str>) {
            let OutputsFromRead::Record(record) = &self.record else {
                return (None, Vec::new());
            };
            let folder = record.whole.as_ref().map(|whole| whole.folder.as_str());
            (folder, record.mixed.iter().map(|entry| entry.build.as_str()).collect())
        }
    }

    impl<'c> Case<'c> {
        fn of(given: &'c str, members: &'c [&'c str]) -> Case<'c> {
            Case {
                given,
                members,
                globs: &[BINS, REPORTS],
                folder: KEY,
                marked: false,
                cut: None,
                cut_before: false,
                bins_withheld: false,
                dropped: false,
                standing: None,
                landed: false,
                in_use: None,
                interrupted: false,
                names_skipped: false,
                meanwhile: |_| {},
            }
        }

        /// The case of a run with failure output globs alone, whose command failed over a report.
        fn failure_only() -> Case<'c> {
            Case {
                globs: &[],
                folder: LATER,
                cut: Some(Cause::Failed),
                ..Case::of(TOOL, &[REPORT])
            }
        }

        /// What the case's install left, in the scratch folder `settle-<name>`.
        fn left(&self, name: &str) -> Left {
            let folder = scratch(&format!("settle-{name}"));
            let (root, source, state) = (folder.join("root"), folder.join("source"), folder.join("state"));
            fs::create_dir_all(&root).expect("the worktree can be made");
            fs::create_dir_all(state.join("remote")).expect("the remote folder can be made");
            for member in self.members {
                put(&source, member, b"box");
            }
            let held = self.in_use.map(|path| {
                let file = put(&root, path, b"pc");
                OpenOptions::new()
                    .read(true)
                    .share_mode(FILE_SHARE_READ)
                    .open(file)
                    .expect("the file can be held")
            });
            let manifest = self.in_use.map_or_else(Manifest::default, |path| manifest_hashed(&root, &[path]));
            let archive = Archive::new(&root, packed_archive(&folder, &source, "outputs.tar.zst"));
            let record = v1::outputs_from_path(&state, KEY);
            let marker = v1::outputs_pending_path(&state, KEY);
            if self.marked {
                fs::write(&marker, "").expect("the marker can be written");
            }
            let globs: Vec<String> = self.globs.iter().map(|&glob| glob.to_owned()).collect();
            let narrowed = Globs::new(&[BINS.to_owned(), REPORTS.to_owned()]).expect("the globs are well formed");
            let (given, sent, plan) = (words(self.given), words("dotnet test -c Release"), landed_send());
            let (root_text, log) = (root.to_string_lossy().into_owned(), folder.join("out.log"));
            let mut call = call_in(&root_text, &state, &log);
            (call.given, call.words, call.outputs) = (&given, &given, &globs);
            call.bins_withheld = self.bins_withheld;
            if self.landed {
                (call.words, call.send, call.outputs_withheld) = (&sent, Some(&plan), true);
            }
            if self.dropped {
                (call.words, call.dropped_no_build, call.outputs_withheld) = (&sent, true, true);
            }
            let nothing_back = v1::nothing_back_path(&state, KEY);
            if let Some(configuration) = self.standing {
                v1::write_nothing_back(&nothing_back, &standing_record(configuration)).expect("the record can be written");
            }
            if self.interrupted {
                call.interrupt = Some(Interrupt::install().expect("the console handler is installed"));
            }
            let transport = nowhere();
            let mut attempt = Attempt::for_tests(&call, &transport);
            attempt.interrupt_at = self.interrupted.then_some(INSTALL);
            let mut before = whole_in(self.folder);
            if self.cut_before {
                before.mixed.push(super::unfinished(&attempt, &"2".repeat(32)));
            }
            v1::write_outputs_from(&record, &before).expect("the record can be written");
            from::at_manifest(&mut attempt);
            if !self.landed {
                fs::write(&marker, "").expect("the marker can be written");
            }
            (self.meanwhile)(&record);
            let fetched = Fetched {
                archive: &archive,
                stage: folder.join("stage"),
                marker: (!self.landed && !self.dropped).then_some(marker.as_path()),
                manifest: &manifest,
                globs: &globs,
                count: Some(1),
                main_tree: BOX_WORK.to_owned(),
                sibling_trees: Vec::new(),
                started: Instant::now(),
                snapshot: an_hour_ago(),
                pulled: Duration::ZERO,
                reports: self.cut.map(|cause| (&narrowed, Narrowed::Outputs, cause)),
                names_skipped: self.names_skipped,
            };

            let (end, complete) = installing(&mut attempt, &fetched, TEST_HANG_GUARD);

            drop(held);
            Left {
                end,
                complete,
                record: v1::outputs_from_read(&record),
                files: files_below(&root),
                marked: marker.exists(),
                nothing_back: nothing_back.exists(),
                configurations: fs::read(&nothing_back)
                    .iter()
                    .flat_map(|bytes| v1::nothing_back_record(bytes).expect("the record reads").builds())
                    .filter_map(|build| build.configuration)
                    .collect(),
                log: fs::read_to_string(&log).expect("the log can be read"),
            }
        }
    }

    /// The nothing-back record of a build of `configuration`.
    fn standing_record(configuration: &str) -> v1::NothingBackRecord {
        v1::NothingBackRecord {
            host: "mac-1".to_owned(),
            configuration: Some(configuration.to_owned()),
            ..v1::NothingBackRecord::default()
        }
    }

    /// Another's change of the outputs: the record at `path` under an id no run here read.
    fn moved_on(path: &Path) {
        let record = OutputsFrom {
            id: "1".repeat(32),
            ..whole_in(LATER)
        };
        v1::write_outputs_from(path, &record).expect("the record can be written");
    }

    /// Another's change of the outputs ([`moved_on`]) that added a file under a `bin` folder of the worktree.
    fn moved_on_adding(path: &Path) {
        moved_on(path);
        let folder = path.ancestors().nth(3).expect("the record lies in the case's state folder");
        put(&folder.join("root"), "bin/other.dll", b"another's");
    }

    /// The install moves nothing when its opening cannot be written, here for a folder at the record's name: the command's
    /// status and the marker stand, and the nothing-back record says the build is not here.
    #[test]
    fn an_install_that_cannot_be_opened_moves_nothing_and_keeps_the_status() {
        let left = Case {
            meanwhile: |path| {
                fs::remove_file(path).expect("the record can be removed");
                fs::create_dir(path).expect("the folder can be made");
            },
            ..Case::of(BUILD, &["bin/a.txt"])
        }
        .left("unopened");

        assert!(matches!(left.end, End::Status(0)), "{:?}: {}", left.end, left.log);
        assert!(!left.complete, "{}", left.log);
        assert_eq!(left.files, Vec::<String>::new(), "no file moved: {}", left.log);
        assert!(left.log.contains("gate: remote outputs not brought back: cannot write "), "{}", left.log);
        assert!(left.marked, "the next run asks for every output: {}", left.log);
        assert!(left.nothing_back, "a run here builds first: {}", left.log);
    }

    /// What became of the `--no-build` of a run's words.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum NoBuild {
        /// The builder ran the words as given.
        Kept,
        /// The route dropped it.
        Dropped,
        /// It was dropped as the planned send of the PC's build did not land.
        Unsent,
        /// The planned send landed, so the builder kept it.
        Landed,
    }

    /// What an open of the files `members` for the command `given` leaves over a whole set and a build here: the record, and
    /// whether the built-here record stands. The worktree is the test's own folder, which a project's key is read against. A
    /// run that may lose its `--no-build`, as `no_build` says, carries the words without it, stamped as the router stamps them.
    fn opened(name: &str, given: &[&str], member: &str, no_build: NoBuild) -> (OutputsFrom, bool) {
        let folder = scratch(&format!("open-{name}"));
        let root = std::env::current_dir().expect("the test has a working folder");
        let state = folder.join("state");
        fs::create_dir_all(state.join("remote")).expect("the remote folder can be made");
        let (path, built_here) = (v1::outputs_from_path(&state, KEY), v1::built_here_path(&state, KEY));
        v1::write_outputs_from(&path, &whole_in(KEY)).expect("the record can be written");
        fs::write(&built_here, "{}").expect("the built-here record can be written");
        let (root_text, log) = (root.to_string_lossy().into_owned(), folder.join("out.log"));
        let (transport, plan) = (nowhere(), landed_send());
        for given in given {
            let given = words(given);
            let ran = if no_build == NoBuild::Kept { given.clone() } else { stamped(&given) };
            let mut call = call_in(&root_text, &state, &log);
            (call.given, call.words) = (&given, &ran);
            call.dropped_no_build = matches!(no_build, NoBuild::Dropped | NoBuild::Unsent);
            call.send = matches!(no_build, NoBuild::Unsent | NoBuild::Landed).then_some(&plan);
            let attempt = Attempt::for_tests(&call, &transport);
            open(&attempt, &this_run(&[entry(member)]), &mut None).expect("the install can be opened");
        }
        match v1::outputs_from_read(&path) {
            OutputsFromRead::Record(record) => (record, built_here.exists()),
            other => unreachable!("an open leaves a record: {other:?}"),
        }
    }

    /// Every open drops the whole set under a new id; one adds the install's own entry, and forgets the builds here, only
    /// when a bin is about to move for a command that may build, or for one whose `--no-build` was dropped, whose entry names
    /// what the builder built.
    #[test]
    fn an_open_names_the_install_as_unfinished_when_a_command_that_may_build_moves_a_bin() {
        let of_project = "dotnet test src/App/App.csproj -c Release --no-build";
        for (name, given, member, no_build, built) in [
            ("build", BUILD, "bin/a.dll", NoBuild::Kept, Some("tree")),
            ("build-report", BUILD, REPORT, NoBuild::Kept, None),
            ("no-build", NO_BUILD_TEST, "bin/a.dll", NoBuild::Kept, None),
            ("project-no-build", of_project, "src/App/bin/a.dll", NoBuild::Kept, None),
            (
                "project-dropped",
                of_project,
                "src/App/bin/a.dll",
                NoBuild::Dropped,
                Some("project src/app"),
            ),
            (
                "project-unsent",
                of_project,
                "src/App/bin/a.dll",
                NoBuild::Unsent,
                Some("project src/app"),
            ),
            ("project-landed", of_project, "src/App/bin/a.dll", NoBuild::Landed, None),
            ("tool", TOOL, "src/app/bin/a.dll", NoBuild::Kept, Some("command ")),
            ("tool-report", TOOL, REPORT, NoBuild::Kept, None),
            ("tool-data", TOOL, "out/a.txt", NoBuild::Kept, None),
        ] {
            let (record, built_here) = opened(name, &[given], member, no_build);

            assert_ne!(record.id, ID, "{name}: the id moves");
            assert_eq!(record.whole, None, "{name}: no whole set while files move");
            let entries: Vec<&str> = record.mixed.iter().map(|entry| entry.build.as_str()).collect();
            match built {
                None => assert_eq!(entries, Vec::<&str>::new(), "{name}"),
                Some(build) => {
                    assert!(entries.len() == 1 && entries[0].starts_with(build), "{name}: {entries:?}");
                    assert_eq!((record.mixed[0].host.as_str(), &record.mixed[0].id), ("builder", &record.id), "{name}");
                }
            }
            assert_eq!(built_here, built.is_none(), "{name}: the built-here record goes with an entry");
        }
    }

    /// The unfinished entry of a run whose `--no-build` was dropped is named by its own words without that one, never by the
    /// router's stamp, so a whole pull of the same command without the word makes it good.
    #[test]
    fn a_dropped_run_s_entry_is_the_one_its_command_without_no_build_claims() {
        let folder = scratch("dropped-name");
        let (root, log) = (folder.to_string_lossy().into_owned(), folder.join("out.log"));
        let (given, plain) = (words(NO_BUILD_TEST), words("dotnet test -c Release"));
        let ran = stamped(&given);
        let transport = nowhere();
        let mut dropped = call_in(&root, &folder, &log);
        (dropped.given, dropped.words, dropped.dropped_no_build, dropped.subfolder) = (&given, &ran, true, "src/");
        let mut again = call_in(&root, &folder, &log);
        (again.given, again.words, again.subfolder) = (&plain, &plain, "src/");

        let entry = super::unfinished(&Attempt::for_tests(&dropped, &transport), ID);

        assert!(entry.build.starts_with("command "), "{entry:?}");
        assert_eq!(entry.build, from::build_of(&again));
        let record = OutputsFrom {
            mixed: vec![entry],
            ..whole_in(KEY)
        };
        assert_eq!(from::claimed_over(&again, record).mixed, [], "the claim drops it");
    }

    #[test]
    fn an_open_replaces_the_unfinished_entry_of_the_same_build_and_settings() {
        let (record, _) = opened(
            "again",
            &[BUILD, "dotnet build -c Debug", "dotnet build -c release"],
            "bin/a.dll",
            NoBuild::Kept,
        );

        let entries: Vec<(&str, Option<&str>)> = record
            .mixed
            .iter()
            .map(|entry: &Unfinished| (entry.build.as_str(), entry.configuration.as_deref()))
            .collect();
        assert_eq!(entries, [("tree", Some("Debug")), ("tree", Some("release"))]);
    }

    /// The install's own entry goes at an orderly end: with the nothing-back record that says the same, or with every bin in
    /// place. It stays where a command that is not dotnet's left a bin out or was cut in the moves.
    #[test]
    fn an_install_s_own_entry_stays_only_where_bins_were_left_out_and_nothing_else_says_so() {
        let both = &["bin/a.dll", "bin/b.dll"][..];
        let short = |given| Case {
            in_use: Some("bin/a.dll"),
            ..Case::of(given, both)
        };
        let failed = |given| Case {
            cut: Some(Cause::Failed),
            ..Case::of(given, both)
        };
        let interrupted = Case {
            interrupted: true,
            ..Case::of(TOOL, both)
        };
        let raced = Case {
            meanwhile: moved_on,
            ..Case::of(TOOL, both)
        };
        let raced_added = Case {
            meanwhile: moved_on_adding,
            ..Case::of(TOOL, both)
        };
        let over_debug = Case {
            standing: Some("Debug"),
            ..short(BUILD)
        };
        for (name, case, stays, whole) in [
            ("tool", Case::of(TOOL, both), false, true),
            ("tool-short", short(TOOL), true, false),
            ("build-short", short(BUILD), false, false),
            ("build-short-debug", over_debug, false, false),
            ("tool-failed", failed(TOOL), false, false),
            ("build-failed", failed(BUILD), false, false),
            ("tool-raced", raced, false, true),
            ("tool-raced-added", raced_added, false, false),
            // Last, as the interrupt it raises stands for the rest of the test's process.
            ("tool-interrupted", interrupted, true, false),
        ] {
            let left = case.left(name);

            let (folder, entries) = left.said();
            assert_eq!(entries.len(), usize::from(stays), "{name}: {entries:?}\n{}", left.log);
            assert_eq!(folder, whole.then_some(KEY), "{name}: {}", left.log);
            assert_eq!(left.marked, !whole, "{name}: the marker goes with the claim alone: {}", left.log);
        }
    }

    /// The entry of a run whose `--no-build` was dropped gives way to the nothing-back record, which names the run's build.
    #[test]
    fn a_dropped_run_s_entry_gives_way_to_the_record_of_its_build_over_any_that_stood() {
        let whole = |standing| Case {
            globs: &["src/App/**"],
            dropped: true,
            standing: Some(standing),
            ..Case::of(NO_BUILD_TEST, &["src/App/bin/a.dll", "src/App/bin/b.dll"])
        };
        let short = |standing| Case {
            in_use: Some("src/App/bin/a.dll"),
            ..whole(standing)
        };
        let cut = Case {
            interrupted: true,
            ..whole("Debug")
        };
        let both = &["Release", "Debug"][..];
        for (name, case, configurations) in [
            ("short-debug", short("Debug"), both),
            ("short-release", short("Release"), &["Release"]),
            ("whole-debug", whole("Debug"), both),
            // Last, as the interrupt it raises stands for the rest of the test's process.
            ("cut-debug", cut, both),
        ] {
            let left = case.left(&format!("dropped-{name}"));

            let (_, entries) = left.said();
            assert!(entries.is_empty(), "{name}: no entry stays: {entries:?}\n{}", left.log);
            assert_eq!(left.configurations, configurations, "{name}: the record's configurations");
        }
    }

    /// A complete install of a run whose bins the route withheld brings no build back: the unfinished entry of the same
    /// command and the marker stay, and no whole set is named.
    #[test]
    fn a_complete_install_with_its_bins_withheld_claims_nothing() {
        let left = Case {
            globs: &["out/**"],
            marked: true,
            cut_before: true,
            bins_withheld: true,
            ..Case::of(TOOL, &["out/a.txt"])
        }
        .left("bins-withheld");

        assert!(left.complete, "{}", left.log);
        let (whole, entries) = left.said();
        assert_eq!((whole, entries.len()), (None, 1), "{entries:?}: {}", left.log);
        assert!(left.marked, "the next run asks for every output: {}", left.log);
    }

    /// A dotnet build cut in the moves leaves the nothing-back record, which says for it what its own entry said.
    #[test]
    fn an_interrupted_build_s_own_entry_gives_way_to_the_nothing_back_record() {
        let left = Case {
            interrupted: true,
            ..Case::of(BUILD, &["bin/a.dll", "bin/b.dll"])
        }
        .left("build-interrupted");

        assert!(matches!(left.end, End::Interrupted), "{:?}: {}", left.end, left.log);
        assert_eq!(left.files.len(), 1, "one file moved: {}", left.log);
        assert!(left.nothing_back && left.marked, "{}", left.log);
        assert_eq!(left.said(), (None, Vec::new()), "{}", left.log);
    }

    /// The complete install of a run whose send landed puts the whole set back that its opening dropped, where that was its
    /// own and nothing else changed the outputs: its builder built nothing, and it left no marker to say otherwise.
    #[test]
    fn a_landed_send_s_complete_install_puts_its_own_whole_set_back() {
        let landed = || Case {
            landed: true,
            ..Case::of("dotnet test -c Release --no-build", &[REPORT])
        };
        let failed = Case {
            cut: Some(Cause::Failed),
            ..landed()
        };
        let another = Case { folder: LATER, ..landed() };
        let short = Case {
            in_use: Some(REPORT),
            members: &[REPORT, "bin/Release/TestResults/b.trx"],
            ..landed()
        };
        let not_landed = Case {
            cut: Some(Cause::Failed),
            ..Case::of("dotnet test -c Release", &[REPORT])
        };
        for (name, case, whole) in [
            ("landed", landed(), Some(KEY)),
            ("landed-failed", failed, Some(KEY)),
            ("landed-another", another, None),
            ("landed-short", short, None),
            ("not-landed", not_landed, None),
        ] {
            let left = case.left(name);

            assert_eq!(left.said(), (whole, Vec::new()), "{name}: {}", left.log);
        }
        let raced = Case {
            meanwhile: moved_on,
            ..landed()
        };
        assert_eq!(raced.left("landed-raced").said(), (None, Vec::new()), "the outputs changed meanwhile");
    }

    /// A run with failure output globs alone never claims a whole set, so its failed command's complete install removes the
    /// marker the run itself wrote, which would otherwise make every later one send everything.
    #[test]
    fn a_failure_only_run_s_complete_install_removes_the_marker_it_wrote_itself() {
        let only = Case::failure_only;
        let rows = [
            ("own-marker", only(), false),
            ("stood", Case { marked: true, ..only() }, true),
            (
                "own-stood",
                Case {
                    marked: true,
                    folder: KEY,
                    ..only()
                },
                true,
            ),
            (
                "withheld",
                Case {
                    bins_withheld: true,
                    ..only()
                },
                true,
            ),
            (
                "raced",
                Case {
                    meanwhile: moved_on,
                    ..only()
                },
                true,
            ),
            (
                "short",
                Case {
                    in_use: Some(REPORT),
                    ..only()
                },
                true,
            ),
            (
                "names",
                Case {
                    names_skipped: true,
                    ..only()
                },
                true,
            ),
            (
                "refused",
                Case {
                    members: &["out/a.txt"],
                    ..only()
                },
                true,
            ),
            (
                "killed",
                Case {
                    cut: Some(Cause::Killed),
                    ..only()
                },
                true,
            ),
            (
                "lost",
                Case {
                    cut: Some(Cause::Disconnected),
                    ..only()
                },
                true,
            ),
            ("output-globs", Case { globs: &[BINS], ..only() }, true),
        ];
        let mut wrong = Vec::new();
        for (name, case, stays) in rows {
            let left = case.left(&format!("only-{name}"));
            if left.marked != stays {
                wrong.push((name, left.log));
            }
        }

        assert_eq!(wrong, [], "the runs whose marker is not as said");
    }

    /// A refusal a refetch would repeat removes the marker only where the whole set is the run's own, and never for a run
    /// whose bins the route withheld.
    #[test]
    fn a_repeatable_refusal_keeps_the_marker_unless_the_whole_set_is_its_own() {
        for (name, folder, bins_withheld, stays) in [("own", KEY, false, false), ("later", LATER, false, true), ("withheld", KEY, true, true)] {
            let left = Case {
                folder,
                bins_withheld,
                ..Case::of(TOOL, &["out/a.txt"])
            }
            .left(&format!("refused-{name}"));

            assert!(matches!(left.end, End::Status(1)), "{:?}: {}", left.end, left.log);
            assert_eq!(left.marked, stays, "{name}: {}", left.log);
            assert_eq!(left.said().0, Some(folder), "nothing moved, so the record stands: {}", left.log);
        }
    }

    /// The worktree is let go only after the records' writes were made or given up. The other run holds the records lock
    /// from before the install's end until it has the worktree, so no record can be written meanwhile: it gets the
    /// worktree only once the install has given up its wait for the records lock and said so. The wait given up
    /// is the records lock's own.
    #[test]
    fn an_install_lets_the_worktree_go_only_after_its_records() {
        let folder = scratch("record-before-release");
        let (root, state_dir) = (folder.join("root"), folder.join("state"));
        fs::create_dir_all(&root).expect("the worktree can be made");
        fs::create_dir_all(state_dir.join("remote")).expect("the remote folder can be made");
        // A state root of the case's own, as its records lock is held for seconds that other cases must not wait out.
        let state = StateRoot::new(&state_dir.to_string_lossy(), None);
        let (root_text, log) = (root.to_string_lossy().into_owned(), folder.join("out.log"));
        let given = words(BUILD);
        let mut call = call_in(&root_text, &state_dir, &log);
        (call.state, call.words) = (&state, &given);
        let transport = nowhere();
        let mut attempt = Attempt::for_tests(&call, &transport);
        let locks = attempt.main_held(Duration::ZERO).expect("the worktree is free");
        let archive = Archive::new(&root, folder.join("outputs.tar.zst"));
        let manifest = Manifest::default();
        let fetched = Fetched {
            archive: &archive,
            stage: folder.join("stage"),
            marker: None,
            manifest: &manifest,
            globs: &[],
            count: None,
            main_tree: BOX_WORK.to_owned(),
            sibling_trees: Vec::new(),
            started: Instant::now(),
            snapshot: an_hour_ago(),
            pulled: Duration::ZERO,
            reports: None,
            names_skipped: false,
        };
        let short = Outcome {
            complete: false,
            refused: false,
            bins_whole: false,
            own: HashMap::new(),
        };
        let worktree = lock_name(&state, &root_text);
        let (ready, is_ready) = mpsc::channel();

        let said = thread::scope(|scope| {
            let other = scope.spawn(|| {
                let records = hold_records(&state, KEY).expect("the records lock is free");
                ready.send(()).expect("the install waits for the hold");
                let mutex = NamedMutex::open(&worktree).expect("the worktree's lock can be opened");
                let had = mutex.acquire_owned(TEST_HANG_GUARD).expect("the install lets the worktree go");
                let said = fs::read_to_string(&log).unwrap_or_default();
                drop((had, records));
                said
            });
            is_ready.recv().expect("the other run holds the records lock");
            settle(&mut attempt, &fetched, &short, None, locks);
            other.join().expect("the other run ends")
        });

        assert!(
            said.contains("another run held the worktree's records lock"),
            "the worktree was let go before the records were tried: {said:?}"
        );
    }
}
