//! The run's git in the work folder (`WorkGit`) and the back commit's git (`BackGit`).

use std::cell::Cell;
use std::fs::{self, File};
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::{Arc, PoisonError};

use gate_inputs::OUTPUT_CAP;
use gate_inputs::lfs::{ATTRIBUTES_FILES, RECHECKOUT_OUTPUT, UNSENT_LISTING, UNSENT_STATUS, no_storage, pointers_of, unsent_line, unsent_pointers};
use gate_router::escaped;
use gate_win32::NamedEvent;
use gate_wire::{BackNote, BackParent, LAYOUT_CHANGING, NotedRepo, back_none_line, back_note_lines};

use crate::boxside::forward::{ClientGone, OutputLock};
use crate::boxside::inputs;
use crate::boxside::lfs::{self, RunLfs};
use crate::boxside::packages;
use crate::boxside::preflight::{
    self, Failed, GIT_REDIRECTS, Git, GitClass, GitFailure, GitOutput, GitStep, GitStop, Pipe, Shared, Streams, git_failed,
};
use crate::boxside::run::{
    ADMINISTRATORS_SID, BACK_REF_RESET, BackFailed, CLEAR_TRIES, CLEAR_WAIT, Interrupted, Laid, NotCheckedOut, NotLaidOut, Repo, Request,
    TREE_LISTING, WARM_SUFFIX, back_commits_line, clear_work, client_gone, command_record, hold_folder, interrupted, layout_changed,
    missing_snapshot, no_head, plain_tree, ran_record, removed, said, spared_below, unopened_job_line, warm_record, write_layout,
};
use crate::boxside::stamping;
use crate::boxside::stop::terminate_and_wait;
use crate::boxside::tools;
use crate::console::Console;
use crate::git_direct;

#[cfg(doc)]
use crate::boxside::run::StopSignal;

#[cfg(doc)]
use gate_win32::OpenedJob;

#[cfg(doc)]
use gate_wire::trees;

/// The run readies a tree with git as it runs every other step, under the lock it holds.
impl preflight::TreeGit for WorkGit {
    fn run_step(&self, step: &str, args: &[&str], console: &mut Console) -> Result<(), Failed> {
        self.git_step(step, args, GitClass::Short, console)
    }

    /// Both of git's streams discarded, so nothing it says lands outside the box's output lock.
    fn run_code(&self, step: &str, args: &[&str], console: &mut Console) -> Result<i32, GitFailure> {
        self.quiet_code(step, &self.args(args), console)
    }
}

/// git as the box runs it in the work folder: none of the variables that would point it elsewhere, no standard input,
/// its hooks read from a folder that cannot exist, no file-system monitor, and its output forwarded under the box's
/// output lock.
pub(in crate::boxside) struct WorkGit {
    pub(in crate::boxside) git: Git,
    /// `core.hooksPath=<lock>\hooks`: a folder inside the lock file, which cannot exist while the run holds the lock
    /// open sharing nothing, since a file has no children and cannot be deleted, renamed or replaced meanwhile.
    hooks: String,
    /// The box's output lock, which every line git writes is forwarded under.
    output: OutputLock,
    /// The run's client-gone flag, which a failed forward of git's output or a probe of stderr sets and every git wait
    /// reads.
    gone: ClientGone,
    /// The run's stop signal, its job's name and whether the signal's unreadable line was said in the run
    /// ([`StopSignal::sharing`]), which every git step a stop ends looks at; `None` for the inputs and LFS verbs, which
    /// no stop reaches.
    stop: Option<WorkStop>,
}

/// The run's stop signal as its git steps share it: the event, its job's name, and whether the signal's unreadable
/// line was said in the run ([`StopSignal::sharing`]).
pub(super) struct WorkStop {
    pub(super) event: Rc<NamedEvent>,
    pub(super) job: String,
    pub(super) unread_said: Rc<Cell<bool>>,
}

impl WorkGit {
    /// Finds git, its output to be forwarded under `output`, a failed forward setting `gone`, its steps ended by the
    /// run's stop signal `stop`, when given; called only once the caller holds the work folder's lock file `lock`.
    pub(super) fn ready(lock: &str, output: &OutputLock, gone: &ClientGone, stop: Option<WorkStop>) -> WorkGit {
        WorkGit {
            git: Git::find(),
            hooks: format!(r"core.hooksPath={lock}\hooks"),
            output: Arc::clone(output),
            gone: Arc::clone(gone),
            stop,
        }
    }

