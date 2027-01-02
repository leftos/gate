//! A [`Facts`] of fixed answers that records every question asked, and small builders for the decision's inputs.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use gate_router::balance::{self, BuilderFigures};
use gate_router::desktop::DesktopDeclaration;
use gate_router::routing_file::{DeclaredFile, DeclaredLists, RoutingProblem};
use gate_router::windows::WindowsChange;
use gate_router::{
    Builder, CarriedSibling, Config, ConfigProblem, CrossTarget, Facts, FolderId, FolderSends, GitignoredInput, GodotAhead, Inputs, Nested,
    OtherTree, Pattern, Place, SiblingFolder, SiblingRoot, Slot, Target,
};

/// The worktree root the fixtures use.
pub const ROOT: &str = "X:/dev/yaat.wt/a";

/// The folder [`ROOT`] is in, where its siblings are.
pub const PARENT: &str = "X:/dev/yaat.wt";

/// The root of [`ROOT`]'s sibling `name`.
pub fn sibling_root(name: &str) -> String {
    format!("{PARENT}/{name}")
}

/// The place of a gate at `prefix` below [`ROOT`] in a worktree of `yaat`, its folder spelled as git spells the root.
pub fn place_at(prefix: &str) -> Place {
    Place {
        root: ROOT.to_owned(),
        prefix: prefix.to_owned(),
        checkout: "yaat".to_owned(),
        folder: format!("{ROOT}/{prefix}").trim_end_matches('/').to_owned(),
    }
}

/// The sibling `name` of [`ROOT`] as the decision hands it to the rewrite.
pub fn sibling(name: &str) -> SiblingRoot {
    SiblingRoot {
        name: name.to_owned(),
        root: sibling_root(name),
    }
}

/// The sibling `name` of [`ROOT`] as a routed run carries it, present with its [`fake_id`].
pub fn carried(name: &str) -> CarriedSibling {
    let root = sibling_root(name);
    CarriedSibling {
        name: name.to_owned(),
        id: fake_id(&root),
        root,
        repo: name.to_owned(),
        inputs: Vec::new(),
        inputs_file: None,
    }
}

/// The sha of [`ROOT`]'s worktree in the fixtures.
pub const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

/// A routing file listing the repo `yaat`, which may carry the siblings `b`, `c`, `yaat-server` and `A`.
pub fn config() -> Config {
    Config::parse(
        r#"{"host": "builder-1", "slots": 2,
            "repos": {"yaat": ["dotnet *", "cargo test*", "build.cmd*", "tool *", "./tool *", "* --x"], "empty": []},
            "outputs": {"other": ["out/**"]},
            "siblings": {"yaat": ["b", "c", "yaat-server", "A"]}}"#,
    )
    .expect("the fixture is usable")
}

pub fn words(list: &[&str]) -> Vec<String> {
    list.iter().map(|word| (*word).to_owned()).collect()
}

/// A heavy gate, not `--local`, under no parent, outside a git hook.
pub fn heavy(words: &[String]) -> Inputs<'_> {
    Inputs {
        slot: Slot::Heavy,
        parent: Nested::None,
        local: false,
        local_parent: None,
        git_hook: false,
        words,
        given: None,
        pin: None,
        os: None,
        desktop_hidden: false,
        builder_only: false,
    }
}

/// A light gate, not `--local`, under no parent, outside a git hook.
pub fn light(words: &[String]) -> Inputs<'_> {
    Inputs {
        slot: Slot::Light,
        ..heavy(words)
    }
}

/// What a tree's routing declaration gives: its lists, or its problem.
pub type RoutingFile = Result<DeclaredLists, String>;

