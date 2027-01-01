//! The git the suite runs: the real `git.exe` behind Git for Windows' launcher, which starts one process a call where the
//! launcher starts two; and the new repository a case gets, a copy of a prepared `.git` folder in place of a `git init`.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime};
use std::{fs, io, process, thread};

use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};

use crate::support::{Case, GIT_CONFIG, GIT_REDIRECTS, HANG_GUARD, git, git_home_for};

/// The folders of a Git for Windows root that hold the launcher.
const LAUNCHER_FOLDERS: [&str; 2] = ["cmd", "bin"];
/// The folders of a Git for Windows root that hold the real git, the first with a `git.exe` taken; a Git that moves it to
/// another folder fails every case until that folder is added here.
const REAL_FOLDERS: [&str; 3] = [r"ucrt64\bin", r"mingw64\bin", r"clangarm64\bin"];

/// The folder of the real `git.exe` behind the launcher this process's `PATH` finds first; `None` when `PATH` finds no
/// launcher first. Fails the case when it finds one whose root holds no real git where the suite looks. Worked out once a
/// process from the files alone, starting nothing.
pub fn real_git_folder() -> Option<&'static Path> {
    static FOLDER: OnceLock<Option<PathBuf>> = OnceLock::new();
    FOLDER
        .get_or_init(|| {
            let own = std::env::var_os("PATH").expect("PATH is set");
            real_git_behind(&first_git_folder(&own)?).expect("the real git behind the launcher on PATH is found")
        })
        .as_deref()
}

/// The program the suite's own git calls start: the real git by its path, or `git`, for `PATH` to find, when there is none
/// behind a launcher ([`real_git_folder`]).
pub fn git_program() -> OsString {
    real_git_folder().map_or_else(|| "git".into(), |folder| folder.join("git.exe").into_os_string())
}

/// The first folder of the `PATH` text `path` that holds a `git.exe`.
pub fn first_git_folder(path: &OsString) -> Option<PathBuf> {
    std::env::split_paths(path).find(|folder| folder.join("git.exe").is_file())
}

/// The folder of Git for Windows' launcher: the first launcher folder on this process's `PATH`, else the `cmd` folder of the
/// root whose real git `PATH` finds first, as in a Git Bash; `None` when neither is there.
pub fn launcher_folder() -> Option<PathBuf> {
    let own = std::env::var_os("PATH").expect("PATH is set");
    std::env::split_paths(&own)
        .find(|folder| folder.join("git.exe").is_file() && launcher_root(folder).is_some())
        .or_else(|| {
            let root = first_git_folder(&own)?.parent()?.parent()?.to_path_buf();
            let launcher = root.join("cmd");
            launcher.join("git.exe").is_file().then_some(launcher)
        })
}

/// The folder of the real git of the Git for Windows root whose launcher folder is `folder`; `None` when `folder` is no
/// launcher folder. An error when the root holds no real git in any of [`REAL_FOLDERS`].
fn real_git_behind(folder: &Path) -> Result<Option<PathBuf>, String> {
    let Some(root) = launcher_root(folder) else {
        return Ok(None);
    };
    REAL_FOLDERS
        .iter()
        .map(|real| root.join(real))
        .find(|real| real.join("git.exe").is_file())
        .map(Some)
        .ok_or_else(|| {
            format!(
                "{} holds Git for Windows' launcher and no git.exe in any of {REAL_FOLDERS:?}: add the folder of its git.exe to REAL_FOLDERS",
                root.display()
            )
        })
}

/// The Git for Windows root whose launcher folder is `folder`: its parent, when `folder` has a launcher folder's name and
/// the parent holds `cmd\git.exe`, as every such root does.
fn launcher_root(folder: &Path) -> Option<&Path> {
    let name = folder.file_name()?;
    let root = folder.parent()?;
    let launcher = LAUNCHER_FOLDERS.iter().any(|known| name.eq_ignore_ascii_case(known)) && root.join(r"cmd\git.exe").is_file();
    launcher.then_some(root)
}

/// How often a refused rename is tried again.
const RENAME_AGAIN: Duration = Duration::from_millis(20);
/// The number of the way [`Prepared::make`] makes a prepared folder, which the folder's name carries: raise it when `make`
/// changes, so no folder made the old way is copied.
const RECIPE: u32 = 1;
/// The setting [`Prepared::NoAutocrlf`] holds over a plain `git init`'s.
const NO_AUTOCRLF: [&str; 3] = ["config", "core.autocrlf", "false"];

