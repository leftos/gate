//! The request read from the payload: its repositories, its run lock and what this builder does not build.

use std::path::Path;

use gate_wire::{CrossBuild, EngineKind, Pair, PairSibling, PathForm, Payload, Refusal, escaped, layout_line, trees};

use crate::files;
use crate::git::Tree;
use crate::lines::{USAGE_STATUS, work_layout};
use crate::outputs::Asked;
use crate::preflight::checked_root;
use crate::stop::{records_folder, unusable_refusal};

use super::readying::Laying;
use super::repo_name;

/// The status of a run refused: another run holds the work folder, it could not be laid out, or it asks for what this
/// builder does not build. Said with a refusal tag and before any start marker, so the PC runs the command itself.
pub const REFUSED_STATUS: u8 = 75;

/// What a run asks for that this builder does not build, refused with the tag of its refusal.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Unbuilt {
    pub(crate) refusal: Refusal,
    /// What asks for it: the payload key.
    pub(crate) key: &'static str,
}

impl Unbuilt {
    /// The line said after the refusal's tag: the layout line naming the repo of the bare repository `bare` for a
    /// `layout` refusal ([`layout_line`]), else `gate: remote <key> is not built on this builder`.
    pub(crate) fn line(self, bare: &str) -> String {
        let why = format!("{} is not built on this builder", self.key);
        match self.refusal {
            Refusal::Layout => layout_line(repo_name(bare), &escaped(&why)),
            _ => format!("gate: remote {why}"),
        }
    }
}

/// One repo of a run, made once as the payload is read: its name on a pair run, its tree, the bare repository its
/// snapshot is fetched from and its back ref lives in, and the commit checked out.
pub struct Repo<'p> {
    /// The repo's name on a pair run, the leaf's or a sibling's; `None` on a run of one repo.
    pub name: Option<String>,
    /// The repo's tree: the work folder itself on a run of one repo, `<work>/<name>` on a pair run.
    pub tree: String,
    /// The repo's bare repository, `<root>/<name>.git`.
    pub bare: String,
    /// The commit checked out, 40 lower-case hex digits.
    pub snapshot: &'p str,
    /// The PC's default branch, whose `refs/gate-base/<key>` the fetch names `refs/remotes/origin/<base>` in the tree;
    /// `None` for a repo the PC sent none of.
    pub base: Option<&'p str>,
    /// The digest of the LFS manifest the PC sent for this repo, `LfsDigest` for the main repo and its
    /// `SiblingLfsDigests` entry for a sibling; `None` for a repo with no LFS content.
    pub lfs_digest: Option<&'p str>,
}

impl Repo<'_> {
    /// The words naming this repo's tree to git ([`Tree`]), its name carried into its layout steps' names.
    pub(crate) fn git_tree(&self) -> Tree {
        Tree::named(&self.tree, self.name.as_deref())
    }

    /// The checkout step `step` as its lines name it: followed by the repo's name on a pair run, as the Windows box's
    /// `named_step` says it; `step` itself on a run of one repo.
    pub(crate) fn step(&self, step: &str) -> String {
        match &self.name {
            Some(name) => format!("{step} {name}"),
            None => step.to_owned(),
        }
    }
}

/// The main repo and the siblings of a run in the work folder `work`, as the Windows box reads them: with no `Pair`, the
/// one repo of `bare` checked out at `snapshot` in `work` itself; with one, the main repo in `<work>/<leaf>` and each
/// sibling in `<work>/<name>` with its own bare repository and its commit from `SiblingSnapshots` ([`gate_wire::trees`]).
/// Each repo's default branch is the main repo's `Base` or the sibling's from `SiblingBases`, and its LFS digest the
/// main repo's `lfs_digest` or the sibling's `SiblingLfsDigests` entry. Else the usage line.
fn repos<'p>(
    payload: &'p Payload,
    work: &str,
    bare: &str,
    (snapshot, lfs_digest): (&'p str, Option<&'p str>),
) -> Result<(Repo<'p>, Vec<Repo<'p>>), String> {
    let base = payload.base()?;
    let pair = payload.pair()?;
    let checkouts = match &pair {
        Some(pair) => {
            let commits = payload.sibling_snapshots(pair)?;
            let bases = payload.sibling_bases(pair)?;
            commits.into_iter().zip(bases).collect()
        }
        None => Vec::new(),
    };
    let sibling_digests = payload.sibling_lfs_digests(pair.as_ref())?;
    let (mut main, mut siblings) = layout_repos(work, bare, pair.as_ref(), (snapshot, base), checkouts);
    main.lfs_digest = lfs_digest;
    for (sibling, digest) in siblings.iter_mut().zip(sibling_digests) {
        sibling.lfs_digest = digest;
    }
    Ok((main, siblings))
}

