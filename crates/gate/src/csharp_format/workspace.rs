//! Which folder each file word of `gate csharp format` is formatted in. `dotnet format` matches `--include` only against
//! paths relative to its current folder, and a word that matches nothing ends 0 with nothing printed, which the clean
//! check would read as clean. Each word is therefore placed in a folder and written relative to it before any program
//! starts, and each folder's files are formatted with that folder current. Where the one project or solution
//! `dotnet format` would open there does not cover a file, or there is none or several, the file's own projects are
//! named, one run for each.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{Tools, csprojs};
use crate::answer::FAILED_STATUS;
use crate::console::Console;
use crate::dotnet_projects::{members, read_text};
use crate::remote::git::GIT_LOCATION;
use crate::remote::inputs::relative;

/// One run: a folder, the project named for it, and the files formatted there.
struct Workspace {
    folder: PathBuf,
    /// The folder's canonical path, which tells two spellings of one folder apart from two folders.
    canonical: PathBuf,
    /// The project `dotnet format` is given, relative to the folder; `None` when it finds its own.
    project: Option<OsString>,
    /// Whether the folder's checkout is another than the one of the folder the gate started in.
    other_checkout: bool,
    /// The files' words, relative to the folder and `/`-separated, in the order they were given.
    files: Vec<OsString>,
}

/// Where one file is formatted, and the word it is handed on as.
struct Placed {
    folder: PathBuf,
    canonical: PathBuf,
    other_checkout: bool,
    file: OsString,
    /// One run for each of these project words, `None` leaving the project to `dotnet format`.
    projects: Vec<Option<OsString>>,
}

/// A checkout's root: as it was spelled, and its canonical path.
struct Checkout {
    root: PathBuf,
    canonical: PathBuf,
}

/// Places every one of `files`, then hands each run's files and project word to `run` with its folder current, in the
/// order the runs were first given, ending with the first status that is not 0. A run that ends 0 says how many files
/// it took. `run` is also told whether the folder is in another checkout than the one the gate started in.
pub(super) fn each(files: &[OsString], console: &mut Console, mut run: impl FnMut(&[OsString], Option<&OsStr>, bool, &mut Console) -> u32) -> u32 {
    if files.is_empty() {
        return 0;
    }
    let start = match std::env::current_dir() {
        Ok(start) => start,
        Err(error) => {
            console.err(&format!("gate: csharp format: cannot read the current folder: {error}"));
            return u32::from(FAILED_STATUS);
        }
    };
    let workspaces = match workspaces(files, &start, console) {
        Ok(workspaces) => workspaces,
        Err(status) => return status,
    };
    let mut at = fs::canonicalize(&start).ok();
    for workspace in &workspaces {
        if at.as_ref() != Some(&workspace.canonical) {
            console.err(&format!("gate: csharp format: in {}", workspace.folder.display()));
        }
        if let Err(error) = std::env::set_current_dir(&workspace.folder) {
            console.err(&format!("gate: csharp format: cannot enter {}: {error}", workspace.folder.display()));
            return u32::from(FAILED_STATUS);
        }
        at = Some(workspace.canonical.clone());
        let status = run(&workspace.files, workspace.project.as_deref(), workspace.other_checkout, console);
        if status != 0 {
            return status;
        }
    }
    console.err(&format!(
        "gate: csharp format: {} file(s) went through dotnet format style, which does not run CSharpier",
        files.len()
    ));
    0
}

/// The runs `files` are formatted in, as seen from the `current` folder, in the order their first file was given. Every
/// file that cannot be placed gets its line, and any such file fails the call.
fn workspaces(files: &[OsString], current: &Path, console: &mut Console) -> Result<Vec<Workspace>, u32> {
    let mut workspaces: Vec<Workspace> = Vec::new();
    let mut failed = false;
    for word in files {
        match place(word, current) {
            Ok(placed) => add(&mut workspaces, placed),
            Err(line) => {
                console.err(&line);
                failed = true;
            }
        }
    }
    if failed {
        return Err(u32::from(FAILED_STATUS));
    }
    Ok(workspaces)
}

