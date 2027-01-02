//! The text of a repo's own routing declaration made from what the PC's routing file has for the repo: what is written,
//! what an existing file keeps, and what refuses the move.

use gate_router::routing_file::{ListKind, read_lists};
use gate_router::{Moved, MovedKey, MovedValue, move_lists};
use serde_json::{Value, json};

/// The comment a new file starts with.
const HEADER: &str = "# What gate routes for this repo, and what a routed run sends and brings back.\n\n";

/// A routing file whose sections beside `host` are those of `sections`, `repos` empty when it has none.
fn remote(sections: Value) -> String {
    let mut file = json!({ "host": "builder@example", "repos": {} });
    let Value::Object(sections) = sections else {
        unreachable!("the sections are an object")
    };
    file.as_object_mut().expect("the file is an object").extend(sections);
    file.to_string()
}

/// A `builders` entry `host` of the system `os` listing `gate` with `patterns`, not routed.
fn builder(host: &str, os: &str, patterns: &[&str]) -> Value {
    let root = if os == "macos" { "/m" } else { "C:\\m" };
    json!({ "host": host, "os": os, "root": root, "routed": false, "repos": { "gate": patterns } })
}

fn moved(sections: Value, own: Option<&str>) -> Moved {
    move_lists(&remote(sections), "gate", own.map(str::as_bytes)).expect("the lists move")
}

/// The whole new text of the file.
fn text(sections: Value, own: Option<&str>) -> String {
    moved(sections, own).text.expect("the file gains a key")
}

fn refusal(sections: Value, own: Option<&str>) -> String {
    let refused = move_lists(&remote(sections), "gate", own.map(str::as_bytes));
    refused.expect_err("the move is refused").to_string()
}

/// Every kind of setting, for `gate`.
fn every_kind() -> Value {
    json!({
        "repos": { "gate": ["cargo test*", "cargo build*"], "other": ["x*"] },
        "inputs": { "gate": ["data/**"] },
        "outputs": { "gate": ["target/**"] },
        "failureOutputs": { "gate": ["dumps/*.dmp"] },
        "noOutputs": { "gate": ["cargo clippy*"] },
        "carriedFolders": { "gate": ["fixtures/*"] },
        "sendBuild": ["other", "gate"],
        "requireSiblings": ["gate"],
        "builders": [builder("mac@example", "macos", &["swift test*"])],
    })
}

/// The file [`every_kind`] makes.
const EVERY_KIND: &str = r#"# What gate routes for this repo, and what a routed run sends and brings back.

inputs = [
    "data/**",
]
outputs = [
    "target/**",
]
failureOutputs = [
    "dumps/*.dmp",
]
noOutputs = [
    "cargo clippy*",
]
carriedFolders = [
    "fixtures/*",
]
sendBuild = true
requireSiblings = true

[patterns]
windows = [
    "cargo test*",
    "cargo build*",
]
macos = [
    "swift test*",
]
"#;

#[test]
fn every_kind_makes_a_whole_file() {
    let moved = moved(every_kind(), None);

    assert_eq!(moved.text.as_deref(), Some(EVERY_KIND));
    assert_eq!(moved.kinds, ListKind::ALL);
    let keys: Vec<(&str, MovedValue)> = moved.keys.iter().map(|key| (key.name, key.value)).collect();
    assert_eq!(
        keys,
        [
            ("inputs", MovedValue::Entries(1)),
            ("outputs", MovedValue::Entries(1)),
            ("failureOutputs", MovedValue::Entries(1)),
            ("noOutputs", MovedValue::Entries(1)),
            ("carriedFolders", MovedValue::Entries(1)),
            ("sendBuild", MovedValue::True),
            ("requireSiblings", MovedValue::True),
            ("patterns.windows", MovedValue::Entries(2)),
            ("patterns.macos", MovedValue::Entries(1)),
        ]
    );
    assert!(moved.keys.iter().all(|key| !key.present));
}

#[test]
fn a_repo_with_no_macos_list_gets_no_macos_key() {
    let moved = moved(json!({ "repos": { "gate": ["cargo test*"] } }), None);

    let expected = format!("{HEADER}[patterns]\nwindows = [\n    \"cargo test*\",\n]\n");
    assert_eq!(moved.text, Some(expected));
    assert_eq!(moved.kinds, [ListKind::Patterns]);
}

#[test]
fn an_empty_list_is_written_empty() {
    assert_eq!(text(json!({ "outputs": { "gate": [] } }), None), format!("{HEADER}outputs = []\n"));
}

#[test]
fn sections_and_repo_names_match_in_any_letter_case() {
    let sections = json!({ "Outputs": { "GATE": ["bin/**"] }, "SENDBUILD": ["Gate"] });

    assert_eq!(
        text(sections, None),
        format!("{HEADER}outputs = [\n    \"bin/**\",\n]\nsendBuild = true\n")
    );
}

#[test]
fn two_equal_macos_lists_make_one_and_two_that_differ_are_refused() {
    let builders = |second: &[&str]| {
        json!({ "builders": [
            builder("one@example", "macos", &["a*", "b*"]),
            builder("two@example", "macos", second),
        ] })
    };

    assert_eq!(
        text(builders(&["a*", "b*"]), None),
        format!("{HEADER}[patterns]\nmacos = [\n    \"a*\",\n    \"b*\",\n]\n")
    );
    assert_eq!(
        refusal(builders(&["b*", "a*"]), None),
        "builders[0].repos.gate and builders[1].repos.gate differ, and the file holds one list for macos; make them equal first"
    );
}

