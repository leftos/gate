//! The real `git.exe` behind Git for Windows' launcher, the `git.exe` of a root's `cmd` or `bin` folder, which starts the
//! real one as a second process: the client's, the routing decision's and the box's git calls start the real one at once.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The folders of a Git for Windows root that hold the launcher.
const LAUNCHER_FOLDERS: [&str; 2] = ["cmd", "bin"];
/// The folders of a Git for Windows root that hold the real git, the first with a `git.exe` taken.
const REAL_FOLDERS: [&str; 3] = [r"ucrt64\bin", r"mingw64\bin", r"clangarm64\bin"];

/// The real `git.exe` to start in place of the `git.exe` `found`, when `found` is Git for Windows' launcher; else `None`,
/// and `found` is started itself. Judged from the files alone, starting nothing.
pub(crate) fn real_git(found: &Path) -> Option<PathBuf> {
    let root = launcher_root(found)?;
    REAL_FOLDERS
        .iter()
        .map(|folder| root.join(folder).join("git.exe"))
        .find(|real| real.is_file())
}

/// The Git for Windows root whose launcher `found` is: the folder above its own, when `found` is a `git.exe` in a
/// launcher folder and the root holds Git for Windows' files.
fn launcher_root(found: &Path) -> Option<&Path> {
    let folder = found.parent()?;
    let root = folder.parent()?;
    let named = named_as_a_launcher(found.file_name()?, folder.file_name()?);
    (named && holds_git_for_windows(root)).then_some(root)
}

/// Whether the file `file` in the folder `folder` has a launcher's names, in any letter case.
fn named_as_a_launcher(file: &OsStr, folder: &OsStr) -> bool {
    file.eq_ignore_ascii_case("git.exe") && LAUNCHER_FOLDERS.iter().any(|known| folder.eq_ignore_ascii_case(known))
}

/// Whether `root` holds the files of a Git for Windows root: its `cmd` launcher and its `bash`, which `MinGit` has not.
fn holds_git_for_windows(root: &Path) -> bool {
    root.join(r"cmd\git.exe").is_file() && root.join(r"bin\bash.exe").is_file()
}

/// The command that starts git: `real` when there is one, else `found`. The real one starts without `MSYSTEM`: with it
/// unset, git sets it and puts Git's own `bin` folders on its `PATH`, as the launcher does, but after `%HOME%\bin`.
pub(crate) fn command(found: &Path, real: Option<&Path>) -> Command {
    let Some(real) = real else {
        return Command::new(found);
    };
    let mut command = Command::new(real);
    command.env_remove("MSYSTEM");
    command
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    /// The files every root of Git for Windows holds.
    const ROOT: [&str; 2] = [r"cmd\git.exe", r"bin\bash.exe"];

    /// A made-up root of this case's own holding the empty files `files` and the folders `folders`.
    #[expect(clippy::expect_used, reason = "a tree that cannot be made must fail the case loudly")]
    fn tree(name: &str, files: &[&str], folders: &[&str]) -> PathBuf {
        let root = crate::test_support::temp_dir().join("gate-git-direct").join(name);
        for file in files {
            let path = root.join(file);
            fs::create_dir_all(path.parent().expect("a file has a folder")).expect("the file's folder can be made");
            fs::write(path, "").expect("a file can be written");
        }
        for folder in folders {
            fs::create_dir_all(root.join(folder)).expect("a folder can be made");
        }
        root
    }

    /// The real git of the git `found` of a made-up root holding [`ROOT`] and `files`, and that root.
    fn asked(name: &str, files: &[&str], found: &str) -> (PathBuf, Option<PathBuf>) {
        let root = tree(name, &[&ROOT[..], files].concat(), &[]);
        let real = real_git(&root.join(found));
        (root, real)
    }

    #[test]
    fn the_real_git_is_found_behind_a_launcher() {
        let rows = [
            ("cmd-ucrt64", r"ucrt64\bin\git.exe", r"cmd\git.exe"),
            ("bin-mingw64", r"mingw64\bin\git.exe", r"bin\git.exe"),
            ("clangarm64", r"clangarm64\bin\git.exe", r"cmd\git.exe"),
            ("capitals", r"ucrt64\bin\git.exe", r"CMD\GIT.EXE"),
        ];
        for (name, real, found) in rows {
            let (root, answer) = asked(name, &[real], found);
            assert_eq!(answer, Some(root.join(real)), "{name}");
        }
    }

    #[test]
    fn the_first_of_the_real_folders_is_taken() {
        let (root, answer) = asked("both", &[r"mingw64\bin\git.exe", r"ucrt64\bin\git.exe"], r"cmd\git.exe");

        assert_eq!(answer, Some(root.join(r"ucrt64\bin\git.exe")));
    }

    #[test]
    fn any_other_git_is_started_as_found() {
        let real = r"ucrt64\bin\git.exe";
        let rows: [(&str, &[&str], &str); 4] = [
            ("no-real", &[], r"cmd\git.exe"),
            ("shims", &[real, r"shims\git.exe"], r"shims\git.exe"),
            ("batch", &[real, r"cmd\git.cmd"], r"cmd\git.cmd"),
            ("itself", &[real], real),
        ];
        for (name, files, found) in rows {
            assert_eq!(asked(name, files, found).1, None, "{name}");
        }
    }

    #[test]
    fn a_root_without_its_bash_is_not_git_for_windows() {
        let root = tree("mingit", &[r"cmd\git.exe", r"ucrt64\bin\git.exe"], &[]);

        assert_eq!(real_git(&root.join(r"cmd\git.exe")), None);
    }

    #[test]
    fn a_folder_in_place_of_a_git_is_none() {
        let real = tree("folder-real", &ROOT, &[r"ucrt64\bin\git.exe"]);
        let launcher = tree(
            "folder-launcher",
            &[r"bin\bash.exe", r"bin\git.exe", r"ucrt64\bin\git.exe"],
            &[r"cmd\git.exe"],
        );

        assert_eq!(real_git(&real.join(r"cmd\git.exe")), None, "the real one");
        assert_eq!(real_git(&launcher.join(r"bin\git.exe")), None, "the root's cmd one");
    }

    #[test]
    fn msystem_is_removed_for_a_real_git_and_left_alone_for_a_found_one() {
        let (found, real) = (Path::new(r"C:\Git\cmd\git.exe"), Path::new(r"C:\Git\ucrt64\bin\git.exe"));

        let swapped = command(found, Some(real));
        let kept = command(found, None);

        assert_eq!(swapped.get_program(), real);
        assert_eq!(swapped.get_envs().collect::<Vec<_>>(), [(OsStr::new("MSYSTEM"), None)]);
        assert_eq!(kept.get_program(), found);
        assert_eq!(kept.get_envs().count(), 0);
    }
}