#[expect(clippy::struct_excessive_bools, reason = "each bool is one fact a case sets, read by one method")]
pub struct FakeFacts {
    pub config: Result<Option<Config>, ConfigProblem>,
    pub place: Result<Option<Place>, String>,
    /// What the snapshot sends of the gate's folder.
    pub sends: Result<FolderSends, String>,
    pub head: Result<Option<String>, String>,
    pub files: Vec<String>,
    /// The files the snapshot carries, `/`-separated from the root; a folder above one is carried too.
    pub snapshot: Vec<String>,
    pub devices: Vec<(char, String)>,
    /// What `.gate/siblings.toml` gives.
    pub siblings: Result<Vec<String>, String>,
    /// The roots that hold a git worktree, each present with its [`fake_id`].
    pub present: Vec<String>,
    /// What the folder check gives for these roots, in place of what [`FakeFacts::present`] says.
    pub folders: Vec<(String, Result<SiblingFolder, String>)>,
    /// The worktree root's folder id.
    pub root_id: Result<FolderId, String>,
    pub asked: RefCell<Vec<String>>,
    /// How many times the siblings file was read, kept apart from [`FakeFacts::asked`].
    pub siblings_read: Cell<u32>,
    /// What `.gate/desktop.toml` gives.
    pub desktop: Result<DesktopDeclaration, String>,
    /// How many times the desktop file was read, kept apart from [`FakeFacts::asked`].
    pub desktop_read: Cell<u32>,
    /// What `.gate/local.toml` gives.
    pub local: Result<Vec<Pattern>, String>,
    /// How many times the local file was read, kept apart from [`FakeFacts::asked`].
    pub local_read: Cell<u32>,
    /// What `.gate/routing.toml` of the tree at each of these roots gives; every other tree has none.
    pub routing_files: Vec<(String, RoutingFile)>,
    /// Each root whose routing declaration was read, in order, kept apart from [`FakeFacts::asked`].
    pub routing_read: RefCell<Vec<String>>,
    /// Each root whose routing declaration a settled target took settings from, in order.
    pub routing_taken: RefCell<Vec<String>>,
    /// Each root asked whether a git worktree is there, in order, kept apart from [`FakeFacts::asked`].
    pub presence_asked: RefCell<Vec<String>>,
    /// The folders that hold a `.git`: the nearest of them a path lies in is its worktree.
    pub trees: Vec<PathBuf>,
    /// Each path asked which worktree it lies in, in order, kept apart from [`FakeFacts::asked`].
    pub trees_asked: RefCell<Vec<PathBuf>>,
    /// The main checkout's folder name of each of these trees; any other has none that can be read.
    pub checkouts: Vec<(PathBuf, String)>,
    /// What the folder id check gives for these folders as written, in place of the rule [`FakeFacts::root_id`] says.
    pub ids: Vec<(String, Result<FolderId, String>)>,
    /// The builder's root the work folders lie under, `None` when it cannot be told: then no box tree is given.
    pub builder_root: Option<String>,
    /// The box trees and PC roots given as they stand, in place of the layout under [`FakeFacts::builder_root`].
    pub given_trees: Option<Vec<(String, String)>>,
    /// Whether a `dotnet test`'s test projects are Windows-only.
    pub windows_only: bool,
    /// How many times that was asked, kept apart from [`FakeFacts::asked`].
    pub windows_only_asked: Cell<u32>,
    /// What a routed build or test that gets a cross build builds: one project unless a case says otherwise.
    pub cross_target: CrossTarget,
    /// The target each time that was asked, in order, kept apart from [`FakeFacts::asked`].
    pub cross_targets_asked: RefCell<Vec<Option<String>>>,
    /// What the change is to `.gate/windows.toml`'s paths.
    pub windows_change: WindowsChange,
    /// How many times that was asked, kept apart from [`FakeFacts::asked`].
    pub windows_change_asked: Cell<u32>,
    /// The names of the present siblings and of the absent ones each time that was asked, in order.
    pub windows_change_named: RefCell<Vec<(Vec<String>, Vec<String>)>>,
    /// Whether the one tested project's reference closure is clear of `.gate/windows.toml`'s paths; `false` unless a
    /// case says otherwise.
    pub tested_closure_clear: bool,
    /// How many times that was asked, kept apart from [`FakeFacts::asked`].
    pub tested_closure_asked: Cell<u32>,
    /// The paths, `/`-separated from the root, that name a gitignored project input the snapshot leaves out, each with
    /// the files that carry it.
    pub gitignored: Vec<GitignoredInput>,
    /// The same for a sibling's tree: each `(root, input)`, its paths `/`-separated from that sibling's root.
    pub sibling_gitignored: Vec<(String, GitignoredInput)>,
    /// Each gitignored-inputs question, its paths then `|` and the input globs, kept apart from [`FakeFacts::asked`]; a
    /// question of a sibling's tree starts with that sibling's root and `: `.
    pub gitignored_asked: RefCell<Vec<String>>,
    /// Each gitignored-inputs question's `named` paths, joined by spaces, kept apart from [`FakeFacts::gitignored_asked`].
    pub named_asked: RefCell<Vec<String>>,
    /// The entry of the built-here record that says the last build of the command's project ran here.
    pub built_here: Option<String>,
    /// How many times that was asked, kept apart from [`FakeFacts::asked`].
    pub built_here_asked: Cell<u32>,
    /// Why the PC's Debug build of any Godot project is the newer one; `None` unless a case says otherwise.
    pub godot_built_here: Option<GodotAhead>,
    /// Each project folder that was asked of, in order, kept apart from [`FakeFacts::asked`].
    pub godot_built_here_asked: RefCell<Vec<String>>,
    /// The project files every folder holds, by name.
    pub project_files: Vec<String>,
    /// Whether a build file names a `Configuration` property, which counts only for a command that sets none.
    pub sets_configuration: bool,
    /// The figures of these builders, by alias; every other builder gets [`balance::ALIKE`]. With none named, the facts
    /// read no figures, so file order decides and no pick is balanced.
    pub figures: Vec<(String, BuilderFigures)>,
    /// How many times the builders' figures were asked, kept apart from [`FakeFacts::asked`].
    pub figures_asked: Cell<usize>,
    /// The wait the line of full builders is said to have, in seconds; 0 unless a case sets it.
    pub line_wait: f64,
    /// Each ask of that wait: the builders it was asked of and the run's duration, kept apart from [`FakeFacts::asked`].
    pub line_wait_asked: RefCell<Vec<(Vec<String>, Option<f64>)>>,
    /// The command's learned local p50 as proof needs it; `None`, no proof, unless a case sets it.
    pub local_p50: Option<f64>,
    /// How many times the local p50 was asked, kept apart from [`FakeFacts::asked`].
    pub local_p50_asked: Cell<usize>,
    /// Whether the commit's stage may route, as the gate's judge would say; `false` unless a case says otherwise.
    pub commit_stage: bool,
    /// What the decision last told of the words its patterns were asked about, and whether one matched.
    pub matched_against: RefCell<Option<(String, bool)>>,
}