#[test]
fn a_windows_builder_s_list_that_differs_from_the_top_level_one_is_refused() {
    let sections = json!({
        "repos": { "gate": ["cargo test*"] },
        "builders": [builder("mac@example", "macos", &["m*"]), builder("one@example", "windows", &["x*"])],
    });

    assert_eq!(
        refusal(sections, None),
        "repos.gate and builders[1].repos.gate differ, and the file holds one list for windows; make them equal first"
    );
}

#[test]
fn a_repo_the_file_has_nothing_of_is_refused() {
    let sections = json!({ "repos": { "other": ["x*"] }, "critical": { "gate": ["y*"] }, "sendBuild": ["other"] });

    assert_eq!(refusal(sections, None), "remote.json has nothing of gate that its own file may hold");
}

#[test]
fn an_existing_file_keeps_its_text_and_gains_a_root_key_and_a_table() {
    let own = "# ours\n\ninputs = ['data/**'] # the maps\n# the end\n";
    let sections = json!({
        "inputs": { "gate": ["data/**"] },
        "outputs": { "gate": ["bin/**"] },
        "repos": { "gate": ["x*"] },
    });
    let expected =
        "# ours\n\ninputs = ['data/**'] # the maps\noutputs = [\n    \"bin/**\",\n]\n\n[patterns]\nwindows = [\n    \"x*\",\n]\n# the end\n";

    let moved = moved(sections.clone(), Some(own));
    assert_eq!(moved.text.as_deref(), Some(expected));
    let key = |name, present| MovedKey {
        name,
        value: MovedValue::Entries(1),
        present,
    };
    assert_eq!(moved.keys, [key("inputs", true), key("outputs", false), key("patterns.windows", false)]);
    assert_eq!(moved.kinds, [ListKind::Inputs, ListKind::Outputs, ListKind::Patterns]);

    let windows_ends = format!("\u{feff}{}", own.replace('\n', "\r\n"));
    let expected = format!("\u{feff}{}", expected.replace('\n', "\r\n"));
    assert_eq!(text(sections, Some(&windows_ends)), expected, "a byte order mark and CRLF stay");
}

#[test]
fn an_existing_patterns_table_gains_a_list_and_a_root_key_goes_above_it() {
    let own = format!("{HEADER}# what routes\n[patterns]\nwindows = ['x*'] # all\n");
    let sections = json!({
        "outputs": { "gate": [] },
        "repos": { "gate": ["x*"] },
        "builders": [builder("mac@example", "macos", &["m*"])],
    });

    assert_eq!(
        text(sections, Some(&own)),
        format!("{HEADER}outputs = []\n\n# what routes\n[patterns]\nwindows = ['x*'] # all\nmacos = [\n    \"m*\",\n]\n")
    );
}

#[test]
fn a_file_that_declares_every_key_has_no_new_text() {
    let moved = moved(every_kind(), Some(EVERY_KIND));

    assert_eq!(moved.text, None);
    assert!(moved.keys.iter().all(|key| key.present), "{:?}", moved.keys);
    assert_eq!(moved.kinds, ListKind::ALL);
}

#[test]
fn a_key_the_file_declares_otherwise_is_refused() {
    for (sections, own, key) in [
        (
            json!({ "outputs": { "gate": ["a/**", "b/**"] } }),
            "outputs = ['b/**', 'a/**']\n",
            "outputs",
        ),
        (json!({ "sendBuild": ["gate"] }), "sendBuild = false\n", "sendBuild"),
        (json!({ "repos": { "gate": ["x*"] } }), "patterns.windows = []\n", "patterns.windows"),
    ] {
        assert_eq!(
            refusal(sections, Some(own)),
            format!("the file already declares {key}, and not as remote.json has it; make them equal first")
        );
    }
}

#[test]
fn an_existing_file_with_a_problem_is_refused_with_it() {
    assert_eq!(
        refusal(json!({ "sendBuild": ["gate"] }), Some("inputs = ['']\n")),
        "the file has a problem: inputs[0] is empty"
    );
}

#[test]
fn what_the_file_may_not_declare_is_refused() {
    let many: Vec<String> = (0..65).map(|number| format!("x{number}*")).collect();

    assert_eq!(
        refusal(json!({ "repos": { "gate": many } }), None),
        "the file would have a problem: declares more than 64 patterns.windows"
    );
    assert_eq!(
        refusal(json!({ "inputs": { "gate": ["**/x"] } }), None),
        "the file would have a problem: inputs[0] holds a wildcard in its first name: \"**/x\""
    );
}

#[test]
fn an_entry_with_quotes_and_backslashes_reads_back_equal() {
    let pattern = r#"pwsh -c "it's" .\tools\*"#;

    let text = text(json!({ "repos": { "gate": [pattern] } }), None);

    let lists = read_lists(text.as_bytes()).expect("the file reads");
    let windows = lists.patterns.windows.expect("the file has Windows patterns");
    assert_eq!(windows.iter().map(gate_router::Pattern::as_str).collect::<Vec<_>>(), [pattern], "{text}");
}

#[test]
fn a_routing_file_that_cannot_be_used_for_the_repo_is_refused() {
    let sections = json!({ "repos": { "gate": ["x*"] }, "repoRouting": { "gate": "patterns" } });
    assert_eq!(refusal(sections, None), "repoRouting.\"gate\" is not an array of strings");

    let commented = "{ \"host\": \"builder@example\", \"repos\": {} } // mine";
    let refused = move_lists(commented, "gate", None).expect_err("a comment is refused");
    assert_eq!(
        refused.to_string(),
        "the file holds comments or trailing commas, which a rewrite would drop; edit it by hand"
    );
}