/// The repos of the work folder `work` laid out as a run lays it out, the one place a run ([`repos`]) and the inputs
/// verb build them, so the verb lays out exactly the run's layout: with no `pair`, the one repo of `bare` in `work`
/// itself; with one, the main repo in `<work>/<leaf>` and each sibling in `<work>/<name>` with its own bare repository
/// ([`gate_wire::trees`]). The main repo checks out `main`'s commit with its default branch, and each sibling, in the
/// pair's order, the commit and default branch `siblings` gives it.
pub(crate) fn layout_repos<'p>(
    work: &str,
    bare: &str,
    pair: Option<&Pair>,
    main: (&'p str, Option<&'p str>),
    siblings: impl IntoIterator<Item = (&'p str, Option<&'p str>)>,
) -> (Repo<'p>, Vec<Repo<'p>>) {
    let (snapshot, base) = main;
    let Some(pair) = pair else {
        let (tree, _) = trees(work, None, PathForm::Unix);
        let main = Repo {
            name: None,
            tree,
            bare: bare.to_owned(),
            snapshot,
            base,
            lfs_digest: None,
        };
        return (main, Vec::new());
    };
    let names: Vec<&str> = pair.siblings().iter().map(PairSibling::name).collect();
    let (main_tree, sibling_trees) = trees(work, Some((pair.leaf(), &names)), PathForm::Unix);
    let main = Repo {
        name: Some(pair.leaf().to_owned()),
        tree: main_tree,
        bare: bare.to_owned(),
        snapshot,
        base,
        lfs_digest: None,
    };
    let siblings = pair
        .siblings()
        .iter()
        .zip(siblings)
        .zip(sibling_trees)
        .map(|((sibling, (commit, base)), tree)| Repo {
            name: Some(sibling.name().to_owned()),
            tree,
            bare: sibling.bare().to_owned(),
            snapshot: commit,
            base,
            lfs_digest: None,
        })
        .collect();
    (main, siblings)
}

/// The builder-wide lock a run asks for, `RunLock`, and what its holder record names.
#[derive(Clone, Copy, Debug)]
pub struct RunLockAsked<'p> {
    /// The lock's name.
    pub name: &'p str,
    /// How long the run may wait for it, in whole seconds, `RunLockWait`.
    pub wait: u64,
    /// The run's repo, `Repo`, empty when the payload gives none.
    pub repo: &'p str,
    /// The run's PC, `Pc`, empty when the payload gives none.
    pub pc: &'p str,
}

/// The lock `payload` asks for ([`Payload::run_lock`], which refuses a lock without its `RunLockWait`), with the run's
/// `Repo` and `Pc` read as `drain::session_of` reads them; `None` for none. Else the usage line.
fn run_lock_asked(payload: &Payload) -> Result<Option<RunLockAsked<'_>>, String> {
    let (Some(name), Some(wait)) = (payload.run_lock()?, payload.run_lock_wait()?) else {
        return Ok(None);
    };
    Ok(Some(RunLockAsked {
        name,
        wait,
        repo: payload.repo()?.unwrap_or(""),
        pc: payload.pc()?.unwrap_or(""),
    }))
}

