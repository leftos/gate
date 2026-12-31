//! What the run needs of the builder, compared with what the builder has.

use gate_state::{FallbackReason, MissingNeed};

use super::phases::repo_end;
use super::run_call::git_end;
use super::tree::Tree;
use super::{Attempt, Chosen, End, Prepared, Repo};
use crate::remote::git::GitError;
use crate::remote::parity;
use crate::remote::snapshot::Snapshot;
use crate::remote::toolchain::{self, GodotChoice, GodotRefusal, NoChosenGodot, Pin};

impl Attempt<'_, '_> {
    /// The toolchain parity check, made after the preflight and before the push, so a refusal costs no transfer, over
    /// the snapshot's `tree`, which `None` skips: the builder must have the SDK [`Attempt::sdk_needs`] reads and the
    /// tools the manifest declares, as [`toolchain::judge`] weighs what the `prepared` preflight said of them. The SDK
    /// step's own lines come first, its "cannot read this PC's SDK list" among them; then each manifest problem and
    /// tool not checked, in order; then a builder that lacks any of it says one mismatch line per need, the SDK's
    /// before the tools', and is refused `parity` once. A pair's repositories are each checked so, in order, a sibling
    /// for its own SDK alone, as its own `global.json` pins it, its lines naming it; the tools are the main one's, and
    /// git-lfs when the run sends LFS content (`lfs`).
    ///
    /// `Ok` with the version of the builder's Godot install the run uses ([`toolchain::godot_choice`]), `None` when none
    /// is chosen; a main repo pinning several Godot versions chooses none, and a call that runs a Godot console
    /// ([`Attempt::godot_command`]) then says why after the mismatch lines and is refused `parity`. A repo pinning no Godot
    /// version, or taking any, chooses none too, and such a run uses the newest install the builder listed
    /// ([`toolchain::no_chosen_godot`]), warning when the repo pins none, said before the run starts and only when the
    /// run is not refused; it stays here, refused `parity`, when the builder lists no install, did not list its
    /// installs, or the repo's pins could not be read. A pin no listed install meets is refused as the parity mismatch it
    /// is.
    ///
    /// The version `--godot` names is the one version the run requires, in place of all the repo's pins, judged even for
    /// a `tree` that is `None`, and the run says it uses it where the warning would be said
    /// ([`toolchain::named_godot_line`]).
    ///
    /// The Unreal Engine version is chosen beside it ([`toolchain::unreal_choice`]): the highest the builder listed that
    /// meets the main repo's manifest `unreal` pin, none for no pin or any version, and the Blender version the same way
    /// from its `blender` pin ([`toolchain::blender_choice`]); the manifest's `[env]` names are carried beside them
    /// ([`toolchain::engine_env`]).
    pub(super) fn parity(
        &mut self,
        repos: &[Repo],
        snapshots: &[Snapshot],
        trees: &[Option<Tree>],
        prepared: &Prepared,
        lfs: bool,
    ) -> Result<Chosen, End> {
        let main = trees.first().and_then(Option::as_ref);
        let manifest = main.and_then(|tree| tree.manifest.as_ref());
        let pins = main.map_or(&[][..], |tree| tree.godot_pins.as_slice());
        let required = toolchain::named_or_required(self.named_godot(), manifest, pins);
        let mut missing = self.any_lacking(repos, snapshots, trees, prepared, (required.as_deref(), lfs))?;
        let pins_read = main.is_some_and(Tree::godot_pins_read);
        let (godot, said) = match self.godot_used(required.as_deref(), pins_read, prepared) {
            Ok(used) => used,
            Err(refusal) => {
                self.say(refusal.line);
                parity::record(&mut missing, refusal.lacked);
                (None, None)
            }
        };
        if !missing.is_empty() {
            self.missing = missing;
            return Err(End::Refused(FallbackReason::Parity));
        }
        // Said here, on the run's `Ok` path alone, so a refused run is not told which version it would have used; still
        // before the push and the run start.
        if let Some(line) = said {
            self.say(line);
        }
        let unreal = toolchain::unreal_required(manifest);
        let blender = toolchain::blender_required(manifest);
        Ok(Chosen {
            godot,
            unreal: toolchain::unreal_choice(unreal.as_deref(), &prepared.tools),
            blender: toolchain::blender_choice(blender.as_deref(), &prepared.tools),
            engine_env: toolchain::engine_env(manifest),
        })
    }

    /// What the builder lacks of what the repositories of `repos` need, empty when it lacks nothing, as the journal records
    /// it ([`parity::record_needs`]), a sibling's entries naming it: each repository is checked in order against its snapshot
    /// and tree, one mismatch line said per need: its SDK ([`Attempt::repo_needs`]) and, for the main one, the tools and the
    /// `godot` versions the run requires, with git-lfs when `lfs` ([`Attempt::tool_needs`]).
    fn any_lacking(
        &mut self,
        repos: &[Repo],
        snapshots: &[Snapshot],
        trees: &[Option<Tree>],
        prepared: &Prepared,
        (godot, lfs): (Option<&[Pin]>, bool),
    ) -> Result<Vec<MissingNeed>, End> {
        let mut missing = Vec::new();
        for (at, ((repo, snapshot), tree)) in repos.iter().zip(snapshots).zip(trees).enumerate() {
            let mut needs = match tree {
                Some(tree) => self.repo_needs(at, repo, snapshot, tree, prepared)?,
                None => Vec::new(),
            };
            if at == 0 {
                needs.extend(self.tool_needs(tree.as_ref(), prepared, godot, lfs));
            }
            if needs.is_empty() {
                continue;
            }
            let sdks = prepared.sdks.as_deref().unwrap_or_default();
            for line in parity::lines(&repo.on_builder, &needs, self.call.host(), sdks) {
                self.say(line);
            }
            parity::record_needs(&mut missing, (at > 0).then_some(repo.on_builder.as_str()), &needs, sdks);
        }
        Ok(missing)
    }

