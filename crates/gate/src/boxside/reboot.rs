//! The builder's pending reboot: the `gate: remote reboot pending` line of the preflight, which `gate check --builder`
//! reads as an unchecked note.

use gate_args::BoxSeams;
use gate_win32::Hive;

use crate::boxside::stamping;
use crate::console::Console;

/// The machine's reboot keys, in order, both under `HKEY_LOCAL_MACHINE` in its 64-bit view: Component Based Servicing's
/// and Windows Update's.
const REBOOT_KEYS: [&str; 2] = [
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Component Based Servicing\RebootPending",
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\WindowsUpdate\Auto Update\RebootRequired",
];

/// The `gate: remote reboot pending` line a Windows preflight says when either of its reboot keys exists; the client
/// matches it whole.
pub(crate) const REBOOT_PENDING: &str = "gate: remote reboot pending";

/// The `gate: remote could not read the reboot keys: <message>` line for `message`.
fn reboot_failure(message: &str) -> String {
    format!("gate: remote could not read the reboot keys: {message}")
}

/// What reading the reboot keys found.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Found {
    /// At least one of the keys exists: a reboot is pending.
    Pending,
    /// No key exists and every key could be read.
    None,
    /// No key exists and a key could not be read, with the first error.
    Unreadable(String),
}

/// Says the reboot line through `console`: the pending line on stdout when either key exists, even when another key
/// could not be read, or the failure line on stderr when none exists and a key could not be read; nothing when no key
/// exists and every key could be read. Nothing here fails the preflight or changes its status.
pub(crate) fn say(seams: &BoxSeams, console: &mut Console) {
    match found(&reads(seams)) {
        Found::Pending => stamping::out(console, REBOOT_PENDING),
        Found::None => {}
        Found::Unreadable(message) => stamping::err(console, &reboot_failure(&message)),
    }
}

/// The reboot keys a preflight reads, each its existence or why it could not be read: the seam's key under
/// `HKEY_CURRENT_USER` when it names one; else the machine's two keys in a build without the test seams; none in a
/// build with them, so no case reads the builder's own reboot state.
fn reads(seams: &BoxSeams) -> Vec<Result<bool, String>> {
    match &seams.reboot_key {
        Some(key) => vec![exists(Hive::CurrentUser, key)],
        None if cfg!(feature = "test-seams") => Vec::new(),
        None => REBOOT_KEYS.iter().map(|key| exists(Hive::LocalMachine64, key)).collect(),
    }
}

/// Whether the key `path` under `hive` exists, or why it could not be read.
fn exists(hive: Hive, path: &str) -> Result<bool, String> {
    gate_win32::registry_subkeys(hive, path, "", 0)
        .map(|subkeys| subkeys.is_some())
        .map_err(|error| error.to_string())
}

/// What the read results `results` say: pending when any key exists, else the first error when any read failed, else
/// none.
fn found(results: &[Result<bool, String>]) -> Found {
    if results.iter().any(|result| matches!(result, Ok(true))) {
        return Found::Pending;
    }
    match results.iter().find_map(|result| result.as_ref().err()) {
        Some(message) => Found::Unreadable(message.clone()),
        None => Found::None,
    }
}

#[cfg(test)]
mod tests {
    use super::{Found, REBOOT_PENDING, found, reboot_failure};

    /// The two lines the box says of a builder's reboot, byte for byte: the pending line on stdout, which the client
    /// matches whole, and the failure line on stderr when a key cannot be read.
    #[test]
    fn the_reboot_lines_are_the_bytes_the_box_says() {
        assert_eq!(REBOOT_PENDING, "gate: remote reboot pending");
        assert_eq!(
            reboot_failure("the key fell over"),
            "gate: remote could not read the reboot keys: the key fell over"
        );
    }

    #[test]
    fn a_reboot_is_pending_when_either_key_exists() {
        assert_eq!(found(&[Ok(true), Ok(false)]), Found::Pending);
        assert_eq!(found(&[Ok(false), Ok(true)]), Found::Pending);
        assert_eq!(found(&[Ok(true), Ok(true)]), Found::Pending);
    }

    #[test]
    fn no_reboot_key_says_nothing() {
        assert_eq!(found(&[Ok(false), Ok(false)]), Found::None);
        assert_eq!(
            found(&[]),
            Found::None,
            "a build with the test seams and no seam key reads none and says nothing"
        );
    }

    #[test]
    fn an_unreadable_reboot_key_is_said_when_none_is_found() {
        assert_eq!(
            found(&[Ok(false), Err("access denied".to_owned())]),
            Found::Unreadable("access denied".to_owned())
        );
        assert_eq!(
            found(&[Err("first".to_owned()), Err("second".to_owned()), Ok(false)]),
            Found::Unreadable("first".to_owned()),
            "the first error is the one said"
        );
    }

    #[test]
    fn a_found_key_wins_over_an_unreadable_one() {
        assert_eq!(found(&[Err("access denied".to_owned()), Ok(true)]), Found::Pending);
        assert_eq!(found(&[Ok(true), Err("access denied".to_owned())]), Found::Pending);
    }
}
