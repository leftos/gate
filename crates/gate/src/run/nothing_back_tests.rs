//! Tests of the nothing-back record's removal.

use std::fs;

use gate_router::build_settings;
use gate_state::v1;

use gate_state::StateRoot;

use super::no_build_record::{remove_if_still_same, remove_nothing_back};
use crate::console::Console;

/// A record a build of another configuration rewrote after the clear was decided is kept; one that still stands
/// for the clearing build's settings is removed.
#[test]
fn a_nothing_back_record_rewritten_since_the_clear_was_decided_is_kept() {
    let folder = crate::test_support::temp_dir().join(format!("gate-nothing-back-recheck-{}", std::process::id()));
    fs::create_dir_all(&folder).expect("the folder can be made");
    let path = folder.join("k.nothing-back");
    let record = v1::NothingBackRecord {
        host: "builder".to_owned(),
        configuration: Some("Debug".to_owned()),
        framework: None,
        runtime: None,
        built: Vec::new(),
    };
    v1::write_nothing_back(&path, &record).expect("the record can be written");
    let settings = |configuration: &str| build_settings(&["dotnet", "build", "-c", configuration].map(str::to_owned));

    remove_if_still_same(&path, &settings("Release"), &mut Console::new());
    let kept = path.exists();
    remove_if_still_same(&path, &settings("Debug"), &mut Console::new());

    assert!(kept, "a record of another configuration is kept");
    assert!(!path.exists(), "a record of the same settings is removed");
    fs::remove_dir_all(&folder).expect("the folder can be removed");
}

/// The clear both nothing-back sites make under the records lock: decided against a Release record, it keeps the
/// Debug record another run wrote since.
#[test]
fn a_nothing_back_clear_decided_before_a_rewrite_keeps_the_rewritten_record() {
    let folder = crate::test_support::temp_dir().join(format!("gate-nothing-back-clear-{}", std::process::id()));
    fs::create_dir_all(&folder).expect("the folder can be made");
    let state = StateRoot::new(&folder.to_string_lossy(), None);
    let path = folder.join("k.nothing-back");
    let record = v1::NothingBackRecord {
        host: "builder".to_owned(),
        configuration: Some("Debug".to_owned()),
        framework: None,
        runtime: None,
        built: Vec::new(),
    };
    v1::write_nothing_back(&path, &record).expect("the record can be written");
    let release = build_settings(&["dotnet", "build", "-c", "Release"].map(str::to_owned));

    remove_nothing_back(&state, (&path, "k"), &release, &mut Console::new());

    assert!(path.exists(), "the record rewritten since the clear was decided is kept");
    fs::remove_dir_all(&folder).expect("the folder can be removed");
}
