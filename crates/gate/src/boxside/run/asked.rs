//! What a run reads of its payload (`Request`) and one repo of a run (`Repo`).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use gate_wire::{EngineKind, PathForm, Payload, bare_stem, trees};

use crate::boxside::outputs::Asked;
use crate::boxside::preflight;
use crate::boxside::probe;
use crate::boxside::run::{DesktopTake, Laid, box_variables, resolved_blender, resolved_engine};

#[cfg(doc)]
use crate::boxside::run::{WorkGit, with_blender, with_git_bin_first, with_unreal};

#[cfg(doc)]
use crate::boxside::tools;

/// What a run reads of its payload. `work` is the work folder, which the lock, the index and the tools record sit beside;
/// it is the main repo's tree on a run of one repo, and holds the tree of each repo of a sibling pair.
pub(in crate::boxside) struct Request<'a> {
    pub(in crate::boxside) key: &'a str,
    /// The main repo, checked out in the work folder, or in `{work}\{leaf}` on a pair run.
    pub(super) main: Repo<'a>,
    /// Each sibling of a pair run, in the payload's order, checked out in `{work}\{name}`; none on a run of one repo.
    pub(super) siblings: Vec<Repo<'a>>,
    /// The trees of a sibling pair's run below the work folder ([`gate_wire::Pair::trees`]), the main repo's folder
    /// first, then each sibling's; empty for one repo, whose tree is the work folder itself.
    trees: Vec<String>,
    pub(in crate::boxside) work: &'a str,
    pub(super) lock: &'a str,
    pub(super) index: &'a str,
    pub(in crate::boxside) job: &'a str,
    /// Each command's words, its program first: the one command of a run, or each of a warm-up's in order.
    pub(in crate::boxside) commands: Vec<Vec<String>>,
    /// The warm-up file's hash a warm-up records in `{Work}.warm` once every command passed; `None` for a run.
    pub(super) warm_hash: Option<&'a str>,
    pub(super) subfolder: &'a str,
    pub(super) identity: Vec<(String, String)>,
    /// The caller's variables for the command, `Env`: each a name and a value, set over the box's own environment and
    /// under the gate's own settings; none when the payload gives none.
    pub(super) env: Vec<(String, String)>,
    /// The version of the Godot install the run uses, `GodotVersion`, `major.minor.patch`; `None` when none is chosen.
    pub(super) godot: Option<&'a str>,
    /// The Unreal Engine install the run's `UnrealVersion` names, resolved once as the request is read
    /// ([`resolved_engine`]) and handed to every command alike: `Ok(None)` when none is chosen, `Err` with the line its
    /// commands fail to start with when it does not resolve.
    pub(super) engine: Result<Option<PathBuf>, String>,
    /// The `blender.exe` of the Blender install the run's `BlenderVersion` names, resolved once as the request is read
    /// ([`resolved_blender`]) and handed to every command alike, as [`Request::engine`] is.
    pub(super) blender: Result<Option<PathBuf>, String>,
    /// The names `EngineEnv` sets to a chosen engine install, each with its kind ([`with_unreal`], [`with_blender`]), as the repo's
    /// toolchain manifest `[env]` names them; none when the payload gives none. Every process the box starts for the
    /// run's repo loses the values it inherited for them, whatever their kind ([`box_variables`]).
    pub(in crate::boxside) engine_env: Vec<(String, EngineKind)>,
    /// The folders the run writes ([`preflight::refused_folders`]): no folder a command runs from may lie inside one,
    /// neither the chosen engine's ([`resolved_engine`]) nor Git's `bin` ([`with_git_bin_first`]).
    pub(super) refused: Vec<PathBuf>,
    /// The outputs the run brings back, `None` when it has no output globs.
    pub(super) outputs: Option<Asked<'a>>,
    /// The run's `Nonce`, which its start marker and its refusal tags name.
    pub(in crate::boxside) nonce: &'a str,
    /// The run's ceiling in whole seconds of load-adjusted time, `None` for a run the box gives none.
    pub(in crate::boxside) timeout: Option<u64>,
    /// How the run takes the builder's desktop, from its `Desktop`, `DesktopSession` and `DesktopWait` keys: a locked
    /// run with the whole seconds it may wait for the lock, or a session run; `None` for a run on the box's own
    /// session, whatever its `DesktopWait` and `DesktopSession` said.
    pub(super) desktop: Option<DesktopTake>,
    /// The run's repository, its `Repo`, which the record of a run holding the builder's desktop lock names; the work
    /// folder's key when the payload gives none, and on a run that takes no lock (a session run, or one that does not
    /// ask for the desktop), whatever it gives.
    pub(super) repo: &'a str,
    /// The PC's name for the builder, which the box's kill line names, empty when the payload gives none.
    pub(super) host: &'a str,
    /// The digest of the inputs manifest the client installed the run's inputs from, `None` when it sent none.
    pub(super) inputs_digest: Option<&'a str>,
    /// The digest of the manifest of the PC's build the client sent the work folder, `SentDigest`, `None` when it sent
    /// none.
    pub(in crate::boxside) sent_digest: Option<&'a str>,
    /// The words after `dotnet` of the restore run before the command for a framework override, `PreRestore`
    /// ([`tools::update_pre`]); `None` when the payload gives none.
    pub(in crate::boxside) pre_restore: Option<Vec<String>>,
    /// The folders below the main repo's tree whose files the clear after an interrupted command leaves alone,
    /// `SpareFolders`; none when the payload gives none.
    spare: Vec<String>,
    /// The `--lock` the run holds, its `RunLock`, which this box refuses ([`LOCK_REFUSED_LINE`]); `None` for a run
    /// holding none.
    pub(super) run_lock: Option<&'a str>,
}