/// A `.git` folder prepared once and copied for each new repository.
#[derive(Clone, Copy, Debug)]
pub enum Prepared {
    /// As `git init` leaves it.
    Plain,
    /// As `git init` leaves it, then `core.autocrlf` set false in its config.
    NoAutocrlf,
}

impl Prepared {
    /// The name its folder starts with.
    fn label(self) -> &'static str {
        match self {
            Prepared::Plain => "git-dir-plain",
            Prepared::NoAutocrlf => "git-dir-no-autocrlf",
        }
    }

    /// The prepared folder, made when no test process has made it yet.
    fn folder(self) -> &'static Path {
        static PLAIN: OnceLock<PathBuf> = OnceLock::new();
        static NO_AUTOCRLF: OnceLock<PathBuf> = OnceLock::new();
        let folder = match self {
            Prepared::Plain => &PLAIN,
            Prepared::NoAutocrlf => &NO_AUTOCRLF,
        };
        folder.get_or_init(|| {
            let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{}-{}", self.label(), made_by()));
            if !folder.exists() {
                self.make(&folder);
            }
            folder
        })
    }

    /// Makes the prepared folder `folder`, as many test processes may at once: git makes a repository beside it under a name
    /// of this process's, and its `.git`, less the sample hooks and the description, is renamed into place
    /// ([`rename_into_place`]).
    fn make(self, folder: &Path) {
        let staged = folder.with_added_extension(format!("{}.new", process::id()));
        if staged.exists() {
            fs::remove_dir_all(&staged).expect("what an ended process of this id left can be removed");
        }
        fs::create_dir_all(&staged).expect("the folder a repository is prepared in can be made");
        run_git(&staged, &["init", "--quiet"]);
        if matches!(self, Prepared::NoAutocrlf) {
            run_git(&staged, &NO_AUTOCRLF);
        }
        let made = staged.join(".git");
        fs::remove_file(made.join("description")).expect("the description can be removed");
        for hook in fs::read_dir(made.join("hooks")).expect("the sample hooks can be listed") {
            fs::remove_file(hook.expect("a sample hook can be read").path()).expect("a sample hook can be removed");
        }
        rename_into_place(&made, folder);
        // A scanner may still hold a file of it; what stays is scratch under the target folder.
        let _ = fs::remove_dir_all(&staged);
    }
}

/// Renames the folder `made` to `folder`, which another process may put there first, and that is fine. A refused rename is
/// tried again, as a scanner that holds a new file open refuses it for a moment; fails the case, naming the last error,
/// when `folder` is still not there at the hang guard.
fn rename_into_place(made: &Path, folder: &Path) {
    let deadline = Instant::now() + HANG_GUARD;
    while let Err(refused) = fs::rename(made, folder) {
        if folder.exists() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{} cannot be renamed to {}: {refused}",
            made.display(),
            folder.display()
        );
        thread::sleep(RENAME_AGAIN);
    }
}

/// What a prepared folder's name says of how it was made: the length and modification time of the `git.exe` the suite runs,
/// so another git's folder is never copied, and a hash of the [`RECIPE`] and the settings it was made with, that git's
/// system config among them.
fn made_by() -> String {
    let folder = real_git_folder().map_or_else(
        || first_git_folder(&std::env::var_os("PATH").expect("PATH is set")).expect("git.exe is on PATH"),
        Path::to_path_buf,
    );
    let program = fs::metadata(folder.join("git.exe")).expect("git.exe can be read");
    let modified = program
        .modified()
        .expect("git.exe's modification time can be read")
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("git.exe was built after the Unix epoch")
        .as_nanos();
    let mut settings = DefaultHasher::new();
    (RECIPE, GIT_CONFIG, NO_AUTOCRLF, system_config(&folder)).hash(&mut settings);
    format!("{}-{modified}-{:016x}", program.len(), settings.finish())
}

/// The bytes of the system config of the git whose `git.exe` is in `folder`, `etc\gitconfig` of its root, two folders up;
/// empty when there is none.
fn system_config(folder: &Path) -> Vec<u8> {
    let Some(root) = folder.ancestors().nth(2) else {
        return Vec::new();
    };
    match fs::read(root.join("etc").join("gitconfig")) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        read => read.expect("git's system config can be read"),
    }
}