/// What a run reads of its payload.
pub struct Request<'p> {
    /// The main repo, checked out in the work folder, or in `<work>/<leaf>` on a pair run.
    pub main: Repo<'p>,
    /// Each sibling of a pair run, in the payload's order, checked out in `<work>/<name>`; none on a run of one repo.
    pub siblings: Vec<Repo<'p>>,
    /// The work folder's key.
    pub key: &'p str,
    /// The work folder, `<root>/work/<key>`: the main repo's tree on a run of one repo, and the folder holding each
    /// repo's tree on a pair run. The lock, the index and the run's records sit beside it.
    pub work: &'p str,
    /// The work root, which git never searches up into.
    pub root: String,
    /// The folder holding the work folders, `<root>/work`, which git runs in.
    pub parent: &'p Path,
    /// The run's nonce, which its refusal tags and its start marker name.
    pub nonce: &'p str,
    /// The run's ceiling in whole seconds of load-adjusted time, `None` for none.
    pub timeout: Option<u64>,
    /// The PC's name for the builder, empty when the payload gives none.
    pub host: &'p str,
    /// The work lock, `<work>.lock`.
    pub lock: &'p str,
    /// The index the back commit is made with, `<work>.index`.
    pub index: &'p str,
    /// The run's job name.
    pub job: &'p str,
    /// The command's words, its program first.
    pub command: Vec<String>,
    /// The folder the command runs in, relative to the work folder; empty for the work folder itself.
    pub subfolder: &'p str,
    /// The back commit's author and committer variables.
    pub identity: Vec<(String, String)>,
    /// The caller's variables for the command.
    pub env: Vec<(String, String)>,
    /// The Godot version the run chose, `GodotVersion`; `None` for none.
    pub godot: Option<&'p str>,
    /// The Blender version the run chose, `BlenderVersion`; `None` for none.
    pub blender: Option<&'p str>,
    /// The names `EngineEnv` sets to the chosen Blender install's program, in order; with no [`Request::blender`],
    /// each is removed from what the box hands the command, a caller's pair for it kept. The tool and package restores
    /// never see one: each is removed from the environment they inherit, and they take no caller's pairs; the restore for
    /// the framework override takes the caller's pairs, a pair for a blender name kept.
    pub blender_names: Vec<String>,
    /// The words after `dotnet` of the restore run before the command for a framework override, `PreRestore`; `None`
    /// for none.
    pub pre_restore: Option<Vec<String>>,
    /// The digest of the inputs manifest the PC sent before the run, `InputsDigest`; `None` for none.
    pub inputs_digest: Option<&'p str>,
    /// The outputs the run brings back after a passing command, and the test reports among them after a failed one,
    /// `Outputs`, `OutputsFull` and `OutputsWritten`; `None` without globs.
    pub outputs: Option<Asked<'p>>,
    /// The cross build run after a passing command, before its outputs are brought back, `CrossBuild`; `None` for none.
    pub cross: Option<CrossBuild>,
    /// The builder-wide lock the run holds from just before its command to the end of its pack; `None` for none.
    pub run_lock: Option<RunLockAsked<'p>>,
    /// The run's repo, `Repo`, as the holder record of the tool restore's lock names it: `?` when the payload gives none
    /// it can use ([`named`]).
    pub repo: &'p str,
    /// The run's PC, `Pc`, named as [`Request::repo`] is.
    pub pc: &'p str,
    /// The first thing the payload asks for that this builder does not build, in the order the payload is read.
    pub(super) unbuilt: Option<Unbuilt>,
}

/// The name a payload's `text` gives a holder record; `?` for one absent, empty or not a text, which refuses no run.
fn named(text: Result<Option<&str>, String>) -> &str {
    text.ok().flatten().filter(|text| !text.is_empty()).unwrap_or("?")
}