impl FakeFacts {
    /// A gate at the root of a worktree of `yaat`, with the routing file [`config`], whose folder holds files and no
    /// file named like a command, at the sha [`HEAD`].
    pub fn at_root() -> Self {
        Self::at("")
    }

    /// A gate at `prefix` below the root.
    pub fn at(prefix: &str) -> Self {
        Self {
            config: Ok(Some(config())),
            place: Ok(Some(place_at(prefix))),
            sends: Ok(FolderSends::Files),
            head: Ok(Some(HEAD.to_owned())),
            files: Vec::new(),
            snapshot: Vec::new(),
            devices: Vec::new(),
            siblings: Ok(Vec::new()),
            present: Vec::new(),
            folders: Vec::new(),
            root_id: Ok(fake_id(ROOT)),
            asked: RefCell::new(Vec::new()),
            siblings_read: Cell::new(0),
            desktop: Ok(DesktopDeclaration::default()),
            desktop_read: Cell::new(0),
            local: Ok(Vec::new()),
            local_read: Cell::new(0),
            routing_files: Vec::new(),
            routing_read: RefCell::new(Vec::new()),
            routing_taken: RefCell::new(Vec::new()),
            presence_asked: RefCell::new(Vec::new()),
            trees: Vec::new(),
            trees_asked: RefCell::new(Vec::new()),
            checkouts: Vec::new(),
            ids: Vec::new(),
            builder_root: None,
            given_trees: None,
            windows_only: false,
            windows_only_asked: Cell::new(0),
            cross_target: CrossTarget::OneProject,
            cross_targets_asked: RefCell::new(Vec::new()),
            windows_change: WindowsChange::Untouched,
            windows_change_asked: Cell::new(0),
            windows_change_named: RefCell::new(Vec::new()),
            tested_closure_clear: false,
            tested_closure_asked: Cell::new(0),
            gitignored: Vec::new(),
            sibling_gitignored: Vec::new(),
            gitignored_asked: RefCell::new(Vec::new()),
            named_asked: RefCell::new(Vec::new()),
            built_here: None,
            built_here_asked: Cell::new(0),
            godot_built_here: None,
            godot_built_here_asked: RefCell::new(Vec::new()),
            project_files: Vec::new(),
            sets_configuration: false,
            figures: Vec::new(),
            figures_asked: Cell::new(0),
            line_wait: 0.0,
            line_wait_asked: RefCell::new(Vec::new()),
            local_p50: None,
            local_p50_asked: Cell::new(0),
            commit_stage: false,
            matched_against: RefCell::new(None),
        }
    }