/// The line a Windows box says after its `lock` refusal tag: it holds no `--lock` locks.
pub(super) const LOCK_REFUSED_LINE: &str = "gate: a Windows builder holds no --lock locks";

impl Request<'_> {
    /// Whether this run is a commit stage's.
    pub(in crate::boxside) fn commit_stage(&self) -> bool {
        self.main.head.is_some()
    }

    pub(super) fn read(payload: &Payload) -> Result<Request<'_>, String> {
        // The snapshot first, as the wrapper refuses a payload without one before the lock or the checkout.
        let snapshot = payload.snapshot()?;
        let (key, work) = payload.work_folder()?;
        let (globs, full) = (payload.output_globs()?, payload.outputs_full()?);
        let failure = payload.failure_output_globs()?;
        // Only a macOS builder cross-builds: a run asking for one is refused rather than run without it.
        if payload.cross_build()?.is_some() {
            return Err("gate: box payload CrossBuild is a macOS builder's key; this box cannot cross-build".to_owned());
        }
        let nonce = payload.nonce()?;
        let outputs = Asked::new((&globs, &failure), full, key, nonce, payload.output_folder(work)?)?;
        let (timeout, host) = (payload.timeout()?, payload.optional_text("Host")?);
        // Judged here, before the admission; the run's take of the builder reads it.
        payload.critical()?;
        // Read and judged here; the run refuses it once read, before its admission and its work lock.
        let run_lock = payload.run_lock()?;
        // A run of the builder's desktop has to say how long it may wait for one; a wait no run asks for is ignored,
        // whatever it says.
        let asked = payload.desktop()?;
        // A session run says its wait too, which it never spends: it takes no lock.
        let session = payload.desktop_session()?;
        // A hidden run is a session run whose command gets a desktop of its own.
        let hidden = payload.desktop_hidden()?;
        let desktop = if asked {
            let wait = payload.desktop_wait()?.ok_or_else(|| "gate: box payload lacks DesktopWait".to_owned())?;
            Some(if session {
                DesktopTake::Session { hidden }
            } else {
                DesktopTake::Locked { wait }
            })
        } else {
            None
        };
        // Only a locked run's holder record names it, so no other run reads it.
        let repo = if matches!(desktop, Some(DesktopTake::Locked { .. })) {
            payload.repo()?.unwrap_or(key)
        } else {
            key
        };
        let bare = payload.path("Bare")?;
        let lock = payload.beside_work("Lock", work, "lock")?;
        let index = payload.beside_work("Index", work, "index")?;
        let job = payload.job(key)?;
        let commands = payload.commands()?;
        // A warm-up's commands run on the box's own session alone.
        if asked && commands.warm_hash.is_some() {
            return Err("gate: box payload asks a warm-up for the desktop".to_owned());
        }
        let subfolder = payload.optional_text("Subfolder")?;
        let identity = payload.identity()?;
        let env = payload.caller_env()?;
        let godot = payload.godot_version()?;
        let refused = preflight::refused_folders(payload, work);
        // Before the engine is resolved, so a malformed one is refused before any engine folder is probed.
        let engine_env = payload.engine_env()?;
        let unreal_version = payload.unreal_version()?;
        let blender_version = payload.blender_version()?;
        // The box's own environment, read once for both installs' roots.
        let variables = box_variables(&[]);
        let engine = resolved_engine(unreal_version, variables.get(probe::UNREAL_ROOT), &refused);
        let blender_root = variables.get(probe::BLENDER_ROOT).map(OsStr::to_os_string);
        let blender = resolved_blender(blender_version, blender_root.as_deref(), variables, &refused);
        let inputs_digest = payload.inputs_digest()?;
        let sent_digest = payload.sent_digest()?;
        let pre_restore = payload.pre_restore()?;
        let spare = payload.spare_folders()?;
        let lfs_digest = payload.lfs_digest()?;
        // Last, so a payload a run of one repo refuses is refused with the same line whatever its Pair says.
        let (main, siblings, trees) = repos(payload, work, (bare, snapshot), lfs_digest)?;
        Ok(Request {
            key,
            main,
            siblings,
            trees,
            work,
            lock,
            index,
            job,
            commands: commands.words,
            warm_hash: commands.warm_hash,
            subfolder,
            identity,
            env,
            godot,
            engine,
            blender,
            engine_env,
            refused,
            outputs,
            nonce,
            timeout,
            desktop,
            repo,
            host,
            inputs_digest,
            sent_digest,
            pre_restore,
            spare,
            run_lock,
        })
    }

    /// Whether any repo of the run carries LFS content: an `LfsDigest` for the main repo or a `SiblingLfsDigests` entry
    /// for a sibling ([`Repo::lfs_digest`]).
    pub(super) fn carries_lfs(&self) -> bool {
        self.repos().any(|repo| repo.lfs_digest.is_some())
    }

    /// The main repo's tree, which the command's subfolder, the tool manifests and the outputs are read in.
    pub(in crate::boxside) fn tree(&self) -> &str {
        &self.main.tree
    }

    /// Each command's words, its program first, as the payload gives them: one command for a run, each of a warm-up's
    /// in order.
    pub(in crate::boxside) fn commands(&self) -> &[Vec<String>] {
        &self.commands
    }

    /// Every repo of the run, the main one first.
    pub(super) fn repos(&self) -> impl Iterator<Item = &Repo<'_>> {
        std::iter::once(&self.main).chain(&self.siblings)
    }

    /// The trees of a sibling pair's run below the work folder, the main repo's folder first, then each sibling's;
    /// empty for one repo, whose tree is the work folder itself.
    pub(in crate::boxside) fn trees(&self) -> Vec<&str> {
        self.trees.iter().map(String::as_str).collect()
    }

    /// The work folder and the repos the run lays out in it.
    pub(super) fn laid(&self) -> Laid<'_> {
        Laid {
            work: self.work,
            key: self.key,
            main: &self.main,
            siblings: &self.siblings,
            spare: &self.spare,
        }
    }

    /// The main repo's name as routing names it ([`repo_name_of`]).
    pub(super) fn repo_name(&self) -> &str {
        repo_name_of(&self.main.bare)
    }
}

