//! A second walk of a run's outputs, once another install or a build here changed the record of the worktree's outputs
//! during the run: whether anything but the run's own files differs from its manifest, so the run may still claim that it
//! brought them back whole.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::Duration;

use gate_state::v1;
use gate_wire::ordinal_upper;

use super::{Unbuilt, from, manifest_over};
use crate::outputs::cache::HashCache;
use crate::outputs::manifest::{Held, MANIFEST_LIMIT, Manifest};
use crate::outputs::walk::Stamp;
use crate::remote::RemoteCall;
use crate::remote::client::Attempt;
use crate::remote::inputs::relative;
use crate::remote::worktree_lock::{self, Folder, Locked};
use crate::route::is_run_log;

/// What a file the run's install moved into place, or found there, must still be for the run to claim it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::remote) enum Own {
    /// A file of this SHA-256, whatever its stamp.
    Content(String),
    /// A file of this stamp: one that records a root, whose content is not the archive's.
    At(Stamp),
}

impl Own {
    /// Whether the file a walk found as `held` still is what the install left.
    fn is_still(&self, held: &Held) -> bool {
        match self {
            Own::Content(sha256) => held.sha256 == *sha256,
            Own::At(stamp) => held.stamp == *stamp,
        }
    }
}

/// Whether the worktree's outputs are as `attempt`'s run found them for the manifest `before`, walked and hashed as that one
/// was: the same paths, each with the same content, whatever its stamp, but for the run's own log and the files `own` of its
/// install, by their paths' simple uppercase, each of which must still be what it says ([`Own`]). Each hash the
/// worktree's hash cache holds is taken, and the cache is left as it is. A walk that fails is said, and one cut by the
/// interrupt is not; neither finds them so. The caller holds the worktree's lock, and not the records lock: the walk
/// hashes.
pub(in crate::remote) fn unchanged(attempt: &mut Attempt<'_, '_>, before: &Manifest, own: &HashMap<String, Own>) -> bool {
    let call = attempt.call;
    let root = Path::new(call.root);
    let hashes = v1::outputs_hashes_path(call.state_dir, call.builder.id.as_deref(), call.key);
    let cache = HashCache::load(&hashes).unwrap_or_default();
    let lists = (call.outputs, call.failure_outputs);
    match manifest_over(root, lists, MANIFEST_LIMIT, &cache, || attempt.go_on().is_ok()).built {
        Some(Ok((_, now, _))) => {
            let log = relative(root, call.log);
            same_but(before, &now, own, |path| is_run_log(path, log.as_deref()))
        }
        Some(Err(Unbuilt::Failed(why))) => {
            attempt.say(format!("gate: the worktree's outputs could not be checked again: {why}"));
            false
        }
        Some(Err(Unbuilt::Interrupted)) | None => false,
    }
}

/// Whether `now` holds each file of `own` as it says, and beside those the same paths as `before`, found without regard to
/// case, each with the same content, a `log` left out of both.
fn same_but(before: &Manifest, now: &Manifest, own: &HashMap<String, Own>, log: impl Fn(&str) -> bool) -> bool {
    let others = |manifest: &Manifest| -> BTreeMap<String, String> {
        let files = manifest.files().filter(|(path, _)| !own.contains_key(&ordinal_upper(path)) && !log(path));
        files.map(|(path, held)| (ordinal_upper(path), held.sha256.clone())).collect()
    };
    own.iter().all(|(path, own)| now.get(path).is_some_and(|held| own.is_still(held))) && others(before) == others(now)
}

/// The record's id `attempt`'s run may claim under though it is not the one the run read, for a run whose box packed nothing
/// for the manifest `before`: where the worktree's outputs are all [`unchanged`], walked under the worktree's lock, which is
/// returned with the id and held until the claim is made. `None` also where another run holds that lock.
pub(super) fn claimable(attempt: &mut Attempt<'_, '_>, before: &Manifest) -> Option<(String, Vec<Locked>)> {
    let locks = free_worktree(attempt.call)?;
    let id = from::moved_to(attempt)?;
    unchanged(attempt, before, &HashMap::new()).then_some((id, locks))
}

/// The lock of `call`'s worktree when it is free at once. One that is not, or cannot be had, is no failure and is not said:
/// the run then claims nothing, and the next one asks for every output.
fn free_worktree(call: &RemoteCall<'_>) -> Option<Vec<Locked>> {
    let main = Folder {
        name: call.leaf,
        root: call.root,
        id: call.root_id,
    };
    worktree_lock::held(call.state, &[main], Duration::ZERO, call.interrupt, |_| {}).ok()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{Own, same_but};
    use crate::outputs::manifest::{Held, Manifest};
    use crate::outputs::walk::Stamp;

    /// The manifest of `files`, each its path, last write and content.
    fn manifest(files: &[(&str, u64, char)]) -> Manifest {
        let mut manifest = Manifest::default();
        for &(path, modified, content) in files {
            let held = Held {
                stamp: Stamp { size: 1, modified },
                sha256: content.to_string().repeat(64),
            };
            manifest.insert(path.to_owned(), held);
        }
        manifest
    }

    #[test]
    fn a_walk_is_clean_where_the_run_s_own_files_are_as_it_left_them_and_the_others_as_they_were() {
        let own = HashMap::from([
            ("BIN/OWN.DLL".to_owned(), Own::Content("b".repeat(64))),
            ("BIN/ROOTS.JSON".to_owned(), Own::At(Stamp { size: 1, modified: 5 })),
        ]);
        let before = [("bin/a.dll", 1, 'a'), ("bin/own.dll", 1, 'x'), ("out.log", 1, 'l')];
        let (a, moved, roots) = (before[0], ("bin/own.dll", 2, 'b'), ("bin/roots.json", 5, 'r'));
        for (name, now, clean) in [
            ("as the run left them", vec![a, moved, roots], true),
            ("another stamp", vec![("bin/a.dll", 2, 'a'), moved, roots], true),
            ("another letter case", vec![("Bin/A.dll", 1, 'a'), moved, roots], true),
            ("the log's", vec![a, moved, roots, ("out.log", 2, 'm')], true),
            ("changed", vec![("bin/a.dll", 1, 'c'), moved, roots], false),
            ("added", vec![a, moved, roots, ("bin/new.dll", 1, 'a')], false),
            ("removed", vec![moved, roots], false),
            ("its own at another stamp", vec![a, ("bin/own.dll", 9, 'b'), roots], true),
            ("its own changed", vec![a, ("bin/own.dll", 9, 'c'), roots], false),
            ("its own changed at its stamp", vec![a, ("bin/own.dll", 2, 'c'), roots], false),
            ("its own as before the run", vec![a, before[1], roots], false),
            ("its own gone", vec![a, roots], false),
            ("its roots at another stamp", vec![a, moved, ("bin/roots.json", 6, 'r')], false),
            ("its roots gone", vec![a, moved], false),
        ] {
            let found = same_but(&manifest(&before), &manifest(&now), &own, |path| path == "out.log");
            assert_eq!(found, clean, "{name}");
        }
    }
}