    /// A gate at `prefix` below the root declaring `names` as siblings, the ones in `present` beside the root.
    pub fn with_siblings(prefix: &str, names: &[&str], present: &[&str]) -> Self {
        Self {
            siblings: Ok(words(names)),
            present: present.iter().map(|name| sibling_root(name)).collect(),
            ..Self::at(prefix)
        }
    }

    /// A gate at the root with the routing file `config`.
    pub fn with_config(config: Config) -> Self {
        Self {
            config: Ok(Some(config)),
            ..Self::at_root()
        }
    }

    /// These facts with the builder `alias` given `figures`.
    pub fn with_figures(mut self, alias: &str, figures: BuilderFigures) -> Self {
        self.figures.push((alias.to_owned(), figures));
        self
    }

    pub fn asked(&self) -> Vec<String> {
        self.asked.borrow().clone()
    }

    /// Fails the case when the routing file does not let the file of the tree at `root`, a worktree of `repo`, be read:
    /// for another tree's, when it consents to neither inputs nor a kind that governs the decision; for the worktree's own, when it
    /// consents to no kind.
    fn assert_routing_consent(&self, root: &str, repo: &str) {
        let config = self.config.as_ref().expect("the routing file is usable").as_ref().expect("there is one");
        let kinds = config.repo_kinds(repo).expect("the consent is usable");
        let governs = kinds.patterns || kinds.require_siblings;
        let consented = if root == ROOT { kinds.any() } else { kinds.inputs || governs };
        assert!(consented, "{repo}'s file is read without its consent");
    }

    fn ask(&self, question: String) {
        self.asked.borrow_mut().push(question);
    }
}

impl Facts for FakeFacts {
    fn commit_stage(&self, _config: &Config, _inputs: &Inputs<'_>) -> bool {
        self.commit_stage
    }

    fn stage_kept_here(&self, _why: &str) {}

    fn matched_against(&self, sent: &str, matched: bool, _own_list: bool) {
        self.matched_against.replace(Some((sent.to_owned(), matched)));
    }

    fn config(&self) -> Result<Option<Config>, ConfigProblem> {
        self.ask("config".to_owned());
        self.config.clone()
    }

    fn place(&self) -> Result<Option<Place>, String> {
        self.ask("place".to_owned());
        self.place.clone()
    }

    fn folder_sends(&self, place: &Place) -> Result<FolderSends, String> {
        self.ask(format!("folder_sends {}", place.prefix));
        self.sends.clone()
    }

    fn head_sha(&self, _place: &Place) -> Result<Option<String>, String> {
        self.ask("head_sha".to_owned());
        self.head.clone()
    }

    /// No build file moves the output; one sets the configuration when [`FakeFacts::sets_configuration`] says so.
    fn moves_build_output(&self, _place: &Place, _folder: &str, _file: Option<&str>, default_configuration: bool) -> bool {
        self.ask("moves_build_output".to_owned());
        default_configuration && self.sets_configuration
    }

    /// What [`FakeFacts::project_files`] says, of any folder.
    fn project_files(&self, _place: &Place, folder: &str) -> Vec<String> {
        self.ask(format!("project_files {folder}"));
        self.project_files.clone()
    }

    /// What [`FakeFacts::built_here`] says.
    fn built_here(&self, _root: &str, _words: &[String]) -> Option<String> {
        self.built_here_asked.set(self.built_here_asked.get() + 1);
        self.built_here.clone()
    }

    /// What [`FakeFacts::godot_built_here`] says.
    fn godot_built_here(&self, _place: &Place, folder: &str) -> Option<GodotAhead> {
        self.godot_built_here_asked.borrow_mut().push(folder.to_owned());
        self.godot_built_here.clone()
    }

    /// What [`FakeFacts::windows_only`] says.
    fn windows_only_tests(&self, _place: &Place, _words: &[String]) -> bool {
        self.windows_only_asked.set(self.windows_only_asked.get() + 1);
        self.windows_only
    }

    /// What [`FakeFacts::cross_target`] says.
    fn cross_target(&self, _place: &Place, target: Option<&str>) -> CrossTarget {
        self.cross_targets_asked.borrow_mut().push(target.map(str::to_owned));
        self.cross_target.clone()
    }

