//! The shard a duration key falls in, and the store read for one command.
//!
//! A key's shard comes from its text without the place, so the histories a command has here and on every builder are in the
//! same shards, and a reader asks for the key of one place to get them all.

use std::fmt;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::durations::{DurationKey, StoreRead, placed_key, read_all_shards};

/// One of the 256 parts the duration keys fall in, shown as two lower-case hex digits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Shard(u8);

impl Shard {
    /// The shard of `text`, a key's whole text without its place: the first byte of its SHA-256, which shows as the first two
    /// hex digits of its [`root_hash`](crate::root_hash).
    pub(crate) fn of(text: &str) -> Shard {
        Shard(Sha256::digest(text.as_bytes())[0])
    }
}

impl fmt::Display for Shard {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:02x}", self.0)
    }
}

/// Reads the histories `root`'s store holds of the command of `key`, its exact and its family key under every place, taking
/// no lock: a current store of those keys alone, one without any for a command it does not know, or why the store cannot be
/// used, as [`read_all_shards`] says it.
#[must_use]
pub fn read_store(root: &Path, key: &DurationKey) -> StoreRead {
    let mut read = read_all_shards(root);
    if let StoreRead::Current(store) = &mut read {
        store.retain_keys(|name| key.texts().iter().any(|text| is_placed(name, text)));
    }
    read
}

/// How many characters of its hash a cut key ends with.
const HASH_CHARS: usize = 8;

/// Whether the finished key `name` is that of `text`, a key's whole text without its place, under some place: `local`, or
/// `remote:` and a build box. A cut key is told by its hash, once what it keeps of its text matches.
fn is_placed(name: &str, text: &str) -> bool {
    name.match_indices(':').any(|(at, _)| {
        let (place, rest) = (&name[..at], &name[at + 1..]);
        let is_place = place == "local" || place.starts_with("remote:");
        let kept = rest.len().checked_sub(HASH_CHARS).and_then(|end| rest.get(..end));
        let is_cut = || kept.is_some_and(|kept| text.starts_with(kept)) && placed_key(place, text) == name;
        is_place && (rest == text || is_cut())
    })
}