/// Adds the placed file to the run of its folder and each of its project words.
fn add(workspaces: &mut Vec<Workspace>, placed: Placed) {
    for project in placed.projects {
        let found = workspaces
            .iter_mut()
            .find(|workspace| workspace.canonical == placed.canonical && workspace.project == project);
        match found {
            Some(workspace) => workspace.files.push(placed.file.clone()),
            None => workspaces.push(Workspace {
                folder: placed.folder.clone(),
                canonical: placed.canonical.clone(),
                project,
                other_checkout: placed.other_checkout,
                files: vec![placed.file.clone()],
            }),
        }
    }
}

/// Where `word` is formatted, seen from the `current` folder; else the line that says why it is nowhere.
fn place(word: &OsStr, current: &Path) -> Result<Placed, String> {
    if word.is_empty() {
        return Err("gate: csharp format: an empty file name".to_owned());
    }
    let shown = Path::new(word).display();
    let unreadable = |error: io::Error| format!("gate: csharp format: cannot read {shown}: {error}");
    let full = std::path::absolute(current.join(word)).map_err(unreadable)?;
    match fs::metadata(&full) {
        Ok(metadata) if metadata.is_dir() => return Err(format!("gate: csharp format: {shown} is a folder; name its files")),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(format!("gate: csharp format: no such file: {shown}")),
        Err(error) => return Err(unreadable(error)),
    }
    let its = full.parent().map(checkout).transpose().map_err(unreadable)?.flatten();
    let ours = checkout(current).map_err(unreadable)?;
    let stays = match self::below(current, &full) {
        Some(within) => its.is_none() || holds_target(current, &within).map_err(unreadable)?,
        None => false,
    };
    let its_canonical = its.as_ref().map(|checkout| &checkout.canonical);
    let other_checkout = its_canonical != ours.as_ref().map(|checkout| &checkout.canonical);
    let folder = folder_for(Path::new(word), current, stays, its, ours.as_ref())?;
    let canonical = fs::canonicalize(&folder).map_err(unreadable)?;
    let Some(file) = self::below(&folder, &full) else {
        return Err(format!(
            "gate: csharp format: cannot read {shown}: it resolves outside {}",
            folder.display()
        ));
    };
    let projects = projects_of(&folder, &file).map_err(unreadable)?;
    Ok(Placed {
        folder,
        canonical,
        other_checkout,
        file: OsString::from(file),
        projects,
    })
}

/// Whether the `current` folder gives `dotnet format` something for the file `within` it: a file it would open, or a
/// project folder on the walk from the file up to it.
fn holds_target(current: &Path, within: &str) -> io::Result<bool> {
    Ok(!openable(current)?.is_empty() || !nearest_projects(current, within)?.is_empty())
}

/// The project words the file `file`, relative to `folder`, goes with. It goes with no word, which leaves the choice to
/// `dotnet format`, when it has no project or the folder holds one file that would be opened, and with each project of its
/// nearest project folder, sorted, unless that one file covers them ([`covers`]). Both when it covers them not all: what
/// is opened may still load the file, by a link or a project reference, and a file loaded by neither is passed in silence.
fn projects_of(folder: &Path, file: &str) -> io::Result<Vec<Option<OsString>>> {
    let opened = openable(folder)?;
    let nearest = nearest_projects(folder, file)?;
    let named = nearest.iter().map(|word| Some(OsString::from(word)));
    Ok(match opened.as_slice() {
        _ if nearest.is_empty() => vec![None],
        [one] if covers(one, folder, &nearest) => vec![None],
        [_] => std::iter::once(None).chain(named).collect(),
        _ => named.collect(),
    })
}

/// The files in `folder` that `dotnet format` would open: the solutions, filters included, and the project files.
fn openable(folder: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        let extension = path.extension().map(|extension| extension.to_string_lossy().to_ascii_lowercase());
        let opens = extension.is_some_and(|known| matches!(known.as_str(), "sln" | "slnf" | "slnx") || known.ends_with("proj") && known != "xproj");
        if opens && path.is_file() {
            found.push(path);
        }
    }
    Ok(found)
}