    /// What [`FakeFacts::windows_change`] says.
    fn windows_change(&self, _place: &Place, siblings: &[SiblingRoot], absent: &[String], _siblings_problem: Option<&str>) -> WindowsChange {
        self.windows_change_asked.set(self.windows_change_asked.get() + 1);
        let present = siblings.iter().map(|sibling| sibling.name.clone()).collect();
        self.windows_change_named.borrow_mut().push((present, absent.to_vec()));
        self.windows_change.clone()
    }

    /// What [`FakeFacts::tested_closure_clear`] says.
    fn tested_closure_clear(&self, _place: &Place, _words: &[String], _siblings: &[SiblingRoot], _absent: &[String]) -> bool {
        self.tested_closure_asked.set(self.tested_closure_asked.get() + 1);
        self.tested_closure_clear
    }

    /// The box's layout under [`FakeFacts::builder_root`]: the work folder `{root}\work\{key}` itself with no sibling,
    /// else `{work}\{leaf}` and `{work}\{name}` for each sibling; each PC root with `\` separators, as the gate spells it.
    fn box_trees(&self, target: &Target) -> Vec<(String, String)> {
        if let Some(given) = &self.given_trees {
            return given.clone();
        }
        let Some(root) = &self.builder_root else {
            return Vec::new();
        };
        let work = format!(r"{root}\work\{}", target.key);
        let spelled = |root: &str| root.replace('/', "\\");
        if target.siblings.is_empty() {
            return vec![(work, spelled(&target.place.root))];
        }
        std::iter::once((format!(r"{work}\{}", target.leaf), spelled(&target.place.root)))
            .chain(
                target
                    .siblings
                    .iter()
                    .map(|sibling| (format!(r"{work}\{}", sibling.name), spelled(&sibling.root))),
            )
            .collect()
    }

    fn file_in_folder(&self, name: &str) -> bool {
        self.ask(format!("file_in_folder {name}"));
        self.files.iter().any(|file| file == name)
    }

    /// Each path that is a file of [`FakeFacts::snapshot`] or a folder above one.
    fn snapshot_carries(&self, _place: &Place, paths: &[String]) -> Vec<String> {
        self.ask(format!("snapshot_carries {}", paths.join(" ")));
        let carried = |path: &str| {
            self.snapshot
                .iter()
                .any(|file| file == path || file.strip_prefix(path).is_some_and(|rest| rest.starts_with('/')))
        };
        paths.iter().filter(|path| carried(path)).cloned().collect()
    }

    /// Each input of [`FakeFacts::gitignored`] whose path was asked, in the order asked; of a sibling's tree, each of
    /// [`FakeFacts::sibling_gitignored`] for its root.
    fn gitignored_inputs(&self, root: &str, paths: &[String], named: &[String], inputs: &[String], _others: &[OtherTree]) -> Vec<GitignoredInput> {
        let tree = if root == ROOT { String::new() } else { format!("{root}: ") };
        self.gitignored_asked
            .borrow_mut()
            .push(format!("{tree}{} | {}", paths.join(" "), inputs.join(" ")));
        self.named_asked.borrow_mut().push(format!("{tree}{}", named.join(" ")));
        let known: Vec<&GitignoredInput> = if root == ROOT {
            self.gitignored.iter().collect()
        } else {
            self.sibling_gitignored
                .iter()
                .filter(|(known, _)| *known == root)
                .map(|(_, input)| input)
                .collect()
        };
        paths
            .iter()
            .filter_map(|path| known.iter().find(|input| input.path == *path).map(|input| (*input).clone()))
            .collect()
    }

    fn subst_target(&self, letter: char) -> Option<String> {
        self.ask(format!("subst_target {letter}"));
        self.devices
            .iter()
            .find(|(device, _)| *device == letter)
            .map(|(_, target)| target.clone())
    }

    fn siblings(&self, _place: &Place) -> Result<Vec<String>, String> {
        self.siblings_read.set(self.siblings_read.get() + 1);
        self.siblings.clone()
    }

    fn desktop(&self, _place: &Place) -> Result<DesktopDeclaration, String> {
        self.desktop_read.set(self.desktop_read.get() + 1);
        self.desktop.clone()
    }

    fn local(&self, _place: &Place) -> Result<Vec<Pattern>, String> {
        self.local_read.set(self.local_read.get() + 1);
        self.local.clone()
    }

