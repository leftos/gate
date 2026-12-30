//! A case's durations store as its files hold it: read whole, seeded, ruined and removed, so no case knows the files' layout.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::support::Case;

/// The store's file under a state root.
pub(crate) const STORE_FILE: &str = "durations.json";

/// The path of the store under the state root `root`, as the gate's lines name it.
pub(crate) fn store_path(root: &Path) -> PathBuf {
    root.join(STORE_FILE)
}

/// The whole store `case`'s gates wrote, its histories by key under `keys`; `None` when there is none.
pub(crate) fn store(case: &Case) -> Option<Value> {
    match fs::read_to_string(store_path(&case.root())) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        read => Some(serde_json::from_str(&read.expect("the store can be read")).expect("the store is JSON")),
    }
}

/// The store of `case` as its bytes on disk read, whatever they hold.
pub(crate) fn store_text(case: &Case) -> String {
    fs::read_to_string(store_path(&case.root())).expect("the store reads")
}

/// Rewrites the store of `case` with what `edit` makes of its histories by key; what `edit` returned.
pub(crate) fn edit_store<T>(case: &Case, edit: impl FnOnce(&mut Map<String, Value>) -> T) -> T {
    let mut store = store(case).expect("the store was written");
    let edited = edit(store["keys"].as_object_mut().expect("the store holds its keys"));
    write_text(case, &store.to_string());
    edited
}

/// Leaves `case` a torn store, which does not parse.
pub(crate) fn ruin_store(case: &Case) {
    write_text(case, r#"{"v":1,"keyVersion":1,"keys":{"#);
}

/// Leaves `case` an empty store of a newer build's key version.
pub(crate) fn write_newer_store(case: &Case) {
    write_text(case, r#"{"v":1,"keyVersion":999,"keys":{}}"#);
}

/// Leaves `case` an empty store of an older build's key version.
pub(crate) fn write_older_store(case: &Case) {
    write_text(case, r#"{"v":1,"keyVersion":0,"keys":{}}"#);
}

/// Removes the store of `case`.
pub(crate) fn remove_store(case: &Case) {
    fs::remove_file(store_path(&case.root())).expect("the store can be removed");
}

fn write_text(case: &Case, text: &str) {
    fs::write(store_path(&case.root()), text).expect("the store can be written");
}