/// The projects of the nearest folder holding one, from `file`'s own folder up to `folder`, as words relative to
/// `folder`, sorted; none when no folder on that walk holds one.
fn nearest_projects(folder: &Path, file: &str) -> io::Result<Vec<String>> {
    let mut within = file;
    loop {
        within = within.rsplit_once('/').map_or("", |(above, _)| above);
        let mut words = Vec::new();
        for project in csprojs(&folder.join(within))? {
            let name = project.file_name().unwrap_or_default().to_string_lossy();
            words.push(if within.is_empty() {
                name.into_owned()
            } else {
                format!("{within}/{name}")
            });
        }
        if !words.is_empty() || within.is_empty() {
            words.sort();
            return Ok(words);
        }
    }
}

/// Whether opening `opened`, a project or solution file, loads every one of the `projects` of `folder`: a project file that
/// is the only one of them, or a solution or filter that lists them. A solution that cannot be read or listed covers none.
fn covers(opened: &Path, folder: &Path, projects: &[String]) -> bool {
    let solution = opened
        .extension()
        .is_some_and(|extension| ["sln", "slnx", "slnf"].iter().any(|known| extension.eq_ignore_ascii_case(known)));
    let loaded = if solution {
        // A member may lie outside the checkout, so the listing is kept only within the drive.
        let drive = opened.ancestors().last().unwrap_or(opened);
        match read_text(opened).and_then(|text| members(drive, opened, &text)) {
            Ok(listing) => listing,
            Err(_) => return false,
        }
    } else {
        vec![opened.to_path_buf()]
    };
    let loaded: Vec<PathBuf> = loaded.iter().filter_map(|member| fs::canonicalize(member).ok()).collect();
    projects
        .iter()
        .all(|project| fs::canonicalize(folder.join(project)).is_ok_and(|project| loaded.contains(&project)))
}

/// A `Tools` that names `project`, when there is one, right after `style` in every `dotnet format` it runs.
pub(super) struct Targeted<'a, T: Tools> {
    pub(super) tools: &'a mut T,
    pub(super) project: Option<&'a OsStr>,
}

impl<T: Tools> Targeted<'_, T> {
    /// `words` with the project named.
    fn named(&self, words: &[OsString]) -> Vec<OsString> {
        let mut named = words.to_vec();
        if let Some(project) = self.project.filter(|_| words.first().is_some_and(|word| word == "format")) {
            named.insert(2.min(named.len()), project.to_os_string());
        }
        named
    }
}

impl<T: Tools> Tools for Targeted<'_, T> {
    fn run(&mut self, program: &str, words: &[OsString]) -> io::Result<u32> {
        let words = self.named(words);
        self.tools.run(program, &words)
    }

    fn check(&mut self, program: &str, words: &[OsString]) -> io::Result<u32> {
        let words = self.named(words);
        self.tools.check(program, &words)
    }

    fn silent(&mut self, program: &str, words: &[OsString]) -> io::Result<bool> {
        let words = self.named(words);
        self.tools.silent(program, &words)
    }
}

/// The file `path` as a `/`-separated path below `folder`: as it is spelled, compared a component at a time without
/// regard to ASCII letter case, so a junction or a folder link keeps the path its projects and git know; else as the
/// system resolves the two ([`relative`]). `None` when it is below neither way.
fn below(folder: &Path, path: &Path) -> Option<String> {
    spelled_below(folder, path).or_else(|| relative(folder, path))
}