    /// What [`FakeFacts::routing_files`] says of the tree, named by its full path for a sibling's; fails the case when the
    /// routing file does not let the tree's own file be read.
    fn declared_lists(&self, root: &str, repo: &str) -> Result<DeclaredFile, RoutingProblem> {
        self.assert_routing_consent(root, repo);
        self.routing_read.borrow_mut().push(root.to_owned());
        let found = self.routing_files.iter().find(|(known, _)| known == root);
        let below = if root == ROOT { String::new() } else { format!("{root}/") };
        let file = format!("{below}.gate/routing.toml");
        match found.map_or_else(|| Ok(DeclaredLists::default()), |(_, read)| read.clone()) {
            Ok(lists) => Ok(DeclaredFile {
                file,
                lists,
                source: Vec::new(),
            }),
            Err(problem) => Err(RoutingProblem { file, problem }),
        }
    }

    fn declared_taken(&self, root: &str, _repo: &str, _file: &DeclaredFile) {
        self.routing_taken.borrow_mut().push(root.to_owned());
    }

    fn declaration_said(&self, _place: &Place, name: &str) -> String {
        format!(".gate/{name}")
    }

    fn sibling_folder(&self, root: &str) -> Result<SiblingFolder, String> {
        self.presence_asked.borrow_mut().push(root.to_owned());
        if let Some((_, folder)) = self.folders.iter().find(|(folder_root, _)| folder_root == root) {
            return folder.clone();
        }
        Ok(if self.present.iter().any(|present| present == root) {
            SiblingFolder::Present(fake_id(root))
        } else {
            SiblingFolder::Missing
        })
    }

    /// The folder's id as [`FakeFacts::ids`] scripts it; else, for the place's root in any spelling of its separators
    /// and trailing ones, [`FakeFacts::root_id`]; else the [`fake_id`] of the folder with `/` separators, as a carried
    /// sibling's.
    fn root_id(&self, root: &str) -> Result<FolderId, String> {
        if let Some((_, id)) = self.ids.iter().find(|(folder, _)| folder == root) {
            return id.clone();
        }
        let folded = |path: &str| path.replace('\\', "/").trim_end_matches('/').to_owned();
        let place_root = self.place.as_ref().ok().and_then(Option::as_ref).map(|place| folded(&place.root));
        if place_root.as_deref() == Some(folded(root).as_str()) {
            return self.root_id.clone();
        }
        Ok(fake_id(&folded(root)))
    }

    /// The scripted tree of [`FakeFacts::trees`], as written, that is the nearest folder `path` lies in.
    fn worktree_of(&self, path: &Path) -> Option<PathBuf> {
        self.trees_asked.borrow_mut().push(path.to_path_buf());
        path.ancestors()
            .find_map(|folder| self.trees.iter().find(|tree| tree.as_path() == folder))
            .cloned()
    }

    fn checkout_of(&self, tree: &Path) -> Option<String> {
        self.checkouts
            .iter()
            .find(|(folder, _)| folder == tree)
            .map(|(_, checkout)| checkout.clone())
    }

    /// What [`FakeFacts::figures`] says of each builder, [`balance::ALIKE`] for one it does not name; `None`, no figures
    /// read, when it names none.
    fn builder_figures(&self, _place: &Place, _words: &[String], builders: &[&Builder]) -> Option<Vec<BuilderFigures>> {
        self.figures_asked.set(self.figures_asked.get() + 1);
        if self.figures.is_empty() {
            return None;
        }
        let figures = builders
            .iter()
            .map(|builder| {
                self.figures
                    .iter()
                    .find(|(alias, _)| *alias == builder.alias)
                    .map_or(balance::ALIKE, |(_, figures)| *figures)
            })
            .collect();
        Some(figures)
    }

    fn local_p50(&self, _place: &Place, _words: &[String]) -> Option<f64> {
        self.local_p50_asked.set(self.local_p50_asked.get() + 1);
        self.local_p50
    }

    fn line_wait(&self, builders: &[&Builder], duration: Option<f64>) -> f64 {
        let aliases = builders.iter().map(|builder| builder.alias.clone()).collect();
        self.line_wait_asked.borrow_mut().push((aliases, duration));
        self.line_wait
    }
}

/// A folder id of the folder at `root` that differs from every other root's: its text's bytes, the last 16 of them.
pub fn fake_id(root: &str) -> FolderId {
    let mut file = [0; 16];
    for (slot, byte) in file.iter_mut().rev().zip(root.bytes().rev()) {
        *slot = byte;
    }
    FolderId { volume: 7, file }
}
