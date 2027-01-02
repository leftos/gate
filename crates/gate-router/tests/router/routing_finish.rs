//! What `gate remote move --finish` takes from the PC's routing file: the keys it holds of a repo, and the removal of
//! every entry the repo's own file replaces.

use gate_router::routing_file::ListKind;
use gate_router::{BuilderOs, Config, ListKey, remote_keys, remove_repo_lists};

/// A file indented with tabs that holds every kind for `gate`, `builders` entries with lists of their own, and another
/// repo's entries.
const EVERY_KIND: &str = r#"{
	"host": "builder@example",
	"repos": {
		"gate": [
			"cargo test*",
			"cargo build*"
		],
		"other": [
			"x*"
		]
	},
	"builders": [
		{
			"host": "one@example",
			"os": "windows",
			"repos": {
				"Gate": [
					"cargo test*"
				]
			},
			"first": {
				"gate": [
					"cargo*"
				]
			},
			"outputs": {
				"gate": [
					"bin/**"
				]
			}
		}
	],
	"inputs": {
		"gate": [
			"data/**"
		],
		"other": [
			"assets/**"
		]
	},
	"outputs": {
		"gate": [
			"target/**"
		]
	},
	"failureOutputs": {
		"gate": [
			"logs/**"
		]
	},
	"noOutputs": {
		"gate": [
			"cargo clippy*"
		]
	},
	"carriedFolders": {
		"gate": [
			"shots/*"
		]
	},
	"sendBuild": [
		"other",
		"gate"
	],
	"requireSiblings": [
		"gate"
	],
	"first": {
		"gate": [
			"cargo*"
		]
	},
	"repoRouting": {
		"gate": [
			"patterns"
		]
	}
}
"#;

/// [`EVERY_KIND`] with `gate`'s entries taken out.
const WITHOUT: &str = r#"{
	"host": "builder@example",
	"repos": {
		"other": [
			"x*"
		]
	},
	"builders": [
		{
			"host": "one@example",
			"os": "windows",
			"repos": {},
			"first": {
				"gate": [
					"cargo*"
				]
			},
			"outputs": {
				"gate": [
					"bin/**"
				]
			}
		}
	],
	"inputs": {
		"other": [
			"assets/**"
		]
	},
	"outputs": {},
	"failureOutputs": {},
	"noOutputs": {},
	"carriedFolders": {},
	"sendBuild": [
		"other"
	],
	"requireSiblings": [],
	"first": {
		"gate": [
			"cargo*"
		]
	},
	"repoRouting": {
		"gate": [
			"patterns"
		]
	}
}
"#;

#[test]
fn every_entry_the_repos_file_replaces_goes_and_the_rest_stays_as_it_stood() {
    let edited = remove_repo_lists(EVERY_KIND, "GATE").expect("the file can be edited");

    assert!(edited.changed);
    assert_eq!(edited.text, WITHOUT);
    assert_eq!(
        edited.lines,
        [
            "remote: repos.gate: removed (2)",
            "remote: builders[0].repos.Gate: removed (1)",
            "remote: inputs.gate: removed (1)",
            "remote: outputs.gate: removed (1)",
            "remote: failureOutputs.gate: removed (1)",
            "remote: noOutputs.gate: removed (1)",
            "remote: carriedFolders.gate: removed (1)",
            "remote: sendBuild: - gate",
            "remote: requireSiblings: - gate",
        ]
    );
    Config::parse(&edited.text).expect("a builders entry that lists no repo is still read");
}

#[test]
fn a_repo_with_nothing_leaves_the_text_as_it_is() {
    let edited = remove_repo_lists(EVERY_KIND, "absent").expect("the file can be edited");

    assert!(!edited.changed);
    assert_eq!(edited.text, EVERY_KIND);
    assert_eq!(edited.lines, Vec::<String>::new());
}

#[test]
fn a_byte_order_mark_and_crlf_are_kept() {
    let crlf = format!("\u{feff}{}", EVERY_KIND.replace('\n', "\r\n"));

    let edited = remove_repo_lists(&crlf, "gate").expect("the file can be edited");

    assert_eq!(edited.text, format!("\u{feff}{}", WITHOUT.replace('\n', "\r\n")));
}

/// The names of the keys, as the lines name them.
fn names(keys: &[ListKey]) -> Vec<&'static str> {
    keys.iter().map(|key| key.name()).collect()
}

#[test]
fn the_keys_held_are_the_ones_a_move_would_write() {
    let keys = remote_keys(EVERY_KIND, "GATE").expect("the keys can be read");

    assert_eq!(
        names(&keys),
        [
            "inputs",
            "outputs",
            "failureOutputs",
            "noOutputs",
            "carriedFolders",
            "sendBuild",
            "requireSiblings",
            "patterns.windows",
        ]
    );
    assert_eq!(
        keys.last(),
        Some(&ListKey {
            kind: ListKind::Patterns,
            os: Some(BuilderOs::Windows),
        })
    );
}

#[test]
fn a_repo_with_nothing_holds_no_key() {
    assert_eq!(remote_keys(EVERY_KIND, "absent").expect("the keys can be read"), []);
}

#[test]
fn lists_of_one_system_that_differ_give_one_key() {
    let differ = r#"{"host": "builder@example", "repos": {"gate": ["a*"]},
        "builders": [{"host": "one@example", "os": "windows", "repos": {"gate": ["b*"]}},
            {"host": "two@example", "os": "macos", "root": "/srv/gate", "repos": {"gate": ["c*"]}}]}"#;

    let keys = remote_keys(differ, "gate").expect("the keys can be read");

    assert_eq!(names(&keys), ["patterns.windows", "patterns.macos"]);
}