/// Runs git with `args` in `folder` under the suite's git home, which must succeed.
fn run_git(folder: &Path, args: &[&str]) {
    let mut command = Command::new(git_program());
    for name in GIT_REDIRECTS {
        command.env_remove(name);
    }
    git_home_for(&mut command);
    let output = command.args(args).current_dir(folder).stdin(Stdio::null()).output().expect("git starts");
    assert!(output.status.success(), "git {args:?} in {}: {output:?}", folder.display());
}

/// Makes `folder`, created when missing, a new repository: a copy of `prepared` as its `.git`, hidden as git hides it.
/// Fails the case when `folder` has a `.git` already.
pub fn new_repository(folder: &Path, prepared: Prepared) {
    fs::create_dir_all(folder).expect("the repository's folder can be made");
    let git_dir = folder.join(".git");
    copy_folder(prepared.folder(), &git_dir).expect("the prepared .git can be copied");
    let wide: Vec<u16> = git_dir.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `wide` is a NUL-terminated path that lives for the whole call.
    let hidden = unsafe { SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_HIDDEN) };
    assert_ne!(hidden, 0, "{} cannot be hidden: {}", git_dir.display(), io::Error::last_os_error());
}

/// Copies the folder `from`, its files and folders, to `to`, which must not exist.
fn copy_folder(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let copy = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_folder(&entry.path(), &copy)?;
        } else {
            fs::copy(entry.path(), copy)?;
        }
    }
    Ok(())
}

/// The names in the `.git` folder `git_dir`, less the description, which no prepared folder has.
fn names_in(git_dir: &Path) -> BTreeSet<OsString> {
    fs::read_dir(git_dir)
        .expect("the .git folder can be listed")
        .map(|entry| entry.expect("an entry can be read").file_name())
        .filter(|name| name != "description")
        .collect()
}

/// What a case can see of the repository `name` of the case folder: its `HEAD` and config, the names in its `.git`, whether
/// that is hidden, and what git says of its status and its place.
fn seen(case: &Case, name: &str) -> (String, String, BTreeSet<OsString>, bool, String, String) {
    let git_dir = case.folder().join(name).join(".git");
    let text = |file: &str| fs::read_to_string(git_dir.join(file)).expect("a file of the .git folder can be read");
    let attributes = fs::metadata(&git_dir).expect("the .git folder can be read").file_attributes();
    (
        text("HEAD"),
        text("config"),
        names_in(&git_dir),
        attributes & FILE_ATTRIBUTE_HIDDEN != 0,
        git(case, &["-C", name, "status"]),
        git(case, &["-C", name, "rev-parse", "--git-dir"]),
    )
}

#[test]
fn the_real_git_is_found_behind_a_launcher_alone_and_a_launcher_without_one_is_an_error() {
    let case = Case::new("git-repo-real-git");
    let put_git = |folder: &str| {
        let folder = case.folder().join(folder);
        fs::create_dir_all(&folder).expect("a made-up git's folder can be made");
        fs::write(folder.join("git.exe"), "").expect("a made-up git can be written");
        folder
    };

    let plain = put_git(r"plain\bin");
    assert_eq!(real_git_behind(&plain), Ok(None), "no launcher");

    let launchers = [put_git(r"root\cmd"), put_git(r"root\bin")];
    for launcher in &launchers {
        let error = real_git_behind(launcher).expect_err("a launcher with no real git");
        let root = case.folder().join("root").display().to_string();
        assert!(error.contains(&root) && error.contains("REAL_FOLDERS"), "{error}");
    }

    for real in REAL_FOLDERS.iter().rev() {
        let real = put_git(&format!(r"root\{real}"));
        for launcher in &launchers {
            assert_eq!(real_git_behind(launcher), Ok(Some(real.clone())), "{launcher:?}");
        }
        assert_eq!(real_git_behind(&real), Ok(None), "the real git is no launcher");
    }
}

#[test]
fn a_copied_repository_is_the_one_git_init_makes() {
    let case = Case::new("git-repo-copied");
    for (prepared, real, copied) in [(Prepared::Plain, "real", "copied"), (Prepared::NoAutocrlf, "real-lf", "copied-lf")] {
        git(&case, &["init", "--quiet", real]);
        if matches!(prepared, Prepared::NoAutocrlf) {
            run_git(&case.folder().join(real), &NO_AUTOCRLF);
        }

        new_repository(&case.folder().join(copied), prepared);

        assert_eq!(seen(&case, copied), seen(&case, real), "{prepared:?}");
    }
}