/// The rest of `path` below `folder`, both made absolute and compared as they are spelled.
fn spelled_below(folder: &Path, path: &Path) -> Option<String> {
    let folder = std::path::absolute(folder).ok()?;
    let path = std::path::absolute(path).ok()?;
    let mut rest = path.components();
    for part in folder.components() {
        if !rest.next()?.as_os_str().eq_ignore_ascii_case(part.as_os_str()) {
            return None;
        }
    }
    let parts: Vec<_> = rest.map(|part| part.as_os_str().to_string_lossy()).collect();
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Removes the variables that point git at a repository or its index from `command`: a hook exports them for its own
/// checkout, and a program run in another one would write into the hook's index.
pub(super) fn leave_hooks_repository(command: &mut Command) {
    for name in GIT_LOCATION {
        command.env_remove(name);
    }
}

/// The nearest folder at or above `from` holding an entry named `.git`, a folder or a linked worktree's file.
fn checkout(from: &Path) -> io::Result<Option<Checkout>> {
    for folder in from.ancestors() {
        match fs::symlink_metadata(folder.join(".git")) {
            Ok(_) => {
                return Ok(Some(Checkout {
                    root: folder.to_path_buf(),
                    canonical: fs::canonicalize(folder)?,
                }));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

/// The folder of the file `word`, whose checkout is `its`, seen from the `current` folder whose checkout is `ours`: the
/// current folder for a file `below` it in the same checkout, else the file's checkout's root, else the line that says
/// nothing would format it.
fn folder_for(word: &Path, current: &Path, below: bool, its: Option<Checkout>, ours: Option<&Checkout>) -> Result<PathBuf, String> {
    let same = its.as_ref().map(|checkout| &checkout.canonical) == ours.map(|checkout| &checkout.canonical);
    if below && same {
        return Ok(current.to_path_buf());
    }
    its.map(|checkout| checkout.root).ok_or_else(|| {
        format!(
            "gate: csharp format: {} is in no git checkout and not below the current folder; nothing would format it",
            word.display()
        )
    })
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test whose folder or file is missing must fail loudly")]
mod tests {
    use std::ffi::{OsStr, OsString};
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};

    use super::super::{Tools, format_with};
    use super::{folder_for, workspaces};
    use crate::console::Console;
    use crate::test_support::{junction, temp_dir};

    /// An empty folder for `test`, without what an earlier run left in it.
    fn folder(test: &str) -> PathBuf {
        let folder = temp_dir().join(test);
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).expect("the test's folder can be made");
        folder
    }

    /// A checkout at `root`, its `.git` a folder or, when `linked`, a file, holding each of `files`.
    fn make_checkout(root: &Path, linked: bool, files: &[&str]) {
        fs::create_dir_all(root).expect("the checkout can be made");
        if linked {
            fs::write(root.join(".git"), "gitdir: elsewhere").expect("the .git file can be written");
        } else {
            fs::create_dir_all(root.join(".git")).expect("the .git folder can be made");
        }
        for file in files {
            let path = root.join(file);
            fs::create_dir_all(path.parent().expect("a file has a folder")).expect("the file's folder can be made");
            fs::write(path, "").expect("the file can be written");
        }
    }

    /// Each folder with its files, or the status and lines of a call that failed.
    type Placed = Result<Vec<(PathBuf, Vec<String>)>, (u32, Vec<String>)>;

    fn place(words: &[&str], current: &Path) -> Placed {
        let words: Vec<OsString> = words.iter().map(OsString::from).collect();
        let mut console = Console::new();
        match workspaces(&words, current, &mut console) {
            Ok(found) => Ok(found
                .into_iter()
                .map(|workspace| {
                    let files = workspace.files.iter().map(|file| file.to_string_lossy().into_owned()).collect();
                    (workspace.folder, files)
                })
                .collect()),
            Err(status) => Err((status, console.take_notes())),
        }
    }

    /// One folder and its files.
    fn one(folder: &Path, files: &[&str]) -> (PathBuf, Vec<String>) {
        (folder.to_path_buf(), files.iter().map(|&file| file.to_owned()).collect())
    }

    /// The text of `path`.
    fn word(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn a_relative_word_below_the_current_folder_stays_there() {
        let root = folder("workspace-relative");
        make_checkout(&root, false, &["app/a.cs"]);

        assert_eq!(place(&["app/a.cs"], &root), Ok(vec![one(&root, &["app/a.cs"])]));
    }

    #[test]
    fn an_absolute_word_of_the_same_checkout_is_made_relative() {
        let root = folder("workspace-absolute");
        make_checkout(&root, false, &["app/a.cs"]);

        let placed = place(&[&word(&root.join("app").join("a.cs"))], &root);

        assert_eq!(placed, Ok(vec![one(&root, &["app/a.cs"])]));
    }

    #[test]
    fn an_absolute_word_of_another_worktree_goes_to_that_worktree() {
        let root = folder("workspace-other-worktree");
        let (main, worktree) = (root.join("main"), root.join("wt"));
        make_checkout(&main, false, &[]);
        make_checkout(&worktree, true, &["app/a.cs"]);

        let placed = place(&[&word(&worktree.join("app").join("a.cs"))], &main);

        assert_eq!(placed, Ok(vec![one(&worktree, &["app/a.cs"])]));
    }

    #[test]
    fn a_dotted_word_into_another_worktree_goes_to_that_worktree() {
        let root = folder("workspace-dotted");
        let (main, worktree) = (root.join("main"), root.join("wt"));
        make_checkout(&main, false, &[]);
        make_checkout(&worktree, true, &["app/a.cs"]);

        assert_eq!(place(&["../wt/app/a.cs"], &main), Ok(vec![one(&worktree, &["app/a.cs"])]));
    }

    #[test]
    fn a_worktree_nested_below_the_current_folder_is_its_own_workspace() {
        let main = folder("workspace-nested");
        let nested = main.join("trees").join("wt");
        make_checkout(&main, false, &[]);
        make_checkout(&nested, true, &["app/a.cs"]);

        assert_eq!(place(&["trees/wt/app/a.cs"], &main), Ok(vec![one(&nested, &["app/a.cs"])]));
    }

    #[test]
    fn a_file_beside_the_current_folder_goes_to_the_checkouts_root() {
        let root = folder("workspace-beside");
        make_checkout(&root, false, &["app/a.cs", "tool/b.cs"]);

        assert_eq!(place(&["../app/a.cs"], &root.join("tool")), Ok(vec![one(&root, &["app/a.cs"])]));
    }

    #[test]
    fn a_word_in_another_letter_case_is_placed_in_its_folder() {
        let root = folder("workspace-letter-case");
        make_checkout(&root, false, &["app/a.cs"]);

        assert_eq!(place(&["APP/a.cs"], &root), Ok(vec![one(&root, &["APP/a.cs"])]));
    }

    #[test]
    fn a_missing_file_fails_the_call_after_every_file_is_looked_at() {
        let root = folder("workspace-missing");
        make_checkout(&root, false, &["app/a.cs"]);

        let placed = place(&["app/gone.cs", "app/a.cs", "app/lost.cs"], &root);

        let lines = ["app/gone.cs", "app/lost.cs"].map(|file| format!("gate: csharp format: no such file: {file}"));
        assert_eq!(placed, Err((1, lines.to_vec())));
    }

    #[test]
    fn folder_words_and_an_empty_word_are_refused() {
        let root = folder("workspace-folder-words");
        make_checkout(&root, false, &["app/a.cs", "src/b.cs"]);

        let placed = place(&["src", "app/a.cs", "src/", ""], &root);

        let lines = [
            "gate: csharp format: src is a folder; name its files",
            "gate: csharp format: src/ is a folder; name its files",
            "gate: csharp format: an empty file name",
        ];
        assert_eq!(placed, Err((1, lines.map(str::to_owned).to_vec())));
    }

    #[test]
    fn a_junction_to_outside_the_checkout_keeps_its_spelling() {
        let root = folder("workspace-junction-out");
        let (main, outside) = (root.join("main"), root.join("outside"));
        make_checkout(&main, false, &[]);
        fs::create_dir_all(&outside).expect("the folder can be made");
        fs::write(outside.join("a.cs"), "").expect("the file can be written");
        junction(&main.join("link"), &outside);

        assert_eq!(place(&["link/a.cs"], &main), Ok(vec![one(&main, &["link/a.cs"])]));
    }

    #[test]
    fn a_junction_inside_the_checkout_keeps_its_spelling() {
        let main = folder("workspace-junction-in");
        make_checkout(&main, false, &["real/a.cs"]);
        junction(&main.join("link"), &main.join("real"));

        assert_eq!(place(&["link/a.cs"], &main), Ok(vec![one(&main, &["link/a.cs"])]));
    }

    /// Each run's project word and files.
    type Runs = Vec<(Option<String>, Vec<String>)>;

    fn runs(words: &[&str], current: &Path) -> Runs {
        let words: Vec<OsString> = words.iter().map(OsString::from).collect();
        let found = workspaces(&words, current, &mut Console::new()).unwrap_or_default();
        let text = |word: &OsString| word.to_string_lossy().into_owned();
        let found = found
            .into_iter()
            .map(|run| (run.project.as_ref().map(text), run.files.iter().map(text).collect()));
        found.collect()
    }

    /// One run.
    fn named(project: Option<&str>, files: &[&str]) -> (Option<String>, Vec<String>) {
        (project.map(str::to_owned), files.iter().map(|&file| file.to_owned()).collect())
    }

    /// A solution at `path` listing each of `projects`.
    fn solution(path: &Path, projects: &[&str]) {
        let listed: Vec<String> = projects.iter().map(|project| format!("<Project Path=\"{project}\" />")).collect();
        fs::write(path, format!("<Solution>{}</Solution>", listed.concat())).expect("the solution can be written");
    }

    /// A filter at `path`, of the solution `All.slnx`, listing `project`.
    fn filter(path: &Path, project: &str) {
        let text = format!("{{\"solution\":{{\"path\":\"All.slnx\",\"projects\":[\"{project}\"]}}}}");
        fs::write(path, text).expect("the filter can be written");
    }

    /// The file and project most cases are about.
    const APP: [&str; 2] = ["src/App/a.cs", "src/App/App.csproj"];

    #[test]
    fn a_solution_at_the_root_is_left_to_dotnet_format() {
        let root = folder("workspace-solution-root");
        make_checkout(&root, false, &APP);
        solution(&root.join("All.slnx"), &[APP[1]]);
        let other = folder("workspace-solution-root-other");
        make_checkout(&other, false, &[]);

        assert_eq!(runs(&[APP[0]], &root), [named(None, &[APP[0]])]);
        assert_eq!(runs(&[&word(&root.join(APP[0]))], &other), [named(None, &[APP[0]])]);
        let views = root.join("src").join("App").join("Views");
        fs::create_dir_all(&views).expect("the folder can be made");
        assert_eq!(place(&["../a.cs"], &views), Ok(vec![one(&root, &[APP[0]])]));
    }

    #[test]
    fn a_folder_with_nothing_to_open_and_no_project_on_the_walk_gives_way_to_the_root() {
        for (test, listed, project) in [("workspace-views-listed", true, None), ("workspace-views-plain", false, Some(APP[1]))] {
            let root = folder(test);
            make_checkout(&root, false, &[APP[1], "src/App/Views/a.cs"]);
            if listed {
                solution(&root.join("All.slnx"), &[APP[1]]);
            }
            let views = root.join("src").join("App").join("Views");

            assert_eq!(runs(&["a.cs"], &views), [named(project, &["src/App/Views/a.cs"])], "{test}");
            assert_eq!(place(&["a.cs"], &views), Ok(vec![one(&root, &["src/App/Views/a.cs"])]), "{test}");
        }
    }

    #[test]
    fn a_root_with_no_solution_names_the_files_project() {
        let root = folder("workspace-no-solution");
        make_checkout(&root, false, &APP);
        let other = folder("workspace-no-solution-other");
        make_checkout(&other, false, &[]);

        let expected = [named(Some(APP[1]), &[APP[0]])];
        assert_eq!(runs(&[APP[0]], &root), expected);
        assert_eq!(runs(&[&word(&root.join(APP[0]))], &other), expected);
    }

    #[test]
    fn a_root_project_that_is_not_the_files_has_the_nearest_one_named_too() {
        let root = folder("workspace-root-project");
        make_checkout(&root, false, &["Root.csproj", APP[0], APP[1], "b.cs"]);

        assert_eq!(runs(&[APP[0]], &root), [named(None, &[APP[0]]), named(Some(APP[1]), &[APP[0]])]);
        assert_eq!(runs(&["b.cs"], &root), [named(None, &["b.cs"])]);
    }

    #[test]
    fn a_root_with_two_files_to_open_names_the_files_project() {
        for (test, files) in [
            ("workspace-project-beside", &["All.sln", "All.csproj"][..]),
            ("workspace-solution-and-filter", &["All.sln", "Some.slnf"][..]),
        ] {
            let root = folder(test);
            make_checkout(&root, false, &APP);
            make_checkout(&root, false, files);

            assert_eq!(runs(&[APP[0]], &root), [named(Some(APP[1]), &[APP[0]])], "{test}");
        }
    }

    #[test]
    fn a_filter_covers_the_projects_it_lists_and_no_other() {
        for (test, listed, expected) in [
            ("workspace-filter-lists", APP[1], vec![named(None, &[APP[0]])]),
            (
                "workspace-filter-omits",
                "x/x.csproj",
                vec![named(None, &[APP[0]]), named(Some(APP[1]), &[APP[0]])],
            ),
        ] {
            let root = folder(test);
            make_checkout(&root, false, &APP);
            filter(&root.join("Some.slnf"), listed);

            assert_eq!(runs(&[APP[0]], &root), expected, "{test}");
        }
    }

    #[test]
    fn a_folder_with_two_projects_takes_one_run_each() {
        let root = folder("workspace-two-projects");
        make_checkout(&root, false, &["app/b.csproj", "app/a.csproj", "app/x.cs"]);

        let expected = [named(Some("app/a.csproj"), &["app/x.cs"]), named(Some("app/b.csproj"), &["app/x.cs"])];
        assert_eq!(runs(&["app/x.cs"], &root), expected);
    }

    #[test]
    fn files_of_two_projects_take_a_run_for_each_in_the_same_folder() {
        let root = folder("workspace-two-apps");
        make_checkout(&root, false, &["one/one.csproj", "one/a.cs", "two/two.csproj", "two/b.cs"]);

        let expected = [named(Some("one/one.csproj"), &["one/a.cs"]), named(Some("two/two.csproj"), &["two/b.cs"])];
        assert_eq!(runs(&["one/a.cs", "two/b.cs"], &root), expected);
    }

    #[test]
    fn a_solution_that_does_not_list_a_files_project_has_it_named() {
        let root = folder("workspace-unlisted");
        make_checkout(&root, false, &[APP[0], APP[1], "tools/Gen/Gen.csproj", "tools/Gen/g.cs"]);
        solution(&root.join("All.slnx"), &[APP[1]]);
        let unlisted = named(Some("tools/Gen/Gen.csproj"), &["tools/Gen/g.cs"]);

        assert_eq!(
            runs(&[APP[0], "tools/Gen/g.cs"], &root),
            [named(None, &[APP[0], "tools/Gen/g.cs"]), unlisted.clone()]
        );
        assert_eq!(runs(&["tools/Gen/g.cs"], &root), [named(None, &["tools/Gen/g.cs"]), unlisted]);
    }

    #[test]
    fn a_solution_that_lists_one_of_a_folders_two_projects_has_both_named() {
        let root = folder("workspace-half-listed");
        make_checkout(&root, false, &["app/App.csproj", "app/App.Tests.csproj", "app/t.cs"]);
        solution(&root.join("All.slnx"), &["app/App.csproj"]);

        let words = [None, Some("app/App.Tests.csproj"), Some("app/App.csproj")];
        assert_eq!(runs(&["app/t.cs"], &root), words.map(|word| named(word, &["app/t.cs"])));
    }

    #[test]
    fn a_solution_that_cannot_be_read_or_comments_the_project_out_has_it_named() {
        let commented = format!("<Solution><!-- <Project Path=\"{}\" /> --></Solution>", APP[1]);
        for (test, name, text) in [
            ("workspace-broken-filter", "Some.slnf", "not a filter"),
            ("workspace-commented", "All.slnx", commented.as_str()),
        ] {
            let root = folder(test);
            make_checkout(&root, false, &APP);
            fs::write(root.join(name), text).expect("the solution can be written");

            assert_eq!(runs(&[APP[0]], &root), [named(None, &[APP[0]]), named(Some(APP[1]), &[APP[0]])], "{test}");
        }
    }

    /// A `Tools` that keeps each call's words and answers the clean check dirty the first time.
    #[derive(Default)]
    struct Words(Vec<String>);

    impl Words {
        fn keep(&mut self, program: &str, words: &[OsString]) {
            let words: Vec<_> = words.iter().map(|word| word.to_string_lossy()).collect();
            self.0.push(format!("{program} {}", words.join(" ")));
        }
    }

    impl Tools for Words {
        fn run(&mut self, program: &str, words: &[OsString]) -> io::Result<u32> {
            self.keep(program, words);
            Ok(0)
        }

        fn check(&mut self, program: &str, words: &[OsString]) -> io::Result<u32> {
            self.keep(program, words);
            Ok(0)
        }

        fn silent(&mut self, program: &str, words: &[OsString]) -> io::Result<bool> {
            self.keep(program, words);
            Ok(false)
        }
    }

    #[test]
    fn the_project_word_follows_style_in_all_three_commands() {
        let root = folder("workspace-words");
        let file = root.join("a.cs").into_os_string();
        fs::write(&file, "").expect("the file can be written");
        let mut words = Words::default();

        let status = format_with(
            std::slice::from_ref(&file),
            Some(OsStr::new("app/App.csproj")),
            &mut words,
            &mut Console::new(),
        );

        assert_eq!(status, 0);
        let file = word(Path::new(&file));
        let dotnet: Vec<&String> = words.0.iter().filter(|call| call.starts_with("dotnet format")).collect();
        let expected = [
            "--verify-no-changes --severity info --no-restore --exclude-diagnostics IDE0130",
            "--severity info --no-restore --exclude-diagnostics IDE0059 IDE0060 IDE0130",
            "--verify-no-changes --severity info --no-restore --diagnostics IDE0059 IDE0060",
        ]
        .map(|options| format!("dotnet format style app/App.csproj {options} --include {file}"));
        assert_eq!(dotnet, expected.iter().collect::<Vec<_>>());
    }

    // The unit tests' temp folder lies inside a checkout wherever the repo is one, so the two cases with no checkout at
    // all are shown on the choice itself.
    #[test]
    fn a_file_in_no_checkout_and_not_below_the_current_folder_has_no_folder() {
        let chosen = folder_for(Path::new("a.cs"), Path::new("current"), false, None, None);

        let line = "gate: csharp format: a.cs is in no git checkout and not below the current folder; nothing would format it";
        assert_eq!(chosen, Err(line.to_owned()));
    }

    #[test]
    fn a_file_in_no_checkout_below_the_current_folder_stays_there() {
        let chosen = folder_for(Path::new("a.cs"), Path::new("current"), true, None, None);

        assert_eq!(chosen, Ok(PathBuf::from("current")));
    }

    #[test]
    fn two_checkouts_files_make_two_workspaces_in_first_given_order() {
        let root = folder("workspace-two");
        let (main, worktree) = (root.join("main"), root.join("wt"));
        make_checkout(&main, false, &["app/a.cs", "app/c.cs"]);
        make_checkout(&worktree, true, &["app/b.cs", "app/d.cs"]);

        let second = word(&worktree.join("app").join("b.cs"));
        let placed = place(&[&second, "app/c.cs", "../wt/app/d.cs", "app/a.cs"], &main);

        assert_eq!(
            placed,
            Ok(vec![one(&worktree, &["app/b.cs", "app/d.cs"]), one(&main, &["app/c.cs", "app/a.cs"])])
        );
    }
}