    /// The box's output lock, the run's client-gone flag and its stop signal, which each of its git steps shares.
    fn shared(&self) -> Shared<'_> {
        Shared {
            lock: &self.output,
            gone: &self.gone,
            stop: self.stop.as_ref().map(|stop| GitStop {
                event: &stop.event,
                job: &stop.job,
                unread_said: &stop.unread_said,
            }),
        }
    }

    /// Runs git with the safety options and `args` as `step` of `class`, both of its streams forwarded; a non-zero
    /// status, or a git that cannot be started or did not run to its end, fails `step`, said as [`Git::step`] says it,
    /// and a client gone ends the run ([`client_gone`]).
    fn git_step(&self, step: &str, args: &[&str], class: GitClass, console: &mut Console) -> Result<(), Failed> {
        match self.git_code(step, args, class, console)? {
            0 => Ok(()),
            code => Err(git_failed(step, code)),
        }
    }

    /// git's exit code for the safety options and `args` as `step` of `class`, both of its streams forwarded
    /// ([`Git::run`]); a git that cannot be started or did not run to its end fails `step`, said as [`Git::step`] says
    /// it, and a client gone ends the run ([`client_gone`]).
    fn git_code(&self, step: &str, args: &[&str], class: GitClass, console: &mut Console) -> Result<i32, Failed> {
        self.git
            .run(
                &self.args(args),
                GitStep { name: step, class },
                &Streams::FORWARDED,
                self.shared(),
                console,
            )
            .map(|ran| ran.code)
            .map_err(|failure| failure.of_step(step))
    }

    /// The safety options — no submodule recursed into, so a submodule's folder in the tree is only ever the client's
    /// inputs — and no `core.attributesFile` among them ([`crate::remote::lfs::NO_ATTRIBUTES_FILE`]), so the tree's
    /// attributes are read from its own `.gitattributes` files and from `<Work>\.git\info\attributes`, then `args`.
    pub(in crate::boxside) fn args<'a>(&'a self, args: &[&'a str]) -> Vec<&'a str> {
        let mut all = vec!["-c", self.hooks.as_str(), "-c", "core.fsmonitor=false", "-c", "submodule.recurse=false"];
        all.extend(crate::remote::lfs::NO_ATTRIBUTES_FILE);
        all.extend_from_slice(args);
        all
    }

    /// Runs `step` as `class` in the tree of `repo` with `args`, its output forwarded, its line naming the repo on a
    /// pair run.
    fn step(&self, step: &str, class: GitClass, repo: &Repo<'_>, args: &[&str], console: &mut Console) -> Result<(), Failed> {
        let mut all = repo.at().to_vec();
        all.extend_from_slice(args);
        self.git_step(&repo.step(step), &all, class, console)
    }

    /// Lays out the work folder for the run, before any checkout: the folder made when missing, opened as itself and
    /// held ([`hold_folder`]); its children all removed when its layout record names another layout than the run's
    /// ([`layout_changed`]), the record saying [`LAYOUT_CHANGING`] first ([`clear_work`]); then each repo's tree
    /// readied ([`WorkGit::ready_trees`]) on a pair run, after a clear, or when the main tree's `.git`, `.git\objects`
    /// or `.git\objects\info` is missing or not a folder of its own, or its `.git\config` is there and not a file of
    /// its own, a link there leading git or the alternates file into another repository ([`preflight::git_is_plain`]),
    /// or when its tree is not settled ([`preflight::git_is_settled`]: no plain `HEAD`, another bare's `origin` or
    /// alternates, or other line-ending config);
    /// and the run's layout recorded after a clear. A clear removes the inputs record `{Work}.inputs` and the
    /// sent-build record `{Work}.sent-build` too, before the work folder's children, so no record outlives the files it
    /// lists, and the warm record `{Work}.warm` before it writes [`LAYOUT_CHANGING`], as it is removed too when the
    /// work folder is missing and made here, so no warm record outlives the folder state it describes; the ran record
    /// `{Work}.ran` ([`ran_record`]) goes with it in both cases, so the folder is new again until a command starts in
    /// it. A run of one repo in a work folder of that layout whose `.git` is plain and settled readies nothing here:
    /// an earlier run readied its tree. The interrupted-command record `{Work}.command` is removed with a missing
    /// work folder and after a clear, each once the job it names is ended ([`WorkGit::job_emptied`]) before anything
    /// is removed; a work folder of the run's layout that holds one has what the interrupted command left cleared
    /// before any tree is readied ([`WorkGit::cleared_interrupted`]). The held folder, which the caller keeps through
    /// the checkouts.
    pub(super) fn lay_out(&self, laid: &Laid<'_>, console: &mut Console) -> Result<File, NotLaidOut> {
        let work = Path::new(laid.work);
        let warm = warm_record(laid.work);
        let ran = ran_record(laid.work);
        let command = command_record(laid.work);
        if fs::symlink_metadata(work).is_err() {
            removed(Path::new(&warm))?;
            removed(Path::new(&ran))?;
            // A command its record names may still run, though its folder is gone: it is ended before the record goes.
            self.recorded_command_ended(laid, console)?;
            removed(Path::new(&command))?;
        }
        fs::create_dir_all(work).map_err(|error| NotLaidOut::Refused(format!("cannot create {}: {error}", laid.work)))?;
        let held = hold_folder(laid.work).map_err(NotLaidOut::Refused)?;
        let record = format!("{}.layout", laid.work);
        let layout = laid.layout();
        let changed = layout_changed(&record, &layout);
        if changed {
            // Ended before anything is cleared, so no command its record names writes into the folder after the clear.
            self.recorded_command_ended(laid, console)?;
            removed(Path::new(&warm))?;
            removed(Path::new(&ran))?;
            write_layout(&record, LAYOUT_CHANGING)?;
            removed(Path::new(&inputs::record_path(laid.work)))?;
            removed(Path::new(&inputs::sent_record_path(laid.work)))?;
            clear_work(work)?;
            // Last, so a clear cut short still finds the record and clears again.
            removed(Path::new(&command))?;
        } else {
            self.cleared_interrupted(laid, &held, console)?;
        }
        // A tree readied here removes the warm record itself when its `.git` is made or repaired ([`WorkGit::ready_trees`]).
        if changed
            || !laid.siblings.is_empty()
            || !preflight::git_is_plain(Path::new(&laid.main.tree))
            || !preflight::git_is_settled(Path::new(&laid.main.tree), &laid.main.bare)
        {
            self.ready_trees(laid, console)?;
        }
        if changed {
            write_layout(&record, &layout)?;
        }
        Ok(held)
    }

    /// Clears what an interrupted command left in the work folder `work`, held as `held`, when its interrupted-command
    /// record ([`command_record`]) is there: the warm, packages and tools records removed first, so none of their
    /// skip rules trusts the folder; the recorded job ended until it holds no process, a job no longer there being
    /// fine; then every file below the work folder written since the recorded start ([`Interrupted::read`]) removed
    /// by handle ([`gate_win32::delete_fresh_beneath`]), never inside a `.git` or behind a junction, nor below a folder
    /// the run's spare list names ([`spared_below`]), whose files are left uncounted; the record removed last, so a
    /// clear cut short runs again. Its two lines are said under the box's output lock. A file that will not go, or a
    /// job that will not empty, refuses the run `layout` with the record kept ([`WorkGit::not_cleared`]).
    fn cleared_interrupted(&self, laid: &Laid<'_>, held: &File, console: &mut Console) -> Result<(), NotLaidOut> {
        let (work, key) = (laid.work, laid.key);
        let Some(interrupted) = interrupted(work, key)? else {
            return Ok(());
        };
        let record = command_record(work);
        for suffix in [WARM_SUFFIX, packages::PACKAGES_SUFFIX, tools::TOOLS_SUFFIX] {
            let other = format!("{work}{suffix}");
            removed(Path::new(&other))?;
        }
        self.say(console, "gate: remote clearing what an interrupted command left in the work folder");
        self.recorded_job_ended(&interrupted, console)?;
        let fresh = gate_win32::Fresh {
            since: interrupted.since,
            tries: CLEAR_TRIES,
            wait: CLEAR_WAIT,
        };
        let spared = gate_router::spare::Spared::new(laid.spare);
        // The main repo's tree is the work folder itself for one repo, `{work}\{leaf}` on a pair run ([`trees`]).
        let base = laid.main.name.as_slice();
        let spares = |path: &Path| spared_below(&spared, base, path);
        let count = gate_win32::delete_fresh_beneath(held, fresh, &spares)
            .map_err(|not| self.not_cleared(&Path::new(work).join(&not.path).display().to_string(), &not.error, console))?;
        self.say(
            console,
            &format!("gate: remote cleared {count} file(s) an interrupted command left in the work folder"),
        );
        removed(Path::new(&record))
    }

    /// Ends the job the interrupted-command record of the work folder `laid` lays out names, when there is a record
    /// ([`interrupted`]) and it names one ([`WorkGit::recorded_job_ended`]).
    fn recorded_command_ended(&self, laid: &Laid<'_>, console: &mut Console) -> Result<(), NotLaidOut> {
        match interrupted(laid.work, laid.key)? {
            Some(interrupted) => self.recorded_job_ended(&interrupted, console),
            None => Ok(()),
        }
    }

    /// Ends the job the interrupted-command record `interrupted` names, when it names one ([`WorkGit::job_emptied`]).
    fn recorded_job_ended(&self, interrupted: &Interrupted, console: &mut Console) -> Result<(), NotLaidOut> {
        match &interrupted.job {
            Some(job) => self.job_emptied(job, console),
            None => Ok(()),
        }
    }

    /// Ends every process of the job `job` an interrupted command ran in and waits until it holds none
    /// ([`terminate_and_wait`]); a job no longer there is fine, and so is a name an object that is no job holds, as it
    /// holds no process ([`OpenedJob::open_or_not_a_job`]). One that exists but may not be ended (access denied) is
    /// judged as [`WorkGit::unended_job`] says. A job that cannot be opened otherwise or ended, or still holds a
    /// process, refuses the run ([`WorkGit::not_cleared`]).
    fn job_emptied(&self, job: &str, console: &mut Console) -> Result<(), NotLaidOut> {
        let ended = match gate_win32::OpenedJob::open_or_not_a_job(job) {
            Ok(gate_win32::JobOpened::Absent | gate_win32::JobOpened::NotAJob) => return Ok(()),
            Ok(gate_win32::JobOpened::Job(opened)) => terminate_and_wait(&opened).and_then(|ending| match ending.left {
                0 => Ok(()),
                left => Err(io::Error::other(format!("it still has {left} process(es)"))),
            }),
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => return self.unended_job(job, console),
            Err(error) => Err(error),
        };
        ended.map_err(|error| self.not_cleared(job, &error, console))
    }

    /// Judges the job `job`, which exists but may not be ended, as a process whose wait is refused is judged by what
    /// query access alone shows: opened to be listed, one that holds a process may be the run's own command still
    /// running and refuses the run ([`WorkGit::not_cleared`]), and one that holds none is left as it is, said under the
    /// box's output lock ([`unopened_job_line`]), and the clear goes on. One that may not be listed either is judged
    /// by its owner ([`WorkGit::unlisted_job`]).
    fn unended_job(&self, job: &str, console: &mut Console) -> Result<(), NotLaidOut> {
        let held = match gate_win32::OpenedJob::open_to_list(job) {
            Ok(None) => return Ok(()),
            Ok(Some(listed)) => listed.process_ids().map(|ids| ids.len()),
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => return self.unlisted_job(job, console),
            Err(error) => Err(error),
        };
        match held {
            Ok(0) => {
                self.say(console, &unopened_job_line(job));
                Ok(())
            }
            Ok(left) => {
                let still = io::Error::other(format!("it may not be ended and still has {left} process(es)"));
                Err(self.not_cleared(job, &still, console))
            }
            Err(error) => Err(self.not_cleared(job, &error, console)),
        }
    }

    /// Judges the job `job`, which exists but may be neither ended nor listed, by its owner, which the system lets read
    /// a job's security whatever its DACL says: one owned by the box's user or by Administrators, as the box's own jobs
    /// are, may be the run's own and refuses the run ([`WorkGit::not_cleared`]); one whose owner is another, or that
    /// does not let the box read its owner, is another principal's of the same name, left as it is, said under the
    /// box's output lock ([`unopened_job_line`]), and the clear goes on.
    fn unlisted_job(&self, job: &str, console: &mut Console) -> Result<(), NotLaidOut> {
        let owner = match gate_win32::OpenedJob::owner_of(job) {
            Ok(None) => return Ok(()),
            Ok(Some(owner)) => owner,
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                self.say(console, &unopened_job_line(job));
                return Ok(());
            }
            Err(error) => return Err(self.not_cleared(job, &error, console)),
        };
        match gate_win32::current_user_sid() {
            Ok(user) if owner == user || owner == ADMINISTRATORS_SID => {
                let own = io::Error::other(format!(
                    "it may be neither ended nor listed, and its owner {owner} owns the box's own jobs"
                ));
                Err(self.not_cleared(job, &own, console))
            }
            Ok(_) => {
                self.say(console, &unopened_job_line(job));
                Ok(())
            }
            Err(error) => Err(self.not_cleared(job, &error, console)),
        }
    }

    /// The refusal of a clear that could not remove `what`, a file's path or a job's name, for `error`: its line said
    /// under the box's output lock, `what` and `error` escaped, and the run refused `layout` ([`NotLaidOut::Uncleared`]),
    /// its layout line not saying the reason again.
    fn not_cleared(&self, what: &str, error: &io::Error, console: &mut Console) -> NotLaidOut {
        self.say(
            console,
            &format!(
                "gate: remote could not clear what an interrupted command left in the work folder: {}: {}",
                escaped(what),
                escaped(&error.to_string())
            ),
        );
        NotLaidOut::Uncleared
    }

    /// Says `line` on stderr holding the box's output lock.
    fn say(&self, console: &mut Console, line: &str) {
        let _held = self.output.lock().unwrap_or_else(PoisonError::into_inner);
        stamping::err(console, line);
    }

    /// Each repo's tree and its `.git` made folders of their own ([`plain_tree`]) and its repository readied
    /// ([`preflight::ready_tree`]), under the lock, so a link at `.git\objects` or `.git\objects\info` is replaced by
    /// a folder too.
    fn ready_trees(&self, laid: &Laid<'_>, console: &mut Console) -> Result<(), NotLaidOut> {
        let (warm, ran) = (warm_record(laid.work), ran_record(laid.work));
        // A tree whose `.git` is made or repaired here is no longer the one the warm and ran records were written for.
        if laid.repos().any(|repo| !preflight::git_is_plain(Path::new(&repo.tree))) {
            removed(Path::new(&warm))?;
            removed(Path::new(&ran))?;
        }
        for repo in laid.repos() {
            plain_tree(&repo.tree)?;
            let at = preflight::TreeAt {
                tree: &repo.tree,
                bare: &repo.bare,
                warm: &warm,
                ran: &ran,
            };
            preflight::ready_tree(self, &at, repo.name.as_deref(), console).map_err(NotLaidOut::from)?;
        }
        Ok(())
    }

    /// Each repo's snapshot, fetched from its bare repository at `refs/gate/<key>` ([`WorkGit::fetched`]) and checked
    /// out, one repo after another, the main one first ([`WorkGit::checked_out_repo`]); between each repo's fetch and
    /// its checkout, that repo's LFS content is covered into the run's LFS state ([`WorkGit::lfs_covered`]), so the
    /// stores' locks are taken in repo order, and the state is given back held, let go on a failure.
    pub(super) fn checkout(&self, request: &Request<'_>, console: &mut Console) -> Result<RunLfs, NotCheckedOut> {
        let mut lfs = RunLfs::without_content();
        let ended = request.repos().try_for_each(|repo| {
            self.fetched(request, repo, console)?;
            self.lfs_covered(request, repo, &mut lfs, console)?;
            self.lfs_scratch(request, repo, &mut lfs, console)?;
            self.checked_out_repo(request, repo, &lfs, console)
        });
        match ended {
            Ok(()) => Ok(lfs),
            Err(not) => {
                lfs.close(console);
                Err(not)
            }
        }
    }

    /// git's standard output for `args` as `class` in the tree of `repo`, fed `feed` on its standard input when given,
    /// at most `cap` bytes, its stderr forwarded; else the failure of `step`, said as [`WorkGit::git_step`] says it.
    pub(super) fn output(
        &self,
        (step, class): (&str, GitClass),
        repo: &Repo<'_>,
        args: &[&str],
        (feed, cap): (Option<&[u8]>, usize),
        console: &mut Console,
    ) -> Result<Vec<u8>, Failed> {
        let step = repo.step(step);
        let mut all = repo.at().to_vec();
        all.extend_from_slice(args);
        let streams = Streams {
            stdout: Pipe::Read,
            stderr: Pipe::Forward,
            feed,
        };
        let ran = self
            .git
            .run(&self.args(&all), GitStep { name: &step, class }, &streams, self.shared(), console)
            .map_err(|failure| failure.of_step(&step))?;
        if ran.code != 0 {
            return Err(git_failed(&step, ran.code));
        }
        if ran.stdout.len() > cap {
            return Err(Failed::without_status(format!(
                "gate: remote {step} failed: it printed more than {cap} bytes"
            )));
        }
        Ok(ran.stdout)
    }

    /// The LFS content of `repo`'s fetched snapshot added to the run's LFS state `lfs`, held from before the repo's
    /// checkout through the run's back commit, when the repo carries an LFS digest ([`Repo::lfs_digest`]): its pointers
    /// read from the snapshot itself as the PC reads them ([`pointers_of`]) and checked against the
    /// digest, its store's objects held ([`RunLfs::covered`]); then the run's scratch folder made
    /// ([`RunLfs::with_scratch`]). A repo with none lists nothing: its checkout makes the scratch folder when its
    /// snapshot names the LFS filter ([`WorkGit::lfs_scratch`]). Else the git step's failure, or why the run is refused
    /// `lfs`: the repo's content, the pair repo's name before it, or a scratch folder that cannot be made.
    fn lfs_covered(&self, request: &Request<'_>, repo: &Repo<'_>, lfs: &mut RunLfs, console: &mut Console) -> Result<(), NotCheckedOut> {
        let Some(digest) = repo.lfs_digest else {
            return Ok(());
        };
        let unreadable = |why: String| Failed::without_status(format!("gate: remote lfs listing failed: {why}"));
        let listed = pointers_of(
            repo.snapshot,
            &mut |args, feed, cap| self.output(("lfs listing", GitClass::Short), repo, args, (feed, cap), console),
            unreadable,
        )?;
        // Each repo of a pair has a tree of its own.
        let sibling = repo.tree != request.main.tree;
        lfs.covered((&repo.tree, &repo.bare), (digest, sibling), &listed).map_err(|why| {
            NotCheckedOut::Refused(match &repo.name {
                Some(name) => format!("{name}: {why}"),
                None => why,
            })
        })?;
        lfs.with_scratch(request.work, (request.key, request.nonce), console)
            .map_err(NotCheckedOut::NoScratch)
    }

    /// The run's scratch folder made before the checkout of `repo` ([`RunLfs::with_scratch`]) when the run has none yet
    /// and a `.gitattributes` file of `repo`'s snapshot, at any depth and whatever the case of its name, holds the text
    /// `filter=lfs` (`git grep`), so git-lfs reads and writes the run's own `lfs.storage` for every file the snapshot's
    /// attributes give the filter; a comment naming it makes a scratch folder too, which costs nothing. A scratch folder
    /// that cannot be made refuses the run `lfs`, as its command has not run; a `git grep` that fails is the step's
    /// failure, its line ending in the first line git said.
    fn lfs_scratch(&self, request: &Request<'_>, repo: &Repo<'_>, lfs: &mut RunLfs, console: &mut Console) -> Result<(), NotCheckedOut> {
        if lfs.has_scratch() {
            return Ok(());
        }
        let step = repo.step("lfs listing");
        let args = ["grep", "-q", "-F", "-e", "filter=lfs", repo.snapshot, "--", ATTRIBUTES_FILES];
        match self.quiet_saying(repo, &step, &args, console) {
            Ok((0, _)) => lfs
                .with_scratch(request.work, (request.key, request.nonce), console)
                .map_err(NotCheckedOut::NoScratch),
            Ok((1, _)) => Ok(()),
            Ok((code, said)) => {
                let mut failed = git_failed(&step, code);
                if !said.is_empty() {
                    failed.line = format!("{}: {}", failed.line, escaped(&said));
                }
                Err(failed.into())
            }
            Err(failure) => Err(failure.of_step(&step).into()),
        }
    }

    /// The checkout of `repo`'s snapshot over its tree, pinned by `lfs`'s pins ([`RunLfs::pins`]), its `lfs.storage`
    /// the run's scratch folder when it has one, else a folder below the run's lock that cannot be made, and then each
    /// LFS file checked ([`WorkGit::lfs_post_check`]). A repo with no covered pointers in a run with a scratch folder is
    /// checked out with git-lfs told to skip ([`RunLfs::skip_pins`]): a file committed as its own bytes under a
    /// `filter=lfs` rule checks out as those bytes, and a pointer, whose content the run did not send, as its text, which
    /// fails the run once the tree is cleaned ([`WorkGit::unsent_check`]). A run with no scratch folder has no `filter=lfs` in its
    /// snapshot's attributes: a file the filter still reaches, through attributes the snapshot does not hold, fails the
    /// checkout, which says so when the tree's attributes name the filter ([`WorkGit::checkout_failed`]).
    fn checked_out_tree(&self, request: &Request<'_>, repo: &Repo<'_>, lfs: &RunLfs, console: &mut Console) -> Result<(), NotCheckedOut> {
        let no_storage = no_storage(request.lock);
        let pins = lfs.pins(&no_storage);
        let mut args = repo.at().to_vec();
        args.extend_from_slice(&pins);
        args.extend_from_slice(lfs.skip_pins(&repo.tree));
        args.extend(["checkout", "-q", "--force", "--detach", repo.snapshot]);
        let step = repo.step("checkout");
        match self.git_code(&step, &args, GitClass::Long, console)? {
            0 => self.lfs_post_check(repo, lfs, &pins, console),
            code => Err(self.checkout_failed(repo, lfs, (&step, code), console).into()),
        }
    }

    /// The files of `repo`'s tree under the LFS filter checked once its checkout is done and its untracked files are
    /// cleaned, so an attributes file a command left gives no file the filter: they are listed in the tree itself
    /// ([`UNSENT_LISTING`]), and those still a pointer, the covered ones left out ([`unsent_pointers`]), are deleted, so no
    /// pointer text is left as content, and fail the checkout with their line ([`unsent_line`]) and git's status for a
    /// failed one. A covered repo is checked too: a skipped checkout that was cut off leaves pointer text no later
    /// checkout writes again. Else the listing's failure, or the checkout's when a pointer cannot be deleted.
    fn unsent_check(&self, repo: &Repo<'_>, lfs: &RunLfs, console: &mut Console) -> Result<(), Failed> {
        let (step, listing) = (repo.step("checkout"), "lfs pointer listing");
        // git reads the attributes files from the folder it runs in.
        let mut args = vec!["-C", repo.tree.as_str()];
        args.extend(UNSENT_LISTING);
        let listed = self.output((listing, GitClass::Short), repo, &args, (None, OUTPUT_CAP), console)?;
        let unsent = unsent_pointers(&listed, lfs.pointers_in(&repo.tree), |path| lfs::small_file(&repo.tree, path))
            .map_err(|why| Failed::without_status(format!("gate: remote {} failed: {why}", repo.step(listing))))?;
        let Some(line) = unsent_line(&step, &unsent) else {
            return Ok(());
        };
        let deleted = lfs::deleted_files(&repo.tree, &unsent.iter().collect::<Vec<_>>());
        Err(Failed {
            line: deleted.map_or_else(|why| format!("gate: remote {step} failed: {why}"), |()| line),
            status: u32::from(UNSENT_STATUS),
        })
    }

    /// The failure of `repo`'s checkout `step`, which exited with `code`: on a run with no scratch folder whose tree's
    /// attributes name the LFS filter ([`WorkGit::names_lfs_in_tree`]), the line saying a file under it was found that
    /// the snapshot does not declare ([`lfs::NO_STORAGE_CHECKOUT`]), with git's status, once the tree's untracked files
    /// are cleaned (`clean -fdq`), as a passing checkout's are, so an attributes file a command left there does not
    /// fail every later run; a clean that fails is said and leaves that line as it is, and a client gone during it is
    /// the failure the run ends on ([`client_gone`]). Else git's own ([`git_failed`]).
    fn checkout_failed(&self, repo: &Repo<'_>, lfs: &RunLfs, (step, code): (&str, i32), console: &mut Console) -> Failed {
        if lfs.has_scratch() {
            return git_failed(step, code);
        }
        match self.names_lfs_in_tree(repo, console) {
            Ok(true) => {}
            Ok(false) => return git_failed(step, code),
            Err(gone) => return gone,
        }
        if let Err(unclean) = self.step("clean", GitClass::Long, repo, &["clean", "-fdq"], console) {
            // A client gone during the clean ends the run as it does at every other step.
            // Told by its line, as a clean that exits 255 itself is no gone client.
            if unclean.line == client_gone(&repo.step("clean")).line {
                return unclean;
            }
            let _held = self.output.lock().unwrap_or_else(PoisonError::into_inner);
            stamping::err(console, &unclean.line);
        }
        Failed {
            line: format!("gate: remote {step} failed: {}", lfs::NO_STORAGE_CHECKOUT),
            status: code.cast_unsigned(),
        }
    }

    /// Whether a `.gitattributes` file of `repo`'s tree, at any depth and whatever the case of its name, tracked or
    /// untracked, holds the text `filter=lfs` (`git grep`), searched in the tree itself ([`WorkGit::quiet_in_tree`]); a
    /// file in an ignored folder is passed over, as `add -A` reads no attributes there and a package's own, in
    /// `node_modules` say, would name a filter the run never ran. A `git grep` that fails, cannot be started or that its
    /// bound ended says so on the run's stderr and answers no, so the caller keeps git's own failure; a client gone
    /// during it is `Err` with the failure the run ends on ([`client_gone`]).
    fn names_lfs_in_tree(&self, repo: &Repo<'_>, console: &mut Console) -> Result<bool, Failed> {
        let args = ["grep", "-q", "-F", "-e", "filter=lfs", "--untracked", "--", ATTRIBUTES_FILES];
        let step = repo.step("grep");
        match self.quiet_in_tree(repo, &step, &args, console) {
            Ok(code) => Ok(code == 0),
            Err(GitFailure::ClientGone) => Err(client_gone(&step)),
            Err(GitFailure::NotStarted(message) | GitFailure::Failed(message)) => {
                let _held = self.output.lock().unwrap_or_else(PoisonError::into_inner);
                stamping::err(console, &format!("gate: remote leftover-LFS check could not run: {message}"));
                Ok(false)
            }
        }
    }

    /// Every LFS pointer's path in `repo`'s tree checked to be a plain file of the pointer's size, as a checkout whose
    /// stat finds a file clean leaves a pointer an older run left: the files that are not deleted and checked out again
    /// once, with the same pins `pins`, and checked again. Else the git step's failure, or the refusal naming the first
    /// still wrong.
    fn lfs_post_check(&self, repo: &Repo<'_>, lfs: &RunLfs, pins: &[&str], console: &mut Console) -> Result<(), NotCheckedOut> {
        let pointers = lfs.pointers_in(&repo.tree);
        let wrong = lfs::wrong_files(&repo.tree, pointers);
        if wrong.is_empty() {
            return Ok(());
        }
        lfs::deleted_files(&repo.tree, &wrong).map_err(NotCheckedOut::Refused)?;
        let feed: Vec<u8> = wrong.iter().flat_map(|pointer| pointer.path.bytes().chain([0])).collect();
        let mut args = vec!["--literal-pathspecs"];
        args.extend_from_slice(pins);
        args.extend([
            "checkout",
            "-q",
            "--force",
            repo.snapshot,
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ]);
        self.output(("lfs checkout", GitClass::Long), repo, &args, (Some(&feed), RECHECKOUT_OUTPUT), console)?;
        let still = lfs::wrong_files(&repo.tree, pointers);
        match still.first() {
            None => Ok(()),
            Some(first) => Err(NotCheckedOut::Refused(format!(
                "{} LFS file(s) are not their content after the checkout, {} among them",
                still.len(),
                escaped(&first.path)
            ))),
        }
    }

    /// The fetched snapshot of `repo` checked out by its commit over whatever the last run left, pinned by the run's
    /// LFS state `lfs` ([`WorkGit::checked_out_tree`]), untracked files removed and ignored ones (build output) kept,
    /// no pointer whose content the run did not send left in the tree of a run with a scratch folder
    /// ([`WorkGit::unsent_check`]), and no back commit of an earlier run left behind. The commit, never the ref's tip, is what is checked out, so a
    /// later push of the key changes nothing this run runs.
    fn checked_out_repo(&self, request: &Request<'_>, repo: &Repo<'_>, lfs: &RunLfs, console: &mut Console) -> Result<(), NotCheckedOut> {
        self.checked_out_tree(request, repo, lfs, console)?;
        self.step("clean", GitClass::Long, repo, &["clean", "-fdq"], console)?;
        if lfs.has_scratch() {
            self.unsent_check(repo, lfs, console)?;
        }
        // A pair run cleared every repo's back ref as soon as it held the lock ([`WorkGit::clear_back_refs`]).
        if request.siblings.is_empty() {
            self.clear_back_ref(request, repo, console)?;
        }
        if let Some(head) = repo.head {
            self.at_pc_head(request, repo, head, console)?;
        }
        Ok(())
    }

    /// A commit stage's `repo` with its `HEAD` moved to the PC's commit `head`, which the fetch found
    /// ([`WorkGit::fetched`]), the index and the tree left as the snapshot's (`reset --soft`), so a command sees what
    /// the PC staged as staged on the PC's `HEAD`; then the fetched `refs/gate-head/<key>` deleted from the tree's
    /// repository, `HEAD` keeping the commit reachable, so no PC head of this run stays behind. Else a git step's failure.
    fn at_pc_head(&self, request: &Request<'_>, repo: &Repo<'_>, head: &str, console: &mut Console) -> Result<(), Failed> {
        self.step("reset", GitClass::Short, repo, &["reset", "-q", "--soft", head], console)?;
        let fetched = format!("refs/gate-head/{}", request.key);
        self.step("head ref delete", GitClass::Short, repo, &["update-ref", "-d", &fetched], console)
    }

    /// The snapshot of `repo` fetched from its bare repository at `refs/gate/<key>`, and its commit found; else the
    /// failure, the box's own line for a commit the repository lacks after the fetch. A repo with a default branch has
    /// `refs/gate-base/<key>` fetched in the same call as `refs/remotes/origin/<base>`, so the tree's `origin/<base>`
    /// names the PC's. A commit stage's repo has `refs/gate-head/<key>` fetched in it too, under the same name, and its
    /// `Head` commit found: one the repository lacks after the fetch refuses the run `layout` ([`no_head`]), whatever
    /// the ref names, as only the `Head` commit is ever read.
    fn fetched(&self, request: &Request<'_>, repo: &Repo<'_>, console: &mut Console) -> Result<(), NotCheckedOut> {
        let refname = format!("refs/gate/{}", request.key);
        let base = repo
            .base
            .map(|name| format!("+refs/gate-base/{}:refs/remotes/origin/{name}", request.key));
        let head = repo
            .head
            .map(|_| format!("+refs/gate-head/{key}:refs/gate-head/{key}", key = request.key));
        let mut args = vec!["fetch", "-q", "--no-recurse-submodules", &repo.bare, &refname];
        args.extend(base.as_deref());
        args.extend(head.as_deref());
        self.step("fetch", GitClass::Long, repo, &args, console)?;
        if !self.has_commit(repo, repo.snapshot, console)? {
            return Err(missing_snapshot(repo).into());
        }
        match repo.head {
            Some(head) if !self.has_commit(repo, head, console)? => Err(NotCheckedOut::NoHead(no_head(repo, head))),
            _ => Ok(()),
        }
    }

    /// Whether the repository of `repo` holds the commit `sha` (`cat-file -e`); else the step's failure.
    fn has_commit(&self, repo: &Repo<'_>, sha: &str, console: &mut Console) -> Result<bool, Failed> {
        let commit = format!("{sha}^{{commit}}");
        let step = repo.step("cat-file");
        match self.quiet(repo, &step, &["cat-file", "-e", &commit], console) {
            Ok(code) => Ok(code == 0),
            Err(failure) => Err(failure.of_step(&step)),
        }
    }

    /// On a pair run, every repo's back ref deleted ([`WorkGit::clear_back_ref`]), so no repo keeps an earlier run's
    /// back commit whatever step of this run fails. Nothing on a run of one repo, whose checkout deletes it.
    pub(super) fn clear_back_refs(&self, request: &Request<'_>, console: &mut Console) -> Result<(), Failed> {
        if request.siblings.is_empty() {
            return Ok(());
        }
        request.repos().try_for_each(|repo| self.clear_back_ref(request, repo, console))
    }

    /// git's exit code for `args` as the short step `step` in the tree of `repo`, both of its streams discarded, as the
    /// wrapper discards `cat-file`'s own; else why git did not run to its end.
    fn quiet(&self, repo: &Repo<'_>, step: &str, args: &[&str], console: &mut Console) -> Result<i32, GitFailure> {
        let mut all = repo.at().to_vec();
        all.extend_from_slice(args);
        self.quiet_code(step, &self.args(&all), console)
    }

    /// git's exit code for `args` as they are, which the caller made with [`WorkGit::args`], as the short step `step`
    /// with both of its streams discarded; else why git did not run to its end.
    pub(in crate::boxside) fn quiet_code(&self, step: &str, args: &[&str], console: &mut Console) -> Result<i32, GitFailure> {
        let step = GitStep {
            name: step,
            class: GitClass::Short,
        };
        self.git.run(args, step, &Streams::QUIET, self.shared(), console).map(|ran| ran.code)
    }

    /// As [`WorkGit::quiet`], run in the tree itself, the folder its `--work-tree` names: a `git grep --untracked` walks
    /// the folder it was started in, never that one, so from the box's own working directory, under sshd the ssh user's
    /// profile, it would answer about the profile instead of the tree. Only a step that walks the tree takes it, and a
    /// tree folder that is missing or unreachable fails the start instead of reading the wrong folder
    /// ([`WorkGit::names_lfs_in_tree`] says so).
    fn quiet_in_tree(&self, repo: &Repo<'_>, step: &str, args: &[&str], console: &mut Console) -> Result<i32, GitFailure> {
        let mut all = repo.at().to_vec();
        all.extend_from_slice(args);
        let mut command = self.git.command(&self.args(&all)).map_err(GitFailure::NotStarted)?;
        command.current_dir(&repo.tree);
        let step = GitStep {
            name: step,
            class: GitClass::Short,
        };
        preflight::run_git(&command, step, &Streams::QUIET, self.shared(), console).map(|ran| ran.code)
    }

    /// git's exit code for `args` as the short step `step` and the first line of its standard error, empty when it said
    /// none, its standard output discarded, so a failure can say git's reason; else why git did not run to its end.
    /// `args` name the commit they search, so no working directory is set.
    fn quiet_saying(&self, repo: &Repo<'_>, step: &str, args: &[&str], console: &mut Console) -> Result<(i32, String), GitFailure> {
        let mut all = repo.at().to_vec();
        all.extend_from_slice(args);
        let streams = Streams {
            stdout: Pipe::Discard,
            stderr: Pipe::Read,
            feed: None,
        };
        let step = GitStep {
            name: step,
            class: GitClass::Short,
        };
        let ran = self.git.run(&self.args(&all), step, &streams, self.shared(), console)?;
        let said = String::from_utf8_lossy(&ran.stderr).lines().next().unwrap_or_default().to_owned();
        Ok((ran.code, said))
    }

    /// Deletes `refs/gate-back/<key>` in the bare repository of `repo`, an earlier run's back commit, so the client
    /// finds none to fetch after a run that makes none. A write of the shared bare repository, which a gone client does
    /// not cut short ([`GitClass::ShortBare`]).
    pub(super) fn clear_back_ref(&self, request: &Request<'_>, repo: &Repo<'_>, console: &mut Console) -> Result<(), Failed> {
        let bare = format!("--git-dir={}", repo.bare);
        let back = format!("refs/gate-back/{}", request.key);
        self.git_step(
            &repo.step(BACK_REF_RESET),
            &[&bare, "update-ref", "-d", &back],
            GitClass::ShortBare,
            console,
        )
    }

    /// After a failed push, the back ref of each repo of `pushed` deleted ([`WorkGit::clear_back_ref`]), every one
    /// tried, a client already gone included, as a write of the shared bare repository still starts then
    /// ([`preflight::run_git`]): a failure is said under the output lock, and the first client gone during one is given back once every
    /// ref has been tried, so the run ends on it as on any client gone ([`client_gone`]).
    fn undo_pushes(&self, request: &Request<'_>, pushed: &[&Repo<'_>], console: &mut Console) -> Option<Failed> {
        let mut gone = None;
        for repo in pushed {
            let Err(undone) = self.clear_back_ref(request, repo, console) else {
                continue;
            };
            if undone.line == client_gone(&repo.step(BACK_REF_RESET)).line {
                gone.get_or_insert(undone);
            } else {
                let _held = self.output.lock().unwrap_or_else(PoisonError::into_inner);
                stamping::err(console, &undone.line);
            }
        }
        gone
    }

    /// The back commit of each repo, all or none: every repo's commit made first, the main one first
    /// ([`WorkGit::repo_back_commit`]), then each pushed ([`WorkGit::push_back`]), and a failed push deleting every
    /// back ref this run pushed and, on a pair run, the failing repo's own ([`WorkGit::undo_pushes`]), so the PC finds
    /// a back commit of every changed repo or of none. Once every commit is pushed, the repos' notes are said, and a
    /// pair run says each repo's commit, or none, on one line ([`WorkGit::say_back_commits`]). The main repo's
    /// commit, `None` when its tree is unchanged; else why one failed.
    /// A run of one repo says [`back_none_line`] once its command ended unchanged and `started`, as an unstamped
    /// protocol line; a command that never started changed nothing of its own, so it says nothing of a back commit it
    /// did not make.
    /// Each repo's `add -A` takes the run's pins ([`RunLfs::pins`]), so a clean writes nothing into the store
    /// or the work folder's `.git\lfs`.
    pub(super) fn back_commit(
        &self,
        request: &Request<'_>,
        lfs: &RunLfs,
        started: bool,
        console: &mut Console,
    ) -> Result<Option<String>, BackFailed> {
        let mut commits = Vec::with_capacity(1 + request.siblings.len());
        let mut notes = Vec::with_capacity(commits.capacity());
        for repo in request.repos() {
            let (commit, note) = self.repo_back_commit(request, repo, lfs, console)?.unzip();
            commits.push(commit);
            notes.push((repo.name.as_deref(), note.flatten()));
        }
        let mut pushed = Vec::with_capacity(commits.len());
        for (repo, commit) in request.repos().zip(&commits) {
            let Some(commit) = commit else { continue };
            if let Err(failed) = self.push_back(request, repo, commit, console) {
                // On a pair run, the failing repo's own ref too: a push that failed after its ref was updated leaves
                // it behind. A run of one repo takes no step it did not take before.
                if !request.siblings.is_empty() {
                    pushed.push(repo);
                }
                return Err(self.undo_pushes(request, &pushed, console).map_or(failed, BackFailed::ClientGone));
            }
            pushed.push(repo);
        }
        self.say_back_commits(request, (&commits, &notes), started, console);
        Ok(commits.into_iter().next().flatten())
    }

    /// Says, once every back commit of the run is pushed, the notes of its repos ([`back_note_lines`]), then a pair
    /// run's back commits line, or the line [`back_none_line`] names for a run of one repo whose command started and left
    /// the tree as the snapshot had it.
    fn say_back_commits(&self, request: &Request<'_>, (commits, notes): (&[Option<String>], &[NotedRepo<'_>]), started: bool, console: &mut Console) {
        let _held = self.output.lock().unwrap_or_else(PoisonError::into_inner);
        for line in back_note_lines(notes) {
            stamping::err(console, &line);
        }
        if !request.siblings.is_empty() {
            stamping::err(console, &back_commits_line(request, commits));
        } else if started && commits.first().is_none_or(Option::is_none) {
            // Nothing for the PC to bring back.
            stamping::protocol(console, &back_none_line(request.nonce));
        }
    }

    /// Pushes the back commit `commit` of `repo` to `refs/gate-back/<key>` in its bare repository; else why it failed.
    fn push_back(&self, request: &Request<'_>, repo: &Repo<'_>, commit: &str, console: &mut Console) -> Result<(), BackFailed> {
        let program = self
            .git
            .program
            .as_ref()
            .map_err(|message| BackFailed::Step(format!("git cannot be started: {message}")))?;
        let back = BackGit {
            program,
            real: self.git.real.as_deref(),
            request,
            repo,
            work: self,
        };
        let target = format!("{commit}:refs/gate-back/{}", request.key);
        back.status(
            ("push", GitClass::LongBare),
            &["push", "-q", "--no-recurse-submodules", &repo.bare, &target],
            false,
            console,
        )
    }

    /// The tree the command left in `repo`, committed on the parent [`BackGit::parent_of`] gives, if it gives one,
    /// unpushed; nothing when the tree is the snapshot's. It
    /// starts from a copy of the repo's index, which the checkout just refreshed, so `add -A` skips every unchanged
    /// file; a copy that cannot be removed afterwards is said and fails nothing. The run's one `Index` file is used by
    /// each repo in turn. The commit and its note, `None` when the tree is unchanged; else why it failed.
    fn repo_back_commit(
        &self,
        request: &Request<'_>,
        repo: &Repo<'_>,
        lfs: &RunLfs,
        console: &mut Console,
    ) -> Result<Option<(String, Option<BackNote>)>, BackFailed> {
        let program = self
            .git
            .program
            .as_ref()
            .map_err(|message| BackFailed::Step(format!("git cannot be started: {message}")))?;
        let back = BackGit {
            program,
            real: self.git.real.as_deref(),
            request,
            repo,
            work: self,
        };
        let index = Path::new(&repo.tree).join(".git").join("index");
        fs::copy(&index, request.index)
            .map_err(|error| BackFailed::Step(format!("cannot copy {} to {}: {error}", index.display(), request.index)))?;
        let no_storage = no_storage(request.lock);
        let mut add = lfs.pins(&no_storage);
        add.extend(["add", "-A"]);
        let added = match back.status(("add", GitClass::Long), &add, true, console) {
            // With no scratch folder, git-lfs's clean has no storage it can make: the cause when the tree's attributes
            // name the filter, and git's own line otherwise.
            Err(BackFailed::Step(why)) if !lfs.has_scratch() => Err(match self.names_lfs_in_tree(repo, console) {
                Ok(true) => BackFailed::Step(lfs::NO_STORAGE_ADD.to_owned()),
                Ok(false) => BackFailed::Step(why),
                Err(gone) => BackFailed::ClientGone(gone),
            }),
            other => other,
        };
        let tree = added.and_then(|()| back.line(("write-tree", GitClass::Short), &["write-tree"], true, console));
        match fs::remove_file(request.index) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                stamping::err(console, &format!("gate: remote could not remove {}: {error}", request.index));
            }
            _ => {}
        }
        let tree = tree?;
        let Some((parent, note)) = back.parent_of(&tree, console)? else {
            return Ok(None);
        };
        let mut args = vec!["commit-tree", &tree, "-m", "gate-remote back"];
        if let Some(parent) = &parent {
            args.extend(["-p", parent]);
        }
        let commit = back.line(("commit-tree", GitClass::Short), &args, false, console)?;
        Ok(Some((commit, note)))
    }

    /// The paths of the run's trees that differ from their snapshots, each repo in turn, since a back commit commits
    /// every one: tracked files compared with the snapshot itself, as a commit stage's `HEAD` is the PC's and its index
    /// the snapshot's, then untracked files; ignored files do not count. A sibling's paths read `../<sibling>/<path>`.
    /// Each git call carries the run's LFS pins ([`RunLfs::pins`]). `Err` with the status of a git step that failed, its
    /// line said.
    pub(in crate::boxside) fn tree_changes(&self, request: &Request<'_>, lfs: &RunLfs, console: &mut Console) -> Result<Vec<String>, u32> {
        let no_storage = no_storage(request.lock);
        let pins = lfs.pins(&no_storage);
        let mut paths = Vec::new();
        for (index, repo) in request.repos().enumerate() {
            let prefix = repo
                .name
                .as_deref()
                .filter(|_| index > 0)
                .map_or_else(String::new, |name| format!("../{name}/"));
            let tracked = ["diff", "--name-only", "-z", repo.snapshot];
            let untracked = ["ls-files", "--others", "--exclude-standard", "-z"];
            for (step, listing) in [("tree diff", &tracked[..]), ("tree listing", &untracked[..])] {
                let args = [&pins[..], listing].concat();
                let listed = self
                    .output((step, GitClass::Long), repo, &args, (None, TREE_LISTING), console)
                    .map_err(|failed| said(console, &failed))?;
                let text = String::from_utf8_lossy(&listed);
                paths.extend(text.split('\0').filter(|path| !path.is_empty()).map(|path| format!("{prefix}{path}")));
            }
        }
        Ok(paths)
    }

    /// The `/`-separated paths the main repo's back commit `commit` changes against its snapshot; else why they could not be read.
    pub(super) fn back_paths(&self, request: &Request<'_>, commit: &str, console: &mut Console) -> Result<Vec<String>, BackFailed> {
        let program = self
            .git
            .program
            .as_ref()
            .map_err(|message| BackFailed::Step(format!("git cannot be started: {message}")))?;
        BackGit {
            program,
            real: self.git.real.as_deref(),
            request,
            repo: &request.main,
            work: self,
        }
        .changed(commit, console)
    }
}