/// The name routing gives the repo of the bare repository `bare`: the stem of `{name}.git` ([`bare_stem`]), or the
/// bare repository's whole file name when it is not of that form.
pub(super) fn repo_name_of(bare: &str) -> &str {
    let (folder, file) = bare.rsplit_once(['\\', '/']).unwrap_or(("", bare));
    bare_stem(bare, folder, PathForm::Windows).unwrap_or(file)
}

/// Whether the folder at `path` below the work folder is one `spared` names below the main repo's tree, whose names
/// below the work folder are `base` (none for one repo, the leaf on a pair run): its first names those of `base`
/// ignoring ASCII letter case, and
/// its names below them, each valid Unicode, matched as [`Spared::spares`] matches them. A folder outside the main
/// repo's tree, or with a name that is not valid Unicode, is never spared.
///
/// [`Spared::spares`]: gate_router::spare::Spared::spares
pub(super) fn spared_below(spared: &gate_router::spare::Spared, base: &[String], path: &Path) -> bool {
    if spared.is_empty() {
        return false;
    }
    let Some(names) = path.iter().map(OsStr::to_str).collect::<Option<Vec<&str>>>() else {
        return false;
    };
    let Some((head, below)) = names.split_at_checked(base.len()) else {
        return false;
    };
    head.iter().zip(base).all(|(name, base)| name.eq_ignore_ascii_case(base)) && !below.is_empty() && spared.spares(below)
}
/// The main repo and the siblings of a run in the work folder `work`: with no `Pair`, the one repo of `bare` checked out
/// at `snapshot` in `work` itself; with one, the main repo in `{work}\{leaf}` and each sibling in `{work}\{name}` with
/// its own bare repository and its commit from `SiblingSnapshots`. Each repo's default branch is the main repo's `Base`
/// or the sibling's from `SiblingBases`, and its LFS digest the main repo's `lfs_digest`, the payload's `LfsDigest`, or
/// the sibling's from `SiblingLfsDigests`. Only the main repo is a commit stage's, with the PC's `HEAD` from the
/// payload's `Head`, when its `CommitStage` says so. Else the usage line, a `SiblingLfsDigests` without a `Pair` among
/// them. The pair's trees ([`gate_wire::Pair::trees`]) come with them, none for one repo.
fn repos<'a>(payload: &'a Payload, work: &str, (bare, snapshot): (&str, &'a str), lfs_digest: Option<&'a str>) -> Result<Repos<'a>, String> {
    let base = payload.base()?;
    let head = payload.commit_stage_head()?;
    let Some(pair) = payload.pair()? else {
        payload.sibling_lfs_digests(None)?;
        let (tree, _) = trees(work, None, PathForm::Windows);
        return Ok((
            Repo::new(None, tree, bare, snapshot).based(base).staged(head).digested(lfs_digest),
            Vec::new(),
            Vec::new(),
        ));
    };
    let commits = payload.sibling_snapshots(&pair)?;
    let bases = payload.sibling_bases(&pair)?;
    let digests = payload.sibling_lfs_digests(Some(&pair))?;
    let names = pair.trees();
    let (main_tree, sibling_trees) = trees(work, names.split_first().map(|(leaf, siblings)| (*leaf, siblings)), PathForm::Windows);
    let main = Repo::new(Some(pair.leaf()), main_tree, bare, snapshot)
        .based(base)
        .staged(head)
        .digested(lfs_digest);
    let siblings = pair
        .siblings()
        .iter()
        .zip(commits)
        .zip(bases)
        .zip(digests)
        .zip(sibling_trees)
        .map(|((((sibling, commit), base), digest), tree)| Repo::new(Some(sibling.name()), tree, sibling.bare(), commit).based(base).digested(digest))
        .collect();
    Ok((main, siblings, names.into_iter().map(str::to_owned).collect()))
}

