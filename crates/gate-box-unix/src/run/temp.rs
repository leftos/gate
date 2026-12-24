//! The run's own `TMPDIR` and its `NuGet` scratch folder.

use std::ffi::CStr;
use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use gate_wire::Refusal;

use crate::console::{GAT, LineSink, Output, Stream};
use crate::drain;
use crate::files;

use super::asked::Request;
use super::readying::Unready;
use super::refused;

/// The template `mkdtemp(3)` names each run's temp folder from: short, so the sockets .NET makes under it fit.
const TEMP_TEMPLATE: &CStr = c"/tmp/gate.XXXXXXXX";

/// How long a run's `TMPDIR` may be, in bytes, so the pipes .NET names `CoreFxPipe_<name>` under it still fit a
/// socket path's 104.
const TEMP_LIMIT: usize = 37;

const _: () = assert!(
    TEMP_TEMPLATE.count_bytes() < TEMP_LIMIT,
    "the TMPDIR, with its trailing /, fits TEMP_LIMIT"
);

/// A run's own temp folder, made by `mkdtemp(3)` ([`temp_made`]) and removed at the run's end ([`temp_removed`]).
#[derive(Debug)]
pub struct RunTemp {
    /// The folder, as `mkdtemp` named it.
    path: PathBuf,
    /// The folder with a trailing `/`: the run's `TMPDIR`.
    tmpdir: String,
    /// The folder's device and inode as `mkdtemp` made it, so the removal leaves a folder of that name it did not make.
    identity: (u64, u64),
}

impl RunTemp {
    /// The folder, as `mkdtemp` named it.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The folder with a trailing `/`: the run's `TMPDIR`.
    #[must_use]
    pub fn tmpdir(&self) -> &str {
        &self.tmpdir
    }
}

/// A new temp folder for the run, made by `mkdtemp(3)` from [`TEMP_TEMPLATE`]: at mode 0700, owned by the builder
/// user, in the builder user's own group, and never at a name that is already there, so no other account can plant it
/// or a link in its place. The group is the builder user's own, else the kernel drops `S_ISGID` from a file made in the
/// folder and made setgid there.
pub(super) fn temp_made() -> io::Result<RunTemp> {
    let template = test_template::get().unwrap_or_else(|| TEMP_TEMPLATE.to_owned());
    let mut template = template.into_bytes_with_nul();
    // SAFETY: `template` is a NUL-terminated buffer that lives across the call, which only writes its X's in place.
    let made = unsafe { libc::mkdtemp(template.as_mut_ptr().cast()) };
    if made.is_null() {
        return Err(io::Error::last_os_error());
    }
    template.pop();
    // `mkdtemp` fills the X's from letters and digits only, so the name stays ASCII.
    let path = String::from_utf8_lossy(&template).into_owned();
    let tmpdir = format!("{path}/");
    let path = PathBuf::from(path);
    let made = std::os::unix::fs::lchown(&path, None, Some(files::effective_gid()))
        .and_then(|()| fs::symlink_metadata(&path))
        .inspect_err(|_| {
            // The run is refused with this call's or this look's error; the folder just made is empty, and
            // `remove_dir` takes no link.
            let _ = fs::remove_dir(&path);
        })?;
    Ok(RunTemp {
        path,
        tmpdir,
        identity: (made.dev(), made.ino()),
    })
}

/// The temp folder of the run `request`, saying its lines through `output`: `None` when the caller's `Env` sets
/// `TMPDIR`, which the command then keeps as given, else a new one ([`temp_made`]).
///
/// # Errors
///
/// [`REFUSED_STATUS`](super::asked::REFUSED_STATUS) when the folder cannot be made, refused `layout` with the line saying why, so the PC runs the
/// command itself.
fn temp_for<S: LineSink>(request: &Request<'_>, output: &Output<S>) -> Result<Option<RunTemp>, Unready> {
    if request.env.iter().any(|(name, _)| name == "TMPDIR") {
        return Ok(None);
    }
    temp_made().map(Some).map_err(|error| {
        let line = format!("gate: remote could not make the run's temp folder in /tmp: {error}");
        refused(output, request, Refusal::Layout, &line);
        Unready::Refused
    })
}

/// The folder beneath the work root every run's `NuGet` takes its per-package locks in, whatever the run's `TMPDIR`.
const NUGET_SCRATCH: &str = "nuget-scratch";