    /// The builder's Godot install the run uses, `None` when none is chosen, and the line to say of it, if any, given
    /// the versions `required` ([`toolchain::named_or_required`]), whether the repo's pins were `pins_read` and what the
    /// `prepared` preflight listed; `Err` with why a Godot console run no version can be chosen for is refused.
    fn godot_used(&self, required: Option<&[Pin]>, pins_read: bool, prepared: &Prepared) -> Result<(Option<String>, Option<String>), GodotRefusal> {
        let host = self.call.host();
        let godot_command = self.godot_command();
        match toolchain::godot_choice(required, &prepared.tools) {
            GodotChoice::Version(version) => {
                let said = self.call.godot.map(|_| toolchain::named_godot_line(&version, host));
                Ok((Some(version), said))
            }
            GodotChoice::Several(list) if godot_command => Err(GodotRefusal::several(&list)),
            GodotChoice::Several(_) => Ok((None, None)),
            GodotChoice::None => match toolchain::no_chosen_godot(required, pins_read, godot_command, &prepared.tools, host) {
                NoChosenGodot::None => Ok((None, None)),
                NoChosenGodot::Newest { version, warning } => Ok((Some(version), warning)),
                NoChosenGodot::Refuse(refusal) => Err(refusal),
            },
        }
    }

    /// What the builder lacks for the repository `repo`, at `at` in the run's order, whose `snapshot` has the tree
    /// `tree`: its SDK, the SDK step's own lines said; the main one's tools are [`Attempt::tool_needs`]'. A sibling's git
    /// failure keeps the run here naming it.
    fn repo_needs(&mut self, at: usize, repo: &Repo, snapshot: &Snapshot, tree: &Tree, prepared: &Prepared) -> Result<Vec<parity::Need>, End> {
        self.go_on()?;
        let needs = self.sdk_needs(snapshot, tree, prepared.sdks.as_deref());
        needs.map_err(|end| repo_end(at, &repo.name, end))
    }

    /// What the builder lacks of the tools the main repository's tree `tree` declares and of the Godot versions `godot`
    /// the run requires ([`toolchain::named_or_required`]), those versions alone for a tree that could not be listed, as
    /// the `prepared` preflight said of them, each manifest problem, tool
    /// not checked and project file left unread said; with `lfs`, a snapshot holding LFS pointers or a repository whose
    /// tracked attributes name the LFS filter ([`Attempt::lfs_filtered`]), git-lfs at 3.1.3 or later, or the manifest's
    /// own minimum when higher, too ([`toolchain::judge_with_git_lfs`]). A rust the repo's own toolchain file pins above
    /// the builder's is weighed at that pin ([`toolchain::with_rust_pin`]).
    fn tool_needs(&mut self, tree: Option<&Tree>, prepared: &Prepared, godot: Option<&[Pin]>, lfs: bool) -> Vec<parity::Need> {
        let host = self.call.host();
        let Some(tree) = tree else {
            return toolchain::judge(None, godot, &prepared.sent, &prepared.tools, host).needs;
        };
        let file = tree.manifest_file.as_deref().unwrap_or(toolchain::MANIFEST_SAID);
        let manifest = tree.manifest.as_ref().map(|read| (read, file));
        let judge = if lfs { toolchain::judge_with_git_lfs } else { toolchain::judge };
        let mut tools = prepared.tools.clone();
        if let Some((_, rust)) = tools.iter_mut().find(|(name, _)| name == toolchain::RUST) {
            *rust = toolchain::with_rust_pin(rust.clone(), tree.rust_pin);
        }
        let judged = judge(manifest, godot, &prepared.sent, &tools, host);
        for line in judged.skips {
            self.say(line);
        }
        for line in &tree.godot_skips {
            self.say(line.clone());
        }
        judged.needs
    }

    /// The SDK needs of the snapshot whose `tree` the builder whose preflight listed the SDKs `sdks` lacks, as
    /// [`parity::need`] reads them from the snapshot's root `global.json`, whatever the letter case of its name, and,
    /// with no pin, this PC's newest SDK major. None when the builder listed no SDK line or the tree is no .NET tree.
    fn sdk_needs(&mut self, snapshot: &Snapshot, tree: &Tree, sdks: Option<&[String]>) -> Result<Vec<parity::Need>, End> {
        let Some(sdks) = sdks else {
            return Ok(Vec::new());
        };
        if !parity::is_dotnet_tree(tree.names.iter().map(String::as_str)) {
            return Ok(Vec::new());
        }
        // dotnet reads a root `global.json` whatever the letter case of its name, as Windows opens it.
        let global_json = tree.names.iter().find(|name| name.eq_ignore_ascii_case("global.json"));
        let pin = match global_json {
            Some(name) => match self.git_bytes_in(&tree.folder, &tree.git, &["show", &format!("{}:{name}", snapshot.commit)]) {
                Ok(bytes) => parity::pin_of(Some(&String::from_utf8_lossy(&bytes))),
                // A `global.json` past the cap could not be read whole, so it holds no readable pin.
                Err(GitError::OverCap(_)) => parity::Pin::unreadable(),
                Err(error) => return Err(git_end(error)),
            },
            None => parity::pin_of(None),
        };
        if pin.found && pin.version.is_none() {
            self.say(parity::NO_READABLE_PIN.to_owned());
        }
        let needs = parity::need(&pin, sdks, || self.local_major());
        // A Ctrl+C while this PC's SDK list was read ends the run here, as an interrupt, before the push.
        self.go_on()?;
        Ok(needs)
    }
}