/// What [`repos`] reads of a run's payload: the main repo, the siblings of a pair, and the pair's trees.
type Repos<'a> = (Repo<'a>, Vec<Repo<'a>>, Vec<String>);

/// One repo of a run, made once as the payload is read: its name on a pair run, its tree, the bare repository its
/// snapshot is fetched from and its back commit pushed to, the commit checked out, and the PC's default branch, whose
/// `refs/gate-base/<key>` the fetch names `refs/remotes/origin/<base>` in the tree, `None` for a repo the PC sent none
/// of, and on a commit stage's repo the PC's `HEAD` commit, fetched with the snapshot ([`WorkGit::fetched`]), to which
/// its `HEAD` is soft-reset after the checkout ([`WorkGit::at_pc_head`]), its back commit made on the snapshot
/// ([`Repo::back_parent`]); `None` on any other repo. Every git call in its tree names the tree's own `.git` and the tree ([`Repo::at`]), so no `core.worktree` and no
/// repository above it is followed.
pub(super) struct Repo<'a> {
    pub(super) name: Option<String>,
    pub(super) tree: String,
    pub(super) bare: String,
    pub(super) snapshot: &'a str,
    pub(super) base: Option<&'a str>,
    pub(super) head: Option<&'a str>,
    /// The digest of the LFS manifest of the objects this repo's snapshot's pointers name, as the client sent it,
    /// `None` when it sent none. Past the repo's cover check, a repo has one exactly when its snapshot holds LFS
    /// pointers.
    pub(super) lfs_digest: Option<&'a str>,
    git_dir: String,
    work_tree: String,
}

impl<'a> Repo<'a> {
    pub(super) fn new(name: Option<&str>, tree: String, bare: &str, snapshot: &'a str) -> Repo<'a> {
        Repo {
            name: name.map(str::to_owned),
            git_dir: format!(r"--git-dir={tree}\.git"),
            work_tree: format!("--work-tree={tree}"),
            tree,
            bare: bare.to_owned(),
            snapshot,
            base: None,
            head: None,
            lfs_digest: None,
        }
    }

    /// This repo with the LFS digest `lfs_digest`.
    fn digested(self, lfs_digest: Option<&'a str>) -> Repo<'a> {
        Repo { lfs_digest, ..self }
    }

    /// This repo with the default branch `base`.
    fn based(self, base: Option<&'a str>) -> Repo<'a> {
        Repo { base, ..self }
    }

    /// This repo as a commit stage's on the PC's `HEAD` commit `head`, or as no commit stage's when `None`.
    fn staged(self, head: Option<&'a str>) -> Repo<'a> {
        Repo { head, ..self }
    }

    /// What the back commit is made on and compared with: the snapshot on a commit stage's repo, whose `HEAD` is the
    /// PC's, so the PC's sync-back finds it made from the snapshot; else `HEAD`.
    pub(super) fn back_parent(&self) -> &str {
        if self.head.is_some() { self.snapshot } else { "HEAD" }
    }

    /// The options that point git at this repo's tree.
    pub(super) fn at(&self) -> [&str; 2] {
        [&self.git_dir, &self.work_tree]
    }

    /// The step `step` as its lines name it ([`preflight::named_step`]).
    pub(super) fn step(&self, step: &str) -> String {
        preflight::named_step(step, self.name.as_deref())
    }
}