/// Sets the folder `folder` back to mode 0700, on a descriptor no link leads to, when it is the box user's own; one no
/// longer there is left missing. `NuGet` makes its scratch folder again under the command's umask once a
/// `dotnet nuget locals` clear deleted it, so the box's own folder at another mode is no other account's.
///
/// # Errors
///
/// `why`, why the folder was found unfit, when it is a link, a file or another user's folder; with the call's error
/// when it could not be opened, looked at or set.
fn made_private_again(folder: &Path, why: String) -> Result<(), String> {
    let opened = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(folder);
    let set = match opened {
        Ok(held) => match held.metadata() {
            Ok(looked) if looked.uid() != files::effective_uid() => return Err(why),
            Ok(_) => held.set_permissions(fs::Permissions::from_mode(0o700)),
            Err(error) => Err(error),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) if matches!(error.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) => return Err(why),
        Err(error) => Err(error),
    };
    set.map_err(|error| format!("{why}, and its mode could not be set: {error}"))
}

/// The builder-wide `NuGet` scratch folder of the run `request`, `<root>/nuget-scratch`, readied as the box user's own
/// folder at mode 0700 as the locks folder is ([`drain::private_folder`]) and never removed by the box, so two runs that
/// restore one package into the builder's shared package folder lock each other. Unlike the locks folder, one of the
/// box user's at another mode is set back to 0700 ([`made_private_again`]) and readied once more, which makes one
/// another run's clear deleted meanwhile.
///
/// # Errors
///
/// [`REFUSED_STATUS`](super::asked::REFUSED_STATUS) when the folder cannot be made or is not the box user's own, refused `layout` with
/// the line saying why, as a temp folder that cannot be made is ([`temp_for`]), so the PC runs the command itself.
fn nuget_scratch_for<S: LineSink>(request: &Request<'_>, output: &Output<S>) -> Result<String, Unready> {
    let folder = Path::new(&request.root).join(NUGET_SCRATCH);
    let readied = drain::private_folder(&folder).or_else(|why| {
        made_private_again(&folder, why)?;
        drain::private_folder(&folder)
    });
    readied.map_err(|why| {
        let line = format!("gate: remote could not make the NuGet scratch folder: {why}");
        refused(output, request, Refusal::Layout, &line);
        Unready::Refused
    })?;
    Ok(folder.to_string_lossy().into_owned())
}

/// The folders the restores and the command of the run `request` are given: the builder's `NuGet` scratch folder
/// ([`nuget_scratch_for`]), then the run's temp folder ([`temp_for`]), made last so a run the first ends leaves none.
///
/// # Errors
///
/// How the run ends when either cannot be made, its lines said.
pub(super) fn folders_for<S: LineSink>(request: &Request<'_>, output: &Output<S>) -> Result<(String, Option<RunTemp>), Unready> {
    let scratch = nuget_scratch_for(request, output)?;
    Ok((scratch, temp_for(request, output)?))
}

/// Removes the run's temp folder `temp` and everything in it, following no link at any depth: a link is removed as
/// itself ([`fs::remove_dir_all`]). A folder already gone counts as removed; one at its name that is not the folder
/// `mkdtemp` made (another device or inode) is left and says `gate: remote did not remove <path>: it is no longer the
/// run's temp folder`; one that cannot be removed says `gate: remote could not remove the run's temp folder <path>:
/// <why>`. Each through `output`, changing nothing else.
pub(super) fn temp_removed<S: LineSink>(temp: RunTemp, output: &Output<S>) {
    let RunTemp { path, identity, .. } = temp;
    let removed = match fs::symlink_metadata(&path) {
        Ok(found) if (found.dev(), found.ino()) != identity => {
            let line = format!("gate: remote did not remove {}: it is no longer the run's temp folder", path.display());
            // Said; the run's status stands.
            let _ = output.say(Stream::Err, GAT, &line);
            return;
        }
        Ok(_) => fs::remove_dir_all(&path),
        Err(error) => Err(error),
    };
    match removed {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            let line = format!("gate: remote could not remove the run's temp folder {}: {error}", path.display());
            // Said; the run's status stands.
            let _ = output.say(Stream::Err, GAT, &line);
        }
    }
}

/// The template a test's thread makes its runs' temp folders from, in place of [`TEMP_TEMPLATE`].
#[cfg(test)]
pub(crate) mod test_template {
    use std::cell::RefCell;
    use std::ffi::{CStr, CString};

    thread_local! {
        static TEMPLATE: RefCell<Option<CString>> = const { RefCell::new(None) };
    }

    /// Makes every temp folder this thread's runs make from now on from `template`.
    pub fn set(template: &CStr) {
        TEMPLATE.with(|cell| *cell.borrow_mut() = Some(template.to_owned()));
    }

    /// The template this thread set, if any.
    pub fn get() -> Option<CString> {
        TEMPLATE.with(|cell| cell.borrow().clone())
    }
}

/// No test template outside the tests.
#[cfg(not(test))]
mod test_template {
    use std::ffi::CString;

    /// None.
    pub fn get() -> Option<CString> {
        None
    }
}
