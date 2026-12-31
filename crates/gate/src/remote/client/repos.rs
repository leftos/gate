//! The folders and locks an attempt holds, its snapshots, its locations and its LFS files.

use std::path::{Path, PathBuf};

use gate_inputs::lfs::{Listed, Small, is_attributes};
use gate_router::repo_name;
use gate_wire::{PairRefused, Payload};

use super::phases::{bounded, busy, not_routed, repo_end, root_checked, same_path, sibling_end, who};
use super::run_call::git_end;
use super::tree::Tree;
use super::{Attempt, End, Repo, RunHold};
use crate::remote::Warmth;
use crate::remote::git::Git;
use crate::remote::held::{Held, sibling_who};
use crate::remote::lfs;
use crate::remote::outputs::Unbuilt;
use crate::remote::payload::{self, Location};
use crate::remote::snapshot::{self, Bounded, Place, Snapshot};
#[cfg(feature = "test-seams")]
use crate::remote::tamper;
use crate::remote::worktree_lock::{self, Folder, Locked, Wait};

impl Attempt<'_, '_> {
    /// What the snapshot of the repository at `at` in the run's order sends, and the builder that receives it, named by
    /// both kinds: a commit stage's main repository its staged tree, every other its worktree; each builds the bridge
    /// this builder is given.
    pub(super) fn sent(&self, at: usize) -> snapshot::Sent<'_> {
        if self.call.commit_stage && at == 0 {
            snapshot::Sent::Staged(self.call.builder.id.as_deref())
        } else {
            snapshot::Sent::Worktree(self.call.builder.id.as_deref())
        }
    }

    /// The snapshot of the call's worktree.
    fn snapshot(&self) -> Result<Snapshot, End> {
        let roots = [PathBuf::from(self.call.root)];
        snapshot::take(&roots, self.call.key, self.sent(0), self.git, self.call.interrupt)
            .map_err(git_end)?
            .pop()
            .ok_or_else(|| End::Failed("the snapshot made no commit".to_owned()))
    }

    /// For a call that carries siblings, holds the pair's folders ([`Held::hold`]) and bounds every git call about the
    /// pair at the root's parent; for a run of one repository, checks its root ([`root_checked`]). Then, for every run,
    /// takes the worktree locks of the root and of each sibling, in the order of their ids, waiting for one another
    /// routed run holds until the lock wait has passed. A folder that cannot be held or checked, and a lock still held
    /// past the wait, keep the run here naming the repository.
    pub(in crate::remote) fn hold_run(&mut self) -> Result<(), End> {
        self.go_on()?;
        let call = self.call;
        // A single repository's root stays open, so it cannot be moved or replaced, until its lock holds it.
        let (held, _root) = if call.siblings.is_empty() {
            (None, Some(root_checked(call)?))
        } else {
            let held = Held::hold(call.root, call.root_id, call.leaf, &call.siblings);
            (Some(held.map_err(|refused| End::NotRouted(refused.line()))?), None)
        };
        let main = Folder {
            name: call.leaf,
            root: call.root,
            id: call.root_id,
        };
        let siblings = call.siblings.iter().map(|sibling| Folder {
            name: sibling.name(),
            root: sibling.root(),
            id: sibling.id(),
        });
        let folders: Vec<Folder<'_>> = std::iter::once(main).chain(siblings).collect();
        let leaf = call.leaf.to_owned();
        let wait = Wait::until(self.lock_wait, call.interrupt, move |name, _| busy(&leaf, name));
        let locks = worktree_lock::held_or(call.state, &folders, &wait, |line| self.say(line))?;
        if held.is_some() {
            let Some(parent) = Path::new(call.root).parent() else {
                return Err(not_routed(call.leaf, "has no parent folder"));
            };
            self.ceiling = Some(parent.to_path_buf());
        }
        self.held_run = Some(RunHold {
            held,
            locks,
            folders: Vec::new(),
        });
        Ok(())
    }

    /// Lets the run's worktree locks go, so another run of a worktree goes on; its folders stay open, and a pair's held,
    /// until [`Attempt::release_run`].
    pub(super) fn let_locks_go(&mut self) {
        if let Some(run) = &mut self.held_run {
            run.folders.extend(run.locks.drain(..).map(Locked::into_folder));
        }
    }

    /// Reads every held folder of a pair again ([`Held::recheck`]): one that moved keeps the run here naming it.
    fn recheck_pair(&self) -> Result<(), End> {
        match self.held_pair() {
            Some(held) => held.recheck().map_err(|refused| End::NotRouted(refused.line())),
            None => Ok(()),
        }
    }

    /// The pair's folders while they are held; `None` for a run of one repository and once let go.
    fn held_pair(&self) -> Option<&Held> {
        self.held_run.as_ref().and_then(|run| run.held.as_ref())
    }

    /// Lets the run's folders go, and any lock it still has, once every repository is pushed and saved, after reading
    /// every held folder's path again ([`Attempt::recheck_pair`]).
    pub(in crate::remote) fn release_run(&mut self) -> Result<(), End> {
        let rechecked = self.recheck_pair();
        self.places.clear();
        self.held_run = None;
        rechecked
    }

    /// Holds the git folder and the common folder git named at `place` for the repository said as `who`
    /// ([`Held::hold_git`]); the common folder's id.
    fn hold_git(&mut self, who: &str, place: &Place) -> Result<gate_router::FolderId, End> {
        let Some(held) = self.held_run.as_mut().and_then(|run| run.held.as_mut()) else {
            return Err(End::Failed(format!("the folders of {who} are not held")));
        };
        held.hold_git(who, &place.git_dir, &place.common)
            .map_err(|refused| End::NotRouted(refused.line()))
    }

    /// Where git found the pair's repository whose root is `folder` at its check; else, for a root spelled other than
    /// the one recorded then, why it has none.
    fn place_at(&self, folder: &Path) -> Result<&Place, String> {
        self.places
            .iter()
            .find(|(root, _)| Path::new(root) == folder)
            .map(|(_, place)| place)
            .ok_or_else(|| format!("the git location of {} was not recorded at its check", folder.display()))
    }

    /// The pair's repository whose root is `folder` as its git calls ask about it: while the pair is held, at the place
    /// git found it at its check ([`Attempt::place_at`]), one with none recorded failing; once let go, bounded at the
    /// pair's parent alone; `None` for a run of one repository.
    pub(super) fn bound_at<'b>(&'b self, folder: &'b Path) -> Result<Option<Bounded<'b>>, String> {
        let Some(ceiling) = self.ceiling.as_deref() else {
            return Ok(None);
        };
        let place = if self.held_pair().is_some() {
            Some(self.place_at(folder)?)
        } else {
            None
        };
        Ok(Some(Bounded {
            root: folder,
            ceiling,
            place,
        }))
    }

    /// The repositories the run sends: the main one, named by its folder name, then each sibling in declared order.
    pub(super) fn repos(&self) -> Vec<Repo> {
        let call = self.call;
        let main = Repo {
            name: call.leaf.to_owned(),
            root: call.root.to_owned(),
            on_builder: call.repo.to_owned(),
            bare: String::new(),
        };
        let siblings = call.siblings.iter().map(|sibling| Repo {
            name: sibling.name().to_owned(),
            root: sibling.root().to_owned(),
            on_builder: repo_name(sibling.name()),
            bare: String::new(),
        });
        std::iter::once(main).chain(siblings).collect()
    }

    /// The snapshot of each of `repos`, in order. A pair's repositories are each asked first, git bounded at the
    /// pair's parent, where git finds them: one whose top folder is not its root, one whose git folders cannot be held
    /// ([`Held::hold_git`]), and two that share a common folder, keep the run here, as a sibling's git failure does;
    /// the main one's git failure ends the run. Each is then snapshotted at the place git found it, and the pair's
    /// folders read again after each snapshot.
    pub(super) fn snapshots(&mut self, repos: &[Repo]) -> Result<Vec<Snapshot>, End> {
        let now = std::time::SystemTime::now();
        // A seam's age past the clock's start takes the start, so no age can panic.
        self.snapshot_taken = Some(now.checked_sub(self.snapshot_age).unwrap_or(std::time::SystemTime::UNIX_EPOCH));
        let Some(ceiling) = self.ceiling.clone() else {
            return self.snapshot().map(|snapshot| vec![snapshot]);
        };
        let mut commons: Vec<(&str, gate_router::FolderId)> = Vec::with_capacity(repos.len());
        for (at, repo) in repos.iter().enumerate() {
            self.go_on()?;
            let place = snapshot::place_of(bounded(repo, &ceiling), self.git, self.call.interrupt)
                .map_err(|error| repo_end(at, &repo.name, git_end(error)))?;
            let who = who(at, &repo.name);
            if !same_path(&place.top, &repo.root) {
                return Err(not_routed(
                    &who,
                    format_args!("is not the top folder of its git repository: git names {}", place.top),
                ));
            }
            let common = self.hold_git(&who, &place)?;
            if let Some((other, _)) = commons.iter().find(|(_, seen)| *seen == common) {
                return Err(not_routed(&who, format_args!("shares its git repository with {other}")));
            }
            commons.push((&repo.name, common));
            self.places.push((repo.root.clone(), place));
        }
        let mut snapshots = Vec::with_capacity(repos.len());
        for (at, repo) in repos.iter().enumerate() {
            let root = Path::new(&repo.root);
            let bound = Bounded {
                place: Some(self.place_at(root).map_err(End::Failed)?),
                ..bounded(repo, &ceiling)
            };
            let taken = snapshot::take_bounded(bound, self.call.key, self.sent(at), self.git, self.call.interrupt);
            snapshots.push(taken.map_err(|error| repo_end(at, &repo.name, git_end(error)))?);
            #[cfg(feature = "test-seams")]
            if at == 0 {
                tamper::at(self.tamper, tamper::AFTER_FIRST_SNAPSHOT, self.call)?;
            }
            self.recheck_pair()?;
        }
        Ok(snapshots)
    }

    /// The run's place on the builder, with the pair of `repos` when it has siblings, read back with the box's own
    /// reader before anything is sent, which names each sibling's bare repository; each of `repos` is given its bare. A
    /// pair the box would refuse keeps the run here naming the sibling.
    pub(super) fn location(&mut self, repos: &mut [Repo]) -> Result<Location, End> {
        let warm_up = matches!(self.call.warmth, Warmth::WarmUp { .. });
        let location =
            Location::under(&self.profile(), self.call.repo, self.call.key, &payload::job_nonce()).with_session(self.call.session, warm_up);
        let location = location.with_spare(self.call.spare_folders);
        let Some((main, siblings)) = repos.split_first_mut() else {
            return Ok(location);
        };
        main.bare.clone_from(&location.bare);
        if siblings.is_empty() {
            return Ok(location);
        }
        let names: Vec<String> = siblings.iter().map(|repo| repo.name.clone()).collect();
        let location = location.with_pair(self.call.leaf, &names);
        let decoded = Payload::decode(&payload::location_word(&location), location.form).map_err(PairRefused::from);
        let pair = match decoded.and_then(|payload| payload.laid_out()) {
            Ok(Some(pair)) => pair,
            Ok(None) => return Err(End::Failed("the run's payload carries no Pair".to_owned())),
            Err(refused) => {
                let why = refused.line.strip_prefix("gate: ").unwrap_or(&refused.line);
                // A refusal of no one sibling is of the pair as a whole, which the main repository's place carries.
                let who = refused.sibling.as_deref().map_or_else(|| self.call.leaf.to_owned(), sibling_who);
                return Err(not_routed(&who, format_args!("cannot be laid out on the builder: {why}")));
            }
        };
        for (repo, sibling) in siblings.iter_mut().zip(pair.siblings()) {
            sibling.bare().clone_into(&mut repo.bare);
        }
        Ok(location)
    }

    /// The tree the parity check reads of each of `repos`' `snapshots`: the main one's as [`Attempt::tree`] reads it, a
    /// sibling's names alone; a sibling's git failure keeps the run here naming it.
    pub(super) fn trees(&mut self, repos: &[Repo], snapshots: &[Snapshot]) -> Result<Vec<Option<Tree>>, End> {
        let mut trees = Vec::with_capacity(snapshots.len());
        for (at, (repo, snapshot)) in repos.iter().zip(snapshots).enumerate() {
            let tree = if at == 0 {
                self.tree(snapshot)?
            } else {
                self.sibling_tree(repo, snapshot).map_err(|end| sibling_end(&repo.name, end))?
            };
            trees.push(tree);
        }
        Ok(trees)
    }

    /// The LFS content the run sends ([`lfs::sending`]): one per repository whose snapshot holds pointers, the objects
    /// they name, the main repository first, then the siblings in the pair's order; empty when none holds any. The main
    /// repository's blobs come from its tree's listing (`trees`), and a sibling's from a listing of its own
    /// ([`Attempt::lfs_listed`]). Content that cannot be listed refuses the route `lfs`, naming the repository in a
    /// pair; a Ctrl+C ends the run.
    pub(super) fn lfs_sending(&mut self, repos: &[Repo], snapshots: &[Snapshot], trees: &[Option<Tree>]) -> Result<Vec<lfs::Sending>, End> {
        let mut sending = Vec::new();
        let paired = repos.len() > 1;
        let main_small = trees.first().and_then(Option::as_ref).map(|tree| &tree.small);
        for (at, (repo, snapshot)) in repos.iter().zip(snapshots).enumerate() {
            self.go_on()?;
            // A tree that could not be listed is a sibling's here (the main's has no LFS phase): its check runs.
            let attributes = match trees.get(at).and_then(Option::as_ref) {
                Some(tree) if at == 0 => tree.small.attributes,
                Some(tree) => tree.names.iter().any(|name| is_attributes(name)),
                None => true,
            };
            let named = paired.then_some(repo.name.as_str());
            let Some(listed) = self.lfs_listed(repo, snapshot, (at == 0).then_some(main_small), (attributes, named))? else {
                continue;
            };
            if listed.pointers.is_empty() {
                continue;
            }
            let repo_sending = lfs::sending(listed, &repo.name, Path::new(&repo.root), at, paired);
            sending.push(repo_sending.map_err(|why| lfs::refused(self, &why))?);
        }
        Ok(sending)
    }

    /// The pointers of `repo`'s `snapshot`: for the main repository (`main` given), those among the blobs of its tree's
    /// listing ([`lfs::listed_among`]), `None` when its tree could not be listed (past the git output cap, not UTF-8,
    /// not of `ls-tree`'s form), which has no LFS phase, as before LFS content was sent; for a sibling (`main` not
    /// given), those of a listing of its own ([`lfs::listed`]). A repository whose tree holds a `.gitattributes`
    /// (`attributes`) and whose `info/attributes` is not empty is refused `lfs` first ([`lfs::unseen_attributes`]) when
    /// it uses LFS at all ([`lfs::tracks_lfs_filter`]), the line naming it as `named` in a pair, and so is a listing git
    /// fails; a Ctrl+C ends the run.
    #[expect(clippy::option_option, reason = "the main repository's listing, given, may be one that could not be made")]
    fn lfs_listed(
        &mut self,
        repo: &Repo,
        snapshot: &Snapshot,
        main: Option<Option<&Small>>,
        (attributes, named): (bool, Option<&str>),
    ) -> Result<Option<Listed>, End> {
        let root = Path::new(&repo.root);
        let (bounds, interrupt) = (self.git, self.call.interrupt);
        let small = match main {
            Some(None) => return Ok(None),
            Some(Some(small)) => Some(small),
            None => None,
        };
        if attributes {
            let unseen = self.lfs_bound(root).map_err(Unbuilt::Failed);
            let unseen = unseen.and_then(|bound| lfs::unseen_attributes(bound, bounds, interrupt));
            if let Some(why) = self.lfs_unbuilt(repo, unseen)? {
                let uses = lfs::tracks_lfs_filter(root, bounds, interrupt).map_err(lfs::unbuilt);
                if self.lfs_unbuilt(repo, uses)? {
                    let why = match named {
                        Some(name) => lfs::of_repo(name, true, &why),
                        None => why,
                    };
                    return Err(lfs::refused(self, &why));
                }
            }
        }
        let listed = match (self.lfs_bound(root), small) {
            (Ok(bound), Some(small)) => lfs::listed_among(bound, &snapshot.commit, small, bounds, interrupt),
            (Ok(bound), None) => lfs::listed(bound, &snapshot.commit, bounds, interrupt),
            (Err(why), _) => Err(Unbuilt::Failed(why)),
        };
        self.lfs_unbuilt(repo, listed).map(Some)
    }

    /// Whether any of `repos` uses LFS at all, so the builder's checkout runs git-lfs for its files whether or not its
    /// snapshot holds a pointer: for the main repository whose tree `trees` holds, a `.gitattributes` file of that
    /// listing names the LFS filter as it is on disk, which is what the snapshot sent ([`lfs::names_lfs_filter_among`]);
    /// for a sibling, or a main tree that could not be listed, as [`lfs::tracks_lfs_filter`] reads it. A listing git
    /// fails refuses the route `lfs`, naming the repository; a Ctrl+C ends the run.
    pub(super) fn lfs_filtered(&mut self, repos: &[Repo], trees: &[Option<Tree>]) -> Result<bool, End> {
        let (bounds, interrupt) = (self.git, self.call.interrupt);
        for (at, repo) in repos.iter().enumerate() {
            let root = Path::new(&repo.root);
            let uses = match trees.first().and_then(Option::as_ref) {
                Some(tree) if at == 0 => Ok(lfs::names_lfs_filter_among(root, &tree.attributes)),
                _ => lfs::tracks_lfs_filter(root, bounds, interrupt).map_err(lfs::unbuilt),
            };
            if self.lfs_unbuilt(repo, uses)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// What an LFS listing step of `repo` gave: the interrupt ends the run, and a failure refuses the route `lfs`,
    /// naming the repository ([`lfs::unlisted`]).
    fn lfs_unbuilt<T>(&mut self, repo: &Repo, result: Result<T, Unbuilt>) -> Result<T, End> {
        match result {
            Ok(value) => Ok(value),
            Err(Unbuilt::Interrupted) => Err(End::Interrupted),
            Err(Unbuilt::Failed(why)) => Err(lfs::refused(self, &lfs::unlisted(&repo.name, &why))),
        }
    }

    /// The repository whose root is `root` as the LFS listing asks git about it: a pair's as [`Attempt::bound_at`]
    /// gives it; the run's one repository bounded at its root's parent folder.
    pub(in crate::remote) fn lfs_bound<'b>(&'b self, root: &'b Path) -> Result<Bounded<'b>, String> {
        let alone = Bounded {
            root,
            ceiling: root.parent().unwrap_or(root),
            place: None,
        };
        Ok(self.bound_at(root)?.unwrap_or(alone))
    }

    /// The names of the files of the sibling `repo`'s `snapshot`, which its SDK check reads; its toolchain manifest is
    /// not read, as only the main repository's says what the run needs.
    fn sibling_tree(&mut self, repo: &Repo, snapshot: &Snapshot) -> Result<Option<Tree>, End> {
        self.go_on()?;
        let folder = PathBuf::from(&repo.root);
        let git = Git::find(&folder).map_err(End::Failed)?;
        let names = self.file_names(&folder, &git, &snapshot.commit, &repo.name)?;
        Ok(names.map(|names| Tree {
            git,
            folder,
            names,
            manifest: None,
            manifest_file: None,
            godot_pins: Vec::new(),
            godot_skips: Vec::new(),
            rust_pin: None,
            small: Small::default(),
            attributes: Vec::new(),
        }))
    }
}