/// git as the back commit runs it: in the tree of `repo` as [`WorkGit`] runs it, with the payload's identity, its
/// steps named with the repo's name on a pair run.
pub(super) struct BackGit<'a> {
    pub(super) program: &'a Path,
    /// The git started in place of `program` ([`git_direct::real_git`]).
    pub(super) real: Option<&'a Path>,
    pub(super) request: &'a Request<'a>,
    pub(super) repo: &'a Repo<'a>,
    pub(super) work: &'a WorkGit,
}

impl BackGit<'_> {
    /// git with `args`, using the copied index when `copied_index` is set.
    pub(super) fn command(&self, args: &[&str], copied_index: bool) -> Command {
        let mut command = git_direct::command(self.program, self.real);
        command.envs(self.request.identity.iter().map(|(name, value)| (name, value)));
        // After the identity, so no identity name can point git elsewhere even if the payload check missed one.
        for name in GIT_REDIRECTS {
            command.env_remove(name);
        }
        command.env(crate::remote::lfs::NO_SYSTEM_ATTRIBUTES, "1");
        if copied_index {
            command.env("GIT_INDEX_FILE", self.request.index);
        }
        let mut all = self.repo.at().to_vec();
        all.extend_from_slice(args);
        command.args(self.work.args(&all)).stdin(Stdio::null());
        command
    }

    /// Runs `step` as `class` to its end, its stderr, and its stdout unless `read_stdout`, forwarded
    /// ([`preflight::run_git`]); its output, else why it could not run, that its bound or a stop ended it, or that the
    /// client is gone.
    fn run(
        &self,
        (step, class): (&str, GitClass),
        args: &[&str],
        copied_index: bool,
        read_stdout: bool,
        console: &mut Console,
    ) -> Result<GitOutput, BackFailed> {
        let step = self.repo.step(step);
        let streams = Streams {
            stdout: if read_stdout { Pipe::Read } else { Pipe::Forward },
            ..Streams::FORWARDED
        };
        let named = GitStep { name: &step, class };
        preflight::run_git(&self.command(args, copied_index), named, &streams, self.work.shared(), console).map_err(|failure| match failure {
            GitFailure::NotStarted(error) | GitFailure::Failed(error) => BackFailed::Step(format!("{step} failed: {error}")),
            GitFailure::ClientGone => BackFailed::ClientGone(client_gone(&step)),
        })
    }

    /// Runs `step` as `class`, its output forwarded; else why it failed.
    fn status(&self, (step, class): (&str, GitClass), args: &[&str], copied_index: bool, console: &mut Console) -> Result<(), BackFailed> {
        let ran = self.run((step, class), args, copied_index, false, console)?;
        match ran.code {
            0 => Ok(()),
            code => Err(BackFailed::Step(format!("{} failed (status {code})", self.repo.step(step)))),
        }
    }

    /// Runs `step` as `class` and returns its stdout, its stderr forwarded; else why it failed.
    fn stdout(&self, (step, class): (&str, GitClass), args: &[&str], copied_index: bool, console: &mut Console) -> Result<Vec<u8>, BackFailed> {
        let ran = self.run((step, class), args, copied_index, true, console)?;
        match ran.code {
            0 => Ok(ran.stdout),
            code => Err(BackFailed::Step(format!("{} failed (status {code})", self.repo.step(step)))),
        }
    }

    /// Runs `step` as `class` and returns the first line of its stdout, its stderr forwarded; else why it failed.
    fn line(&self, (step, class): (&str, GitClass), args: &[&str], copied_index: bool, console: &mut Console) -> Result<String, BackFailed> {
        let stdout = self.stdout((step, class), args, copied_index, console)?;
        String::from_utf8_lossy(&stdout)
            .lines()
            .next()
            .map(str::to_owned)
            .ok_or_else(|| BackFailed::Step(format!("{} printed nothing", self.repo.step(step))))
    }

    /// The parent of the back commit of `tree`, `None` for a commit with none, and the note to say of `HEAD`; `None`
    /// when the tree is the snapshot's, which makes no back commit. The parent is the snapshot when `HEAD` is it or a
    /// commit made on top of it, the latter noted ([`BackNote::Uncommitted`]). Any other `HEAD` is the parent, and one
    /// naming no commit leaves none, so the PC ignores the back commit, both noted ([`BackNote::Left`]). A commit
    /// stage's repo, whose `HEAD` is the PC's, always stands on the snapshot.
    fn parent_of(&self, tree: &str, console: &mut Console) -> Result<Option<BackParent>, BackFailed> {
        let snapshot = self.repo.snapshot;
        let snapshot_tree = format!("{snapshot}^{{tree}}");
        if self.repo.head.is_some() {
            let was = self.line(("rev-parse", GitClass::Short), &["rev-parse", &snapshot_tree], false, console)?;
            return Ok((tree != was).then(|| (Some(snapshot.to_owned()), None)));
        }
        let (was, head) = self.tree_and_head(&snapshot_tree, console)?;
        if tree == was {
            return Ok(None);
        }
        let Some(head) = head else {
            return Ok(Some((None, Some(BackNote::Left))));
        };
        if head == snapshot {
            return Ok(Some((Some(head), None)));
        }
        if self.made_on_snapshot(&head, console)? {
            return Ok(Some((Some(snapshot.to_owned()), Some(BackNote::Uncommitted))));
        }
        Ok(Some((Some(head), Some(BackNote::Left))))
    }

    /// The object `snapshot_tree` names and `HEAD`'s commit, `None` for a `HEAD` that names none, told from a failed
    /// git by `HEAD` asked for alone.
    fn tree_and_head(&self, snapshot_tree: &str, console: &mut Console) -> Result<(String, Option<String>), BackFailed> {
        let step = ("rev-parse", GitClass::Short);
        let ran = self.run(step, &["rev-parse", snapshot_tree, "HEAD", "--"], false, true, console)?;
        let said = String::from_utf8_lossy(&ran.stdout);
        let mut lines = said.lines().map(str::to_owned);
        let (was, head) = (lines.next(), lines.next());
        if ran.code == 0 {
            return was
                .zip(head)
                .map(|(was, head)| (was, Some(head)))
                .ok_or_else(|| BackFailed::Step(format!("{} printed nothing", self.repo.step(step.0))));
        }
        let alone = self.run(step, &["rev-parse", "--verify", "-q", "HEAD"], false, true, console)?;
        match was {
            Some(was) if alone.code == 1 => Ok((was, None)),
            _ => Err(BackFailed::Step(format!("{} failed (status {})", self.repo.step(step.0), ran.code))),
        }
    }

    /// Whether the commit `head` descends from the snapshot.
    fn made_on_snapshot(&self, head: &str, console: &mut Console) -> Result<bool, BackFailed> {
        let args = ["merge-base", "--is-ancestor", self.repo.snapshot, head];
        let ran = self.run(("merge-base", GitClass::Short), &args, false, false, console)?;
        match ran.code {
            0 => Ok(true),
            1 => Ok(false),
            code => Err(BackFailed::Step(format!("{} failed (status {code})", self.repo.step("merge-base")))),
        }
    }

    /// The `/`-separated paths `commit` changes against the repo's snapshot; else why they could not be read.
    fn changed(&self, commit: &str, console: &mut Console) -> Result<Vec<String>, BackFailed> {
        let stdout = self.stdout(
            ("diff-tree", GitClass::Short),
            &["diff-tree", "--name-only", "-r", "-z", self.repo.snapshot, commit],
            false,
            console,
        )?;
        stdout
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
            .map(|path| String::from_utf8(path.to_vec()).map_err(|_| BackFailed::Step("diff-tree printed a path that is not UTF-8".to_owned())))
            .collect()
    }
}