impl<'p> Request<'p> {
    /// Reads `payload` in the order the Windows box reads it, each key checked as it does, the outputs asked for
    /// ([`Asked::new`]) read once the output folder is; then notes the first thing asking for what this builder does not
    /// build: `Desktop`, `CommitStage`, a warm-up's `WarmCommands`, an unreal `EngineEnv` name, `UnrealVersion` or
    /// `SentDigest`; then, last, the repos ([`repos`]), a sibling pair and its `SiblingLfsDigests` as `gate-wire` checks
    /// them. A work root holding a `:` is refused just after the work folder is read ([`work_layout`]).
    ///
    /// # Errors
    ///
    /// The usage line of the first key that cannot be read.
    pub fn read(payload: &'p Payload) -> Result<Request<'p>, String> {
        let snapshot = payload.snapshot()?;
        let (key, work) = payload.work_folder()?;
        let (root, parent) = work_layout(work)?;
        let (globs, full) = (payload.output_globs()?, payload.outputs_full()?);
        let failure = payload.failure_output_globs()?;
        let cross = payload.cross_build()?;
        let nonce = payload.nonce()?;
        let written = payload.outputs_written()?;
        let outputs = Asked::new((&globs, &failure), full, key, nonce, payload.output_folder(work)?)?
            .map(|asked| asked.written_only(written).crossed_for(cross.as_ref().map(|cross| cross.rid.as_str())));
        let (timeout, host) = (payload.timeout()?, payload.optional_text("Host")?);
        // Judged here, before the admission; the run's take of the builder reads it.
        payload.critical()?;
        let desktop = payload.desktop()?;
        if desktop && payload.desktop_wait()?.is_none() {
            return Err("gate: box payload lacks DesktopWait".to_owned());
        }
        let run_lock = run_lock_asked(payload)?;
        let bare = payload.path("Bare")?;
        let lock = payload.beside_work("Lock", work, "lock")?;
        let index = payload.beside_work("Index", work, "index")?;
        let job = payload.job(key)?;
        let commands = payload.commands()?;
        let warm = commands.warm_hash.is_some();
        if desktop && warm {
            return Err("gate: box payload asks a warm-up for the desktop".to_owned());
        }
        let subfolder = payload.optional_text("Subfolder")?;
        let identity = payload.identity()?;
        let env = payload.caller_env()?;
        let godot = payload.godot_version()?;
        let engine_env = payload.engine_env()?;
        // Only an unreal name is refused: this builder serves Blender, never Unreal Engine.
        let unreal_env = engine_env.iter().any(|(_, kind)| *kind == EngineKind::Unreal);
        let blender_names: Vec<String> = engine_env
            .into_iter()
            .filter(|(_, kind)| *kind == EngineKind::Blender)
            .map(|(name, _)| name)
            .collect();
        let unreal = payload.unreal_version()?.is_some();
        let blender = payload.blender_version()?;
        let inputs_digest = payload.inputs_digest()?;
        let sent = payload.sent_digest()?.is_some();
        let pre_restore = payload.pre_restore()?;
        let lfs_digest = payload.lfs_digest()?;
        // Just before the repos, where the Windows box reads it beside the repos' default branch.
        let commit_stage = payload.commit_stage_head()?.is_some();
        // Last, so a payload a run of one repo refuses is refused with the same line whatever its Pair says.
        let (main, siblings) = repos(payload, work, bare, (snapshot, lfs_digest))?;
        let unbuilt = [
            (desktop, Refusal::Desktop, "Desktop"),
            (commit_stage, Refusal::Layout, "CommitStage"),
            (warm, Refusal::Layout, "WarmCommands"),
            (unreal_env, Refusal::Layout, "EngineEnv"),
            (unreal, Refusal::Layout, "UnrealVersion"),
            (sent, Refusal::Sent, "SentDigest"),
        ]
        .into_iter()
        .find_map(|(asked, refusal, key)| asked.then_some(Unbuilt { refusal, key }));
        Ok(Request {
            main,
            siblings,
            key,
            work,
            root,
            parent,
            nonce,
            timeout,
            host,
            lock,
            index,
            job,
            command: commands.words.into_iter().next().unwrap_or_default(),
            subfolder,
            identity,
            env,
            godot,
            blender,
            blender_names,
            pre_restore,
            inputs_digest,
            outputs,
            cross,
            run_lock,
            repo: named(payload.repo()),
            pc: named(payload.pc()),
            unbuilt,
        })
    }

    /// The main repo's tree, which the command's subfolder is placed in.
    #[must_use]
    pub fn tree(&self) -> &str {
        &self.main.tree
    }

    /// Every repo of the run, the main one first.
    pub fn repos(&self) -> impl Iterator<Item = &Repo<'_>> {
        self.laying().repos()
    }

    /// What the work folder's layout reads of the run.
    pub(crate) fn laying(&self) -> Laying<'_> {
        Laying {
            work: self.work,
            parent: self.parent,
            key: self.key,
            main: &self.main,
            siblings: &self.siblings,
        }
    }
}

/// Checks, making nothing and before the lock, what the run's lock and git steps lie in, as the preflight checks it:
/// `Bare` at `<root>/<name>.git` unless the run is a pair's, whose bare repositories `gate-wire` checked as it read the
/// pair ([`checked_root`]); the work root trusted and `<root>/work` the box user's own folder when they are there
/// ([`records_folder`]); and every repo's bare repository the box user's own folder when it is there
/// ([`files::unusable_folder`]). Else the line and the status.
pub(super) fn root_checked(request: &Request<'_>) -> Result<(), (String, u8)> {
    checked_root(request.work, &request.main.bare, !request.siblings.is_empty()).map_err(|line| (line, USAGE_STATUS))?;
    records_folder(&request.root, request.parent)?;
    request
        .repos()
        .find_map(|repo| files::unusable_folder(Path::new(&repo.bare), false))
        .map_or(Ok(()), |flaw| Err(unusable_refusal(flaw, false)))
}
