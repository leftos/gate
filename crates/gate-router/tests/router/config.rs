//! The routing file. The reasons are the PowerShell gate's own (`remote.ps1`'s `Read-RemoteConfig`), each confirmed
//! by feeding the same text to it in `pwsh -NoProfile`, but for a host whose characters ssh or git would misread: that
//! refusal is this gate's own and was not confirmed against `pwsh`.

use std::path::Path;

use gate_router::routing_file::Kinds;
use gate_router::{Builder, BuilderOs, Config, InstalledLayout, Pattern, UserToolKind, builder_id, ignored_line};

fn reason(text: &str) -> String {
    Config::parse(text).expect_err("the file is unusable")
}

#[test]
fn a_good_file_gives_host_slots_patterns_and_outputs() {
    let config = Config::parse(
        r#"{"host": "builder-1", "slots": 3,
            "repos": {"gate": ["cargo test *", "cargo build*"], "other": []},
            "outputs": {"gate": ["target/**"]}}"#,
    )
    .expect("usable");
    assert_eq!(config.host(), "builder-1");
    assert_eq!(config.slots(), 3);
    let patterns: Vec<&str> = config.patterns("gate").expect("listed").iter().map(Pattern::as_str).collect();
    assert_eq!(patterns, ["cargo test *", "cargo build*"]);
    assert_eq!(config.patterns("other").expect("listed").len(), 0);
    assert!(config.patterns("missing").is_none());
    assert_eq!(config.own_outputs("gate"), Some(vec!["target/**".to_owned()]));
    assert_eq!(config.own_outputs("other"), None, "a repo outputs does not name has no list of its own");
}

#[test]
fn a_failure_outputs_entry_is_read_and_a_repo_it_does_not_name_has_none() {
    let config = Config::parse(
        r#"{"host": "builder-1", "repos": {"gate": [], "other": []},
            "outputs": {"gate": ["target/**"]},
            "failureOutputs": {"Gate": ["dumps/*.dmp", "**/*.crashreport.json"]}}"#,
    )
    .expect("usable");
    assert_eq!(config.failure_outputs("gate"), ["dumps/*.dmp", "**/*.crashreport.json"]);
    assert_eq!(config.failure_outputs("other"), Vec::<String>::new());
    assert_eq!(config.own_outputs("gate"), Some(vec!["target/**".to_owned()]), "outputs is its own list");
    assert_eq!(
        Config::parse(r#"{"host": "builder-1", "repos": {"gate": []}}"#)
            .expect("usable")
            .failure_outputs("gate"),
        Vec::<String>::new(),
        "absent, it has no defaults"
    );
}

#[test]
fn an_unusable_failure_outputs_entry_is_refused_as_an_outputs_entry_is() {
    let cases = [
        (
            r#"{"host": "bx", "repos": {"g": ["x"]}, "failureOutputs": []}"#,
            "failureOutputs must be a JSON object",
        ),
        (
            r#"{"host": "bx", "repos": {"g": ["x"]}, "failureOutputs": {"g": ["x", ""]}}"#,
            "failureOutputs.g[1] is not a non-empty string",
        ),
        (
            r#"{"host": "bx", "repos": {"g": ["x"]}, "failureOutputs": {"g": ["dumps/[x"]}}"#,
            "failureOutputs.g[0] is not a valid wildcard pattern",
        ),
        (
            r#"{"host": "bx", "repos": {"g": ["x"]}, "failureOutputs": {"g": ["dumps/[x]"]}}"#,
            "failureOutputs.g[0] is not a valid output glob: '[' and ']' are not allowed",
        ),
        (
            r#"{"host": "bx", "repos": {"g": ["x"]},
                "builders": [{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"g": ["x"]},
                              "failureOutputs": {"g": ["x]"]}}]}"#,
            "builders[0].failureOutputs.g[0] is not a valid output glob: '[' and ']' are not allowed",
        ),
    ];
    for (text, expected) in cases {
        assert_eq!(reason(text), expected, "{text}");
    }
}

#[test]
fn a_first_entry_is_read_at_the_top_level_and_per_builder() {
    let config = Config::parse(
        r#"{"host": "builder-1", "repos": {"gate": ["x*"]}, "first": {"Gate": ["x 1*"]},
            "builders": [{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"gate": ["x*"]},
                          "first": {"gate": ["x 2*", "x 3*"]}},
                         {"host": "win-2", "os": "windows", "repos": {"gate": ["x*"]}}]}"#,
    )
    .expect("usable");
    let texts = |alias: &str, repo: &str| {
        let builder = config.builder(alias).expect("a builder of the file");
        config
            .first_patterns(builder, repo)
            .map(|patterns| patterns.iter().map(Pattern::as_str).collect::<Vec<_>>())
    };
    assert_eq!(texts("builder-1", "gate"), Some(vec!["x 1*"]), "the top-level first is host's");
    assert_eq!(texts("mac-1", "GATE"), Some(vec!["x 2*", "x 3*"]), "an entry's own, its repo in any case");
    assert_eq!(texts("win-2", "gate"), None, "an entry without first has none");
    assert_eq!(texts("builder-1", "other"), None);
}

#[test]
fn an_unusable_first_entry_is_refused_as_a_repos_entry_is() {
    let cases = [
        (r#"{"host": "bx", "repos": {"g": ["x"]}, "first": []}"#, "first must be a JSON object"),
        (
            r#"{"host": "bx", "repos": {"g": ["x"]}, "first": {"g": "x"}}"#,
            "first.g is not an array of strings",
        ),
        (
            r#"{"host": "bx", "repos": {"g": ["x"]}, "first": {"g": ["x", 3]}}"#,
            "first.g[1] is not a non-empty string",
        ),
        (
            r#"{"host": "bx", "repos": {"g": ["x"]},
                "builders": [{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"g": ["x"]}, "first": {"g": [""]}}]}"#,
            "builders[0].first.g[0] is not a non-empty string",
        ),
    ];
    for (text, expected) in cases {
        assert_eq!(reason(text), expected, "{text}");
    }
    let repos_reason = reason(r#"{"host": "bx", "repos": {"g": "x"}}"#);
    assert_eq!(repos_reason, "repos.g is not an array of strings", "the same words as a bad repos");
}

#[test]
fn an_inputs_entry_is_read_and_a_repo_it_does_not_name_has_none() {
    let config = Config::parse(
        r#"{"host": "builder-1", "repos": {"gate": [], "other": []},
            "inputs": {"Gate": [".tmp/helper/**", "secrets.json"]}}"#,
    )
    .expect("usable");
    assert_eq!(config.inputs("gate"), [".tmp/helper/**", "secrets.json"]);
    assert_eq!(config.inputs("other"), Vec::<String>::new());
    assert_eq!(
        Config::parse(r#"{"host": "builder-1", "repos": {}}"#).expect("usable").inputs("gate"),
        Vec::<String>::new()
    );
}

#[test]
fn an_unusable_inputs_entry_is_refused_as_an_outputs_entry_is() {
    let cases = [
        (r#"{"host": "bx", "repos": {"g": ["x"]}, "inputs": []}"#, "inputs must be a JSON object"),
        (
            r#"{"host": "bx", "repos": {"g": ["x"]}, "inputs": {"g": "x"}}"#,
            "inputs.g is not an array of strings",
        ),
        (
            r#"{"host": "bx", "repos": {"g": ["x"]}, "inputs": {"g": ["x", ""]}}"#,
            "inputs.g[1] is not a non-empty string",
        ),
        (
            r#"{"host": "bx", "repos": {"g": ["x"]}, "inputs": {"g": ["x", 3]}}"#,
            "inputs.g[1] is not a non-empty string",
        ),
        (
            r#"{"host": "bx", "repos": {"g": ["x"]}, "inputs": {"g": ["[x]"]}}"#,
            "inputs.g[0] is not a valid input glob: '[' and ']' are not allowed",
        ),
        (
            r#"{"host": "bx", "repos": {"g": ["x"]}, "inputs": {"g": ["a", "x]"]}}"#,
            "inputs.g[1] is not a valid input glob: '[' and ']' are not allowed",
        ),
    ];
    let failures: Vec<String> = cases
        .iter()
        .filter_map(|(text, expected)| {
            let got = Config::parse(text).map(|_| ());
            (got != Err((*expected).to_owned())).then(|| format!("{text}: expected {expected:?}, got {got:?}"))
        })
        .collect();
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn keys_and_repo_names_match_in_any_letter_case() {
    let config = Config::parse(r#"{"HOST": "builder-1", "Slots": 2, "Repos": {"Gate": ["x"]}}"#).expect("usable");
    assert_eq!(config.host(), "builder-1");
    assert_eq!(config.slots(), 2);
    assert!(config.patterns("gate").is_some());
    assert!(config.patterns("GATE").is_some());
}

#[test]
fn unknown_keys_are_ignored() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"gate": []}, "extras": {"gate": 5}, "other": [1]}"#).expect("usable");
    assert_eq!(config.host(), "builder-1");
}

#[test]
fn a_byte_order_mark_is_skipped() {
    assert!(Config::parse("\u{feff}{\"host\": \"builder-1\", \"repos\": {}}").is_ok());
}

#[test]
fn slots_default_to_one_and_take_whole_numbers_one_to_sixteen() {
    let slots = |value: &str| Config::parse(&format!(r#"{{"host": "builder-1", "slots": {value}, "repos": {{}}}}"#)).map(|config| config.slots());
    assert_eq!(Config::parse(r#"{"host": "builder-1", "repos": {}}"#).expect("usable").slots(), 1);
    assert_eq!(slots("1"), Ok(1));
    assert_eq!(slots("16"), Ok(16));
    assert_eq!(slots("2.0"), Ok(2));
    assert_eq!(slots("1e1"), Ok(10));
    let refused = Err("slots must be a whole number 1 to 16".to_owned());
    for value in ["0", "17", "2.5", "-1", "\"2\"", "null", "true", "[2]"] {
        assert_eq!(slots(value), refused, "slots {value}");
    }
}

#[test]
fn each_unusable_file_gives_the_powershell_reason() {
    let cases = [
        ("", "not a JSON object"),
        ("   ", "not a JSON object"),
        ("[]", "not a JSON object"),
        ("\"x\"", "not a JSON object"),
        ("null", "not a JSON object"),
        ("{}", "host is missing"),
        (r#"{"host": 1}"#, "host must be a non-empty string"),
        (r#"{"host": ""}"#, "host must be a non-empty string"),
        (r#"{"host": "bx"}"#, "repos is missing"),
        (r#"{"host": "bx", "repos": []}"#, "repos must be a JSON object"),
        (r#"{"host": "bx", "repos": {"g": "x"}}"#, "repos.g is not an array of strings"),
        (r#"{"host": "bx", "repos": {"g": null}}"#, "repos.g is not an array of strings"),
        (r#"{"host": "bx", "repos": {"g": {}}}"#, "repos.g is not an array of strings"),
        (r#"{"host": "bx", "repos": {"g": ["x", ""]}}"#, "repos.g[1] is not a non-empty string"),
        (r#"{"host": "bx", "repos": {"g": ["x", 3]}}"#, "repos.g[1] is not a non-empty string"),
        (r#"{"host": "bx", "repos": {"g": [["x"]]}}"#, "repos.g[0] is not a non-empty string"),
        (r#"{"host": "bx", "repos": {"g": ["[x"]}}"#, "repos.g[0] is not a valid wildcard pattern"),
        (r#"{"host": "bx", "repos": {"g": ["x"]}, "outputs": []}"#, "outputs must be a JSON object"),
        (
            r#"{"host": "bx", "repos": {"g": ["x"]}, "outputs": {"g": ["[x]"]}}"#,
            "outputs.g[0] is not a valid output glob: '[' and ']' are not allowed",
        ),
        (
            r#"{"host": "bx", "Host": "c", "repos": {}}"#,
            "Cannot convert the JSON string because it contains keys with different casing. Please use the -AsHashTable \
             switch instead. The key that was attempted to be added to the existing key 'host' was 'Host'.",
        ),
        (
            r#"{"host": "bx", "repos": {"a": ["x"], "A": ["y"]}}"#,
            "Cannot convert the JSON string because it contains keys with different casing. Please use the -AsHashTable \
             switch instead. The key that was attempted to be added to the existing key 'a' was 'A'.",
        ),
    ];
    let failures: Vec<String> = cases
        .iter()
        .filter_map(|(text, expected)| {
            let got = Config::parse(text).map(|_| ());
            (got != Err((*expected).to_owned())).then(|| format!("{text}: expected {expected:?}, got {got:?}"))
        })
        .collect();
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn text_that_is_not_json_names_the_conversion_failure() {
    for text in ["{", r#"{"host": "bx", "repos": {}} x"#] {
        assert!(reason(text).starts_with("Conversion from JSON failed with error: "), "{text}");
    }
}

fn pattern_texts(config: &Config, repo: &str) -> Vec<String> {
    config
        .patterns(repo)
        .expect("listed")
        .iter()
        .map(|pattern| pattern.as_str().to_owned())
        .collect()
}

#[test]
fn a_line_comment_is_skipped() {
    let config = Config::parse("// the builder\n{\"host\": \"builder-1\", // its alias\n \"repos\": {\"g\": [\"x\"]}} // end").expect("usable");
    assert_eq!(config.host(), "builder-1");
    assert_eq!(pattern_texts(&config, "g"), ["x"]);
}

#[test]
fn a_block_comment_is_skipped() {
    let config = Config::parse("/* routing */ {\"host\": /* the\n builder */ \"builder-1\", \"slots\":/**/2, \"repos\": {}}").expect("usable");
    assert_eq!(config.host(), "builder-1");
    assert_eq!(config.slots(), 2);
}

#[test]
fn a_trailing_comma_in_an_object_is_accepted() {
    let config = Config::parse("{\"host\": \"builder-1\", \"repos\": {\"g\": [\"x\"],},\n}").expect("usable");
    assert_eq!(config.host(), "builder-1");
    assert_eq!(pattern_texts(&config, "g"), ["x"]);
}

#[test]
fn a_trailing_comma_in_an_array_even_before_a_comment_is_accepted() {
    let config = Config::parse("{\"host\": \"builder-1\", \"repos\": {\"g\": [\"x\", \"y\", // last\n /* really */ ]}}").expect("usable");
    assert_eq!(pattern_texts(&config, "g"), ["x", "y"]);
}

#[test]
fn comment_and_comma_marks_inside_a_string_are_left_untouched() {
    let config = Config::parse(
        "{\"host\": \"builder-1\", \"repos\": {\"g\": [\"a,}\", \"x /* y */\", \"q,]\", \"e\\\\\", \"b\\\"//c\"], // after an escaped backslash\n}}",
    )
    .expect("usable");
    assert_eq!(config.host(), "builder-1");
    assert_eq!(pattern_texts(&config, "g"), ["a,}", "x /* y */", "q,]", "e\\", "b\"//c"]);
}

#[test]
fn single_quoted_strings_are_refused() {
    let reason = reason("{'host': 'builder-1', 'repos': {}}");
    assert!(reason.starts_with("Conversion from JSON failed with error: "), "{reason}");
}

#[test]
fn a_repeated_key_in_one_letter_case_keeps_the_last_value() {
    let config = Config::parse(r#"{"host": "bx", "host": "cx", "repos": {}}"#).expect("usable");
    assert_eq!(config.host(), "cx");
}

#[test]
fn the_ignored_line_names_the_file_and_the_reason() {
    assert_eq!(
        ignored_line(Path::new("remote.json"), "host is missing"),
        "gate: ignored remote.json: host is missing; running locally"
    );
}

/// A usable routing file but for its `host`, set to the JSON text `host_json`, which may hold escapes.
fn host_file(host_json: &str) -> String {
    format!(r#"{{"host": "{host_json}", "repos": {{}}}}"#)
}

#[test]
fn a_host_that_is_not_an_ssh_alias_or_user_at_host_is_refused() {
    let refused = Err::<(), String>("host must be an ssh alias or user@host of letters, digits, '.', '_' and '-', not starting with '-'".to_owned());
    // A JSON string cannot hold a raw control character, so each form that is one is written as its JSON escape.
    let forms = [
        ("-oProxyCommand=x", "a leading dash"),
        ("a b", "a space"),
        (r"a\tb", "a tab"),
        (r"a\nb", "a line break"),
        (r"a\u0007b", "a control character"),
        (r"a\u00a0b", "a no-break space"),
        ("user@-x", "a host part starting with a dash"),
        (r"a\u200bb", "a zero-width space"),
        (r"a\u202eb", "a right-to-left override"),
        (r"a\ufeffb", "a byte order mark"),
        (r#"a\"b"#, "a quote"),
        ("a%b", "a percent sign"),
        ("a;b", "a semicolon"),
        ("$(x)", "a command substitution"),
        ("host:22", "a host and a port"),
        ("a/b", "a slash"),
        ("[::1]", "an IPv6 address"),
        ("@host", "an empty user"),
        ("user@", "an empty host"),
        ("a@b@c", "two at signs"),
    ];
    let failures: Vec<String> = forms
        .iter()
        .filter_map(|(host, what)| {
            let got = Config::parse(&host_file(host)).map(|_| ());
            (got != refused).then(|| format!("{what} ({host}): expected {refused:?}, got {got:?}"))
        })
        .collect();
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn the_host_allowlist_refuses_one_letter_which_git_would_read_as_a_drive() {
    let refused = Err::<(), String>("host must not be a single letter, which a git host:path URL reads as a drive".to_owned());
    for host in ["b", "Z"] {
        assert_eq!(Config::parse(&host_file(host)).map(|_| ()), refused, "{host}");
    }
    for host in ["user@b", "b1", "7"] {
        let config = Config::parse(&host_file(host)).expect("usable");
        assert_eq!(config.host(), host, "{host} reads as no drive");
    }
}

#[test]
fn hosts_adds_builders_after_host() {
    let config = Config::parse(r#"{"host": "builder-1", "Hosts": ["builder-2", "user@build-box.lan"], "repos": {}}"#).expect("usable");
    assert_eq!(config.host(), "builder-1", "routing keeps the one host");
    assert_eq!(
        config.builders(),
        Ok(["builder-1", "builder-2", "user@build-box.lan"].map(String::from).as_slice())
    );
}

#[test]
fn a_hosts_entry_equal_to_host_is_skipped() {
    let config = Config::parse(r#"{"host": "builder-1", "hosts": ["BUILDER-1", "b2", "B2", "b3"], "repos": {}}"#).expect("usable");
    assert_eq!(
        config.builders(),
        Ok(["builder-1", "b2", "b3"].map(String::from).as_slice()),
        "an entry equal to an earlier one in any letter case is skipped"
    );
}

#[test]
fn a_bad_hosts_entry_ignores_the_file() {
    let cases = [
        (
            r#"["b2", "z"]"#,
            "hosts entries must not be a single letter, which a git host:path URL reads as a drive",
        ),
        (
            r#"["a b"]"#,
            "hosts entries must each be an ssh alias or user@host of letters, digits, '.', '_' and '-', not starting with '-'",
        ),
        (
            r#"["-oProxyCommand=x"]"#,
            "hosts entries must each be an ssh alias or user@host of letters, digits, '.', '_' and '-', not starting with '-'",
        ),
        (r#"["b2", ""]"#, "hosts entries must each be a non-empty string"),
        ("[3]", "hosts entries must each be a non-empty string"),
    ];
    let failures: Vec<String> = cases
        .iter()
        .filter_map(|(hosts, expected)| {
            let config = Config::parse(&format!(r#"{{"host": "builder-1", "hosts": {hosts}, "repos": {{}}}}"#)).expect("usable for routing");
            let got = config.builders().map(<[String]>::to_vec);
            (got != Err(*expected)).then(|| format!("{hosts}: expected {expected:?}, got {got:?}"))
        })
        .collect();
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn hosts_that_is_not_an_array_ignores_the_file() {
    for hosts in [r#""builder-2""#, "{}", "null", "2"] {
        let config = Config::parse(&format!(r#"{{"host": "builder-1", "hosts": {hosts}, "repos": {{}}}}"#)).expect("usable for routing");
        assert_eq!(config.builders(), Err("hosts must be an array of strings"), "{hosts}");
    }
}

#[test]
fn a_bad_hosts_value_leaves_routing_alone() {
    for hosts in [r#"["z"]"#, r#"["a b"]"#, "[3]", "null", r#""b2""#] {
        let config = Config::parse(&format!(
            r#"{{"host": "builder-1", "hosts": {hosts}, "slots": 2, "repos": {{"g": ["x"]}}}}"#
        ))
        .expect("routing reads the file whatever hosts holds");
        assert_eq!(config.host(), "builder-1", "{hosts}");
        assert_eq!(config.slots(), 2, "{hosts}");
        assert_eq!(pattern_texts(&config, "g"), ["x"], "{hosts}");
        assert!(config.builders().is_err(), "the push still refuses {hosts}");
    }
}

#[test]
fn no_hosts_means_host_alone() {
    let host = ["builder-1".to_owned()];
    let alone = Ok(host.as_slice());
    let config = Config::parse(&host_file("builder-1")).expect("usable");
    assert_eq!(config.builders(), alone);
    let config = Config::parse(r#"{"host": "builder-1", "hosts": [], "repos": {}}"#).expect("usable");
    assert_eq!(config.builders(), alone, "an empty hosts adds none");
}

/// The routing file listing `g` with `siblings` holding `value`.
fn siblings_file(value: &str) -> Config {
    Config::parse(&format!(
        r#"{{"host": "builder-1", "slots": 2, "repos": {{"g": ["x"]}}, "siblings": {value}}}"#
    ))
    .expect("routing reads the file whatever siblings holds")
}

#[test]
fn siblings_gives_each_repo_s_allowed_names_as_written() {
    let config = siblings_file(r#"{"Gate": ["yaat-server", "B.x"], "other": []}"#);
    let allowed = |repo: &str| config.allowed_siblings(repo).map(<[String]>::to_vec);
    assert_eq!(
        allowed("gate"),
        Ok(vec!["yaat-server".to_owned(), "B.x".to_owned()]),
        "the repo name in any case"
    );
    assert_eq!(allowed("other"), Ok(Vec::new()), "an empty list");
    assert_eq!(allowed("missing"), Ok(Vec::new()), "a repo it does not name");
    let none = Config::parse(r#"{"host": "builder-1", "repos": {}}"#).expect("usable");
    assert_eq!(none.allowed_siblings("gate"), Ok(&[][..]), "no siblings key allows none");
    let keyed = Config::parse(r#"{"host": "builder-1", "repos": {}, "SIBLINGS": {"gate": ["b"]}}"#).expect("usable");
    assert_eq!(keyed.allowed_siblings("gate"), Ok(&["b".to_owned()][..]), "the key in any case");
}

#[test]
fn a_bad_siblings_value_allows_none_and_leaves_routing_alone() {
    for (value, problem) in [
        (r#"["b"]"#, "siblings must be a JSON object"),
        ("null", "siblings must be a JSON object"),
        (r#""b""#, "siblings must be a JSON object"),
        (r#"{"g": "b"}"#, r#"siblings."g" is not an array of strings"#),
        (r#"{"g": {}}"#, r#"siblings."g" is not an array of strings"#),
        (r#"{"g": ["b", ""]}"#, r#"siblings."g"[1] is not a non-empty string"#),
        (r#"{"g": [3]}"#, r#"siblings."g"[0] is not a non-empty string"#),
        (r#"{"other": [null], "g": ["b"]}"#, r#"siblings."other"[0] is not a non-empty string"#),
        (
            r#"{"g": ["b", "x\\y"]}"#,
            r#"siblings."g"[1] is not a folder name the builder can lay out"#,
        ),
        (r#"{"g": [".."]}"#, r#"siblings."g"[0] is not a folder name the builder can lay out"#),
        (r#"{"\u001b[2J": 5}"#, r#"siblings."\u{1b}[2J" is not an array of strings"#),
    ] {
        let config = siblings_file(value);
        assert_eq!(config.allowed_siblings("g"), Err(problem), "{value}");
        assert_eq!(config.host(), "builder-1", "{value}");
        assert_eq!(config.slots(), 2, "{value}");
        assert_eq!(pattern_texts(&config, "g"), ["x"], "{value}");
    }
}

/// The routing file listing `g` with `repoRouting` holding `value`, its patterns read whatever that is.
fn routing_consent(value: &str) -> Config {
    let text = format!(r#"{{"host": "builder-1", "repos": {{"g": ["x"]}}, "repoRouting": {value}}}"#);
    let config = Config::parse(&text).expect("routing reads the file whatever repoRouting holds");
    assert_eq!(pattern_texts(&config, "g"), ["x"], "{value}");
    config
}

#[test]
fn repo_routing_lets_the_repos_it_names_declare_the_kinds_it_lists() {
    let none = Config::parse(r#"{"host": "builder-1", "repos": {}}"#).expect("usable");
    assert_eq!(none.repo_kinds("g"), Ok(kinds(false, false, false)), "no repoRouting key");
    for (value, allowed) in [
        (r#"{"g": ["inputs"]}"#, kinds(true, false, false)),
        (r#"{"G": ["inputs"]}"#, kinds(true, false, false)),
        (r#"{"g": ["outputs"]}"#, kinds(false, true, false)),
        (r#"{"g": ["failureOutputs"]}"#, kinds(false, false, true)),
        (r#"{"g": ["inputs", "outputs"]}"#, kinds(true, true, false)),
        (r#"{"g": ["failureOutputs", "outputs", "inputs"]}"#, kinds(true, true, true)),
        (r#"{"g": ["outputs", "outputs"]}"#, kinds(false, true, false)),
        (r#"{"other": ["inputs", "outputs"]}"#, kinds(false, false, false)),
        (r#"{"g": []}"#, kinds(false, false, false)),
        (r#"{"other": 3, "g": ["inputs"]}"#, kinds(true, false, false)),
    ] {
        assert_eq!(routing_consent(value).repo_kinds("g"), Ok(allowed), "{value}");
    }
}

/// The consent to each kind as given.
fn kinds(inputs: bool, outputs: bool, failure_outputs: bool) -> Kinds {
    Kinds {
        inputs,
        outputs,
        failure_outputs,
        ..Kinds::default()
    }
}

#[test]
fn a_bad_repo_routing_value_consents_to_nothing_and_leaves_routing_alone() {
    for (value, problem) in [
        (r#"["g"]"#, "repoRouting must be a JSON object"),
        ("null", "repoRouting must be a JSON object"),
        (r#"{"g": "inputs"}"#, r#"repoRouting."g" is not an array of strings"#),
        (
            r#"{"g": ["pattern"]}"#,
            r#"repoRouting."g"[0] is not a kind (inputs, outputs, failureOutputs, noOutputs, carriedFolders, sendBuild, patterns, requireSiblings)"#,
        ),
        (
            r#"{"g": ["inputs", "Inputs"]}"#,
            r#"repoRouting."g"[1] is not a kind (inputs, outputs, failureOutputs, noOutputs, carriedFolders, sendBuild, patterns, requireSiblings)"#,
        ),
        (
            r#"{"g": ["outputs", "failureoutputs", "inputs"]}"#,
            r#"repoRouting."g"[1] is not a kind (inputs, outputs, failureOutputs, noOutputs, carriedFolders, sendBuild, patterns, requireSiblings)"#,
        ),
        (r#"{"g": ["inputs", 3]}"#, r#"repoRouting."g"[1] is not a non-empty string"#),
        (r#"{"g": [""]}"#, r#"repoRouting."g"[0] is not a non-empty string"#),
    ] {
        assert_eq!(routing_consent(value).repo_kinds("g"), Err(problem), "{value}");
    }
}

/// A routing file whose `carriedFolders` is `value`, routing every command of `g`.
fn carried_folders_file(value: &str) -> Config {
    Config::parse(&format!(
        r#"{{"host": "builder-1", "slots": 2, "repos": {{"g": ["x"]}}, "carriedFolders": {value}}}"#
    ))
    .expect("routing reads the file whatever carriedFolders holds")
}

#[test]
fn carried_folders_gives_each_repo_s_folder_globs_as_written() {
    let config = carried_folders_file(r#"{"G": [".tmp/mocks/*-src", "fixtures/big?", "data"], "other": []}"#);
    let globs = |repo: &str| {
        config
            .carried_folders(repo)
            .map(|globs| globs.iter().map(|glob| glob.as_str().to_owned()).collect::<Vec<String>>())
    };
    assert_eq!(
        globs("g"),
        Ok(vec![".tmp/mocks/*-src".to_owned(), "fixtures/big?".to_owned(), "data".to_owned()]),
        "the repo name in any case"
    );
    assert_eq!(globs("other"), Ok(Vec::new()), "an empty list");
    assert_eq!(globs("missing"), Ok(Vec::new()), "a repo it does not name");
    let none = Config::parse(r#"{"host": "builder-1", "repos": {}}"#).expect("usable");
    assert_eq!(none.carried_folders("g"), Ok(&[][..]), "no carriedFolders key carries none");
    let keyed = Config::parse(r#"{"host": "builder-1", "repos": {}, "CARRIEDFOLDERS": {"g": ["a"]}}"#).expect("usable");
    assert_eq!(
        keyed
            .carried_folders("g")
            .map(|globs| globs.iter().map(|glob| glob.as_str().to_owned()).collect::<Vec<String>>()),
        Ok(vec!["a".to_owned()]),
        "the key in any case"
    );
}

#[test]
fn a_bad_carried_folders_value_carries_none_and_leaves_routing_alone() {
    let not_a_glob = |index: usize| {
        let rules = "names separated by /, * and ? within a name, no . or .. name and no **";
        format!(r#"carriedFolders."g"[{index}] is not a folder glob below the worktree root: {rules}"#)
    };
    let mut cases: Vec<(String, String)> = [
        (r#"["a"]"#, "carriedFolders must be a JSON object"),
        ("null", "carriedFolders must be a JSON object"),
        (r#"{"g": "a"}"#, r#"carriedFolders."g" is not an array of strings"#),
        (r#"{"g": {}}"#, r#"carriedFolders."g" is not an array of strings"#),
        (r#"{"g": ["a", ""]}"#, r#"carriedFolders."g"[1] is not a non-empty string"#),
        (r#"{"g": [3]}"#, r#"carriedFolders."g"[0] is not a non-empty string"#),
        (
            r#"{"other": [null], "g": ["a"]}"#,
            r#"carriedFolders."other"[0] is not a non-empty string"#,
        ),
    ]
    .into_iter()
    .map(|(value, problem)| (value.to_owned(), problem.to_owned()))
    .collect();
    for glob in [
        "/abs",
        r"C:/dev/x",
        r".tmp\\mocks",
        "../x",
        "a/../b",
        "./x",
        "a/.",
        "a//b",
        "a/",
        "**",
        "**/x",
        "a/**",
        "a/b**c",
        "a|b",
        "a`*b",
    ] {
        cases.push((format!(r#"{{"g": ["ok", "{glob}"]}}"#), not_a_glob(1)));
    }
    for (value, problem) in cases {
        let config = carried_folders_file(&value);
        assert_eq!(config.carried_folders("g"), Err(problem.as_str()), "{value}");
        assert_eq!(config.carried_folders("other"), Err(problem.as_str()), "the whole table: {value}");
        assert_eq!(config.host(), "builder-1", "{value}");
        assert_eq!(config.slots(), 2, "{value}");
        assert_eq!(pattern_texts(&config, "g"), ["x"], "{value}");
    }
}

/// A routing file whose `userTools` is `value`, routing every command of `g`.
fn user_tools_file(value: &str) -> Config {
    Config::parse(&format!(
        r#"{{"host": "builder-1", "slots": 2, "repos": {{"g": ["x"]}}, "userTools": {value}}}"#
    ))
    .expect("routing reads the file whatever userTools holds")
}

/// Each of `repo`'s user tools as its path and its command patterns' texts.
fn user_tool_texts(config: &Config, repo: &str) -> Result<Vec<(String, Vec<String>)>, String> {
    config
        .user_tools(repo)
        .map(|tools| {
            tools
                .iter()
                .map(|tool| {
                    (
                        tool.path.clone(),
                        tool.commands.iter().map(|pattern| pattern.as_str().to_owned()).collect(),
                    )
                })
                .collect()
        })
        .map_err(str::to_owned)
}

#[test]
fn user_tools_reads_each_repo_s_paths_and_command_patterns() {
    let config = user_tools_file(
        r#"{"g": [{"path": "~/.claude/tools/mock-three", "commands": ["pwsh -NoProfile -File tools?mock-shoot.ps1 *", "node *"]},
                  {"PATH": "~/tools/other", "Commands": ["x"]}],
            "other": []}"#,
    );
    assert_eq!(
        user_tool_texts(&config, "g"),
        Ok(vec![
            (
                "~/.claude/tools/mock-three".to_owned(),
                vec!["pwsh -NoProfile -File tools?mock-shoot.ps1 *".to_owned(), "node *".to_owned()]
            ),
            ("~/tools/other".to_owned(), vec!["x".to_owned()]),
        ])
    );
    assert_eq!(user_tool_texts(&config, "other"), Ok(Vec::new()), "an empty list");
    assert_eq!(user_tool_texts(&config, "missing"), Ok(Vec::new()), "a repo it does not name");
    let tools = config.all_user_tools().expect("usable");
    let repos: Vec<&str> = tools.iter().map(|(repo, _)| repo.as_str()).collect();
    assert_eq!(repos, ["g", "other"], "every repo, in file order");
    let pattern = &tools[0].1[0].commands[0];
    assert!(pattern.is_match(r"pwsh -NoProfile -File tools\mock-shoot.ps1 -Page x"));
    assert!(!pattern.is_match("pwsh -NoProfile -File tools/other.ps1 x"));
}

#[test]
fn a_file_with_no_user_tools_has_none_for_any_repo() {
    let none = Config::parse(r#"{"host": "builder-1", "repos": {"g": ["x"]}}"#).expect("usable");
    assert_eq!(none.user_tools("g").map(<[_]>::len), Ok(0));
    assert_eq!(none.all_user_tools().map(<[_]>::len), Ok(0));
}

#[test]
fn user_tools_with_a_path_holding_another_is_unusable() {
    let rows = [
        (
            r#"{"g": [{"path": "~/.claude", "commands": ["x"]}, {"path": "~/.claude/tools/x", "commands": ["x"]}]}"#,
            r#"userTools."g"[0].path "~/.claude" holds or is held by userTools."g"[1].path "~/.claude/tools/x""#,
        ),
        (
            r#"{"g": [{"path": "~/.claude/tools/x", "commands": ["x"]}], "h": [{"path": "~/.Claude/Tools", "commands": ["x"]}]}"#,
            r#"userTools."g"[0].path "~/.claude/tools/x" holds or is held by userTools."h"[0].path "~/.Claude/Tools""#,
        ),
    ];
    for (value, problem) in rows {
        let config = user_tools_file(value);
        assert_eq!(config.all_user_tools().map(<[_]>::len), Err(problem), "{value}");
        assert_eq!(config.user_tools("g").map(<[_]>::len), Err(problem), "{value}");
    }
}

#[test]
fn user_tools_naming_one_path_in_two_repos_is_usable() {
    let config = user_tools_file(
        r#"{"g": [{"path": "~/tools/a", "commands": ["x"]}, {"path": "~/tools/a", "commands": ["y"]}],
            "h": [{"path": "~/tools/a", "commands": ["x"]}, {"path": "~/tools/ab", "commands": ["x"]}]}"#,
    );
    assert_eq!(
        config.all_user_tools().map(<[_]>::len),
        Ok(2),
        "a path that only starts with another's text holds nothing"
    );
}

#[test]
fn user_tools_names_a_repo_case_insensitively() {
    let config = user_tools_file(r#"{"World-Of-Intrigue": [{"path": "~/a", "commands": ["x"]}]}"#);
    let expected = Ok(vec![("~/a".to_owned(), vec!["x".to_owned()])]);
    assert_eq!(user_tool_texts(&config, "world-of-intrigue"), expected);
    assert_eq!(user_tool_texts(&config, "WORLD-OF-INTRIGUE"), expected);
    let keyed = Config::parse(r#"{"host": "builder-1", "repos": {}, "USERTOOLS": {"g": [{"path": "~/a", "commands": ["x"]}]}}"#).expect("usable");
    assert_eq!(user_tool_texts(&keyed, "g"), expected, "the key in any case");
}

/// Each of `repo`'s user tools as its path and its kind.
fn user_tool_kinds(config: &Config, repo: &str) -> Result<Vec<(String, UserToolKind)>, String> {
    config
        .user_tools(repo)
        .map(|tools| tools.iter().map(|tool| (tool.path.clone(), tool.kind)).collect())
        .map_err(str::to_owned)
}

#[test]
fn a_user_tool_with_installed_godot_mcp_is_read_with_its_kind() {
    let config = user_tools_file(r#"{"g": [{"path": "~/AppData/Local/godot-mcp", "Installed": "godot-mcp", "commands": ["pwsh *"]}]}"#);
    assert_eq!(
        user_tool_kinds(&config, "g"),
        Ok(vec![(
            "~/AppData/Local/godot-mcp".to_owned(),
            UserToolKind::Installed(InstalledLayout::GodotMcp)
        )])
    );
    assert_eq!(
        user_tool_texts(&config, "g"),
        Ok(vec![("~/AppData/Local/godot-mcp".to_owned(), vec!["pwsh *".to_owned()])])
    );
}

#[test]
fn a_user_tool_with_no_installed_key_is_a_git_folder() {
    let config = user_tools_file(r#"{"g": [{"path": "~/tools/a", "commands": ["x"]}]}"#);
    assert_eq!(user_tool_kinds(&config, "g"), Ok(vec![("~/tools/a".to_owned(), UserToolKind::Git)]));
}

#[test]
fn a_user_tool_whose_installed_names_no_known_layout_makes_the_table_unusable() {
    let rows = [
        (
            r#"{"g": [{"path": "~/a", "installed": "other", "commands": ["x"]}]}"#,
            r#"userTools."g"[0].installed names no layout gate knows ("godot-mcp"): "other""#,
        ),
        (
            r#"{"g": [{"path": "~/a", "installed": 3, "commands": ["x"]}]}"#,
            r#"userTools."g"[0].installed names no layout gate knows ("godot-mcp"): 3"#,
        ),
        (
            r#"{"g": [{"path": "~/a", "installed": "godot-mcp", "commands": ["x"], "name": "a"}]}"#,
            r#"userTools."g"[0] is not an object with a path and commands"#,
        ),
    ];
    for (value, problem) in rows {
        let config = user_tools_file(value);
        assert_eq!(config.all_user_tools().map(<[_]>::len), Err(problem), "{value}");
        assert_eq!(config.user_tools("g").map(<[_]>::len), Err(problem), "{value}");
    }
}

#[test]
fn user_tools_naming_one_path_as_a_git_folder_and_as_an_installed_one_is_unusable() {
    let config = user_tools_file(
        r#"{"g": [{"path": "~/tools/a", "commands": ["x"]}],
            "h": [{"path": "~/tools/a", "installed": "godot-mcp", "commands": ["x"]}]}"#,
    );
    let problem = r#"userTools."g"[0].path "~/tools/a" is a git folder and userTools."h"[0].path "~/tools/a" an installed "godot-mcp" one"#;
    assert_eq!(config.all_user_tools().map(<[_]>::len), Err(problem));
    assert_eq!(config.user_tools("h").map(<[_]>::len), Err(problem));
}

#[test]
fn user_tools_with_one_bad_entry_is_unusable_as_a_whole() {
    let good = r#"{"path": "~/a", "commands": ["x"]}"#;
    let mut cases: Vec<(String, String)> = [
        (r#"["a"]"#.to_owned(), "userTools must be a JSON object".to_owned()),
        ("null".to_owned(), "userTools must be a JSON object".to_owned()),
        (r#"{"g": {}}"#.to_owned(), r#"userTools."g" is not an array"#.to_owned()),
        (r#"{"g": "a"}"#.to_owned(), r#"userTools."g" is not an array"#.to_owned()),
        (
            format!(r#"{{"g": [{good}, "a"]}}"#),
            r#"userTools."g"[1] is not an object with a path and commands"#.to_owned(),
        ),
        (
            r#"{"g": [{"path": "~/a"}]}"#.to_owned(),
            r#"userTools."g"[0] is not an object with a path and commands"#.to_owned(),
        ),
        (
            r#"{"g": [{"commands": ["x"]}]}"#.to_owned(),
            r#"userTools."g"[0] is not an object with a path and commands"#.to_owned(),
        ),
        (
            r#"{"g": [{"path": "~/a", "commands": ["x"], "name": "a"}]}"#.to_owned(),
            r#"userTools."g"[0] is not an object with a path and commands"#.to_owned(),
        ),
        (
            r#"{"g": [{"path": "~/a", "commands": []}]}"#.to_owned(),
            r#"userTools."g"[0].commands is not a non-empty array"#.to_owned(),
        ),
        (
            r#"{"g": [{"path": "~/a", "commands": "x"}]}"#.to_owned(),
            r#"userTools."g"[0].commands is not a non-empty array"#.to_owned(),
        ),
        (
            r#"{"g": [{"path": "~/a", "commands": ["x", ""]}]}"#.to_owned(),
            r#"userTools."g"[0].commands[1] is not a non-empty string"#.to_owned(),
        ),
        (
            r#"{"g": [{"path": "~/a", "commands": ["x", 3]}]}"#.to_owned(),
            r#"userTools."g"[0].commands[1] is not a non-empty string"#.to_owned(),
        ),
        (
            format!(r#"{{"other": [{good}], "g": [{{"path": "~/a", "commands": [null]}}]}}"#),
            r#"userTools."g"[0].commands[0] is not a non-empty string"#.to_owned(),
        ),
    ]
    .into_iter()
    .collect();
    for path in [
        ".claude/x",
        "~/",
        "~/a//b",
        "~/a/./b",
        "~/a/../b",
        r"~\\a",
        r"~/a\\b",
        "~/C:/a",
        r"~/a\nb",
        r"~/a\u0001b",
    ] {
        let written = path.replace(r"\\", r"\").replace(r"\n", "\n").replace(r"\u0001", "\u{1}");
        cases.push((
            format!(r#"{{"g": [{good}, {{"path": "{path}", "commands": ["x"]}}]}}"#),
            format!(r#"userTools."g"[1].path is not a home-relative folder (~/...): {written:?}"#),
        ));
    }
    for (value, problem) in cases {
        let config = user_tools_file(&value);
        assert_eq!(user_tool_texts(&config, "g"), Err(problem.clone()), "{value}");
        assert_eq!(user_tool_texts(&config, "other"), Err(problem.clone()), "the whole table: {value}");
        assert_eq!(config.all_user_tools().map(<[_]>::len), Err(problem.as_str()), "{value}");
        assert_eq!(config.host(), "builder-1", "{value}");
        assert_eq!(pattern_texts(&config, "g"), ["x"], "{value}");
    }
}

/// The routing file listing `g` with `warmup` holding `value`.
fn warmup_file(value: &str) -> Config {
    Config::parse(&format!(
        r#"{{"host": "builder-1", "slots": 2, "repos": {{"g": ["x"]}}, "siblings": {{"g": ["b"]}}, "warmup": {value}}}"#
    ))
    .expect("routing reads the file whatever warmup holds")
}

#[test]
fn no_warmup_key_consents_to_no_warm_up() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"g": ["x"]}}"#).expect("usable");

    assert_eq!(config.warmup_consented("g"), Ok(false));
}

#[test]
fn warmup_consents_to_each_repo_it_lists_in_any_letter_case() {
    let config = warmup_file(r#"["Yaat", "gate"]"#);

    assert_eq!(config.warmup_consented("yaat"), Ok(true), "the repo name in any case");
    assert_eq!(config.warmup_consented("GATE"), Ok(true), "the repo name in any case");
    assert_eq!(config.warmup_consented("g"), Ok(false), "a repo it does not list");
    assert_eq!(warmup_file("[]").warmup_consented("g"), Ok(false), "an empty list");
    let keyed = Config::parse(r#"{"host": "builder-1", "repos": {}, "WarmUp": ["g"]}"#).expect("usable");
    assert_eq!(keyed.warmup_consented("g"), Ok(true), "the key in any case");
}

#[test]
fn a_bad_warmup_value_consents_to_none_and_leaves_the_rest_of_the_file_alone() {
    for (value, problem) in [
        (r#"{"g": true}"#, "warmup must be an array of repo names"),
        (r#""g""#, "warmup must be an array of repo names"),
        ("null", "warmup must be an array of repo names"),
        (r#"["g", ""]"#, "warmup[1] is not a non-empty string"),
        (r#"["g", 3]"#, "warmup[1] is not a non-empty string"),
        (r#"[["g"]]"#, "warmup[0] is not a non-empty string"),
    ] {
        let config = warmup_file(value);
        assert_eq!(config.warmup_consented("g"), Err(problem), "{value}");
        assert_eq!(config.host(), "builder-1", "{value}");
        assert_eq!(config.slots(), 2, "{value}");
        assert_eq!(pattern_texts(&config, "g"), ["x"], "{value}");
        assert_eq!(config.allowed_siblings("g"), Ok(&["b".to_owned()][..]), "{value}");
    }
}

/// The routing file listing `g` with `hooks` holding `value`.
fn hooks_file(value: &str) -> Config {
    Config::parse(&format!(
        r#"{{"host": "builder-1", "slots": 2, "repos": {{"g": ["x"]}}, "siblings": {{"g": ["b"]}}, "hooks": {value}}}"#
    ))
    .expect("routing reads the file whatever hooks holds")
}

#[test]
fn hooks_names_a_repo_in_any_letter_case() {
    let config = hooks_file(r#"["Yaat", "gate"]"#);

    assert_eq!(config.hooks_allowed("yaat"), Ok(true), "the repo name in any case");
    assert_eq!(config.hooks_allowed("GATE"), Ok(true), "the repo name in any case");
    assert_eq!(config.hooks_allowed("g"), Ok(false), "a repo it does not list");
    assert!(config.hooks_name_a_repo(), "the list names repos");
    let empty = hooks_file("[]");
    assert_eq!(empty.hooks_allowed("g"), Ok(false), "an empty list");
    assert!(!empty.hooks_name_a_repo(), "an empty list names no repo");
    let keyed = Config::parse(r#"{"host": "builder-1", "repos": {}, "Hooks": ["g"]}"#).expect("usable");
    assert_eq!(keyed.hooks_allowed("g"), Ok(true), "the key in any case");
}

#[test]
fn hooks_absent_consents_no_repo() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"g": ["x"]}}"#).expect("usable");

    assert_eq!(config.hooks_allowed("g"), Ok(false));
    assert!(!config.hooks_name_a_repo(), "no key names no repo");
}

/// The routing file listing `g` with `commits` holding `value`.
fn commits_file(value: &str) -> Config {
    Config::parse(&format!(
        r#"{{"host": "builder-1", "slots": 2, "repos": {{"g": ["x"]}}, "siblings": {{"g": ["b"]}}, "commits": {value}}}"#
    ))
    .expect("routing reads the file whatever commits holds")
}

#[test]
fn commits_names_a_repo_in_any_letter_case() {
    let config = commits_file(r#"["Yaat", "gate"]"#);

    assert_eq!(config.commits_allowed("yaat"), Ok(true), "the repo name in any case");
    assert_eq!(config.commits_allowed("GATE"), Ok(true), "the repo name in any case");
    assert_eq!(config.commits_allowed("g"), Ok(false), "a repo it does not list");
    assert_eq!(config.hooks_allowed("yaat"), Ok(false), "commits is no hooks consent");
    let empty = commits_file("[]");
    assert_eq!(empty.commits_allowed("g"), Ok(false), "an empty list");
    let keyed = Config::parse(r#"{"host": "builder-1", "repos": {}, "Commits": ["g"]}"#).expect("usable");
    assert_eq!(keyed.commits_allowed("g"), Ok(true), "the key in any case");
}

#[test]
fn commits_absent_consents_no_repo() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"g": ["x"]}, "hooks": ["g"]}"#).expect("usable");

    assert_eq!(config.commits_allowed("g"), Ok(false), "hooks is no commits consent");
}

#[test]
fn an_unusable_commits_value_consents_no_repo_and_keeps_the_rest_of_the_file() {
    for (value, problem) in [
        (r#"{"g": true}"#, "commits must be an array of repo names"),
        (r#""g""#, "commits must be an array of repo names"),
        ("null", "commits must be an array of repo names"),
        (r#"["g", ""]"#, "commits[1] is not a non-empty string"),
        (r#"["g", 3]"#, "commits[1] is not a non-empty string"),
        (r#"[["g"]]"#, "commits[0] is not a non-empty string"),
    ] {
        let config = commits_file(value);
        assert_eq!(config.commits_allowed("g"), Err(problem), "{value}");
        assert_eq!(config.host(), "builder-1", "{value}");
        assert_eq!(config.slots(), 2, "{value}");
        assert_eq!(pattern_texts(&config, "g"), ["x"], "{value}");
        assert_eq!(config.allowed_siblings("g"), Ok(&["b".to_owned()][..]), "{value}");
        assert_eq!(config.hooks_allowed("g"), Ok(false), "{value}");
    }
}

/// The routing file listing `g` with `requireSiblings` holding `value`.
fn require_siblings_file(value: &str) -> Config {
    Config::parse(&format!(
        r#"{{"host": "builder-1", "slots": 2, "repos": {{"g": ["x"]}}, "siblings": {{"g": ["b"]}}, "requireSiblings": {value}}}"#
    ))
    .expect("routing reads the file whatever requireSiblings holds")
}

#[test]
fn require_siblings_names_each_repo_in_any_letter_case() {
    let config = require_siblings_file(r#"["Yaat", "gate"]"#);

    assert_eq!(config.siblings_required("yaat"), Ok(true), "the repo name in any case");
    assert_eq!(config.siblings_required("GATE"), Ok(true), "the repo name in any case");
    assert_eq!(config.siblings_required("g"), Ok(false), "a repo it does not list");
    assert_eq!(config.commits_allowed("yaat"), Ok(false), "requireSiblings is no commits consent");
    assert_eq!(
        config.allowed_siblings("yaat").map(<[String]>::len),
        Ok(0),
        "requireSiblings allows no sibling itself"
    );
    let empty = require_siblings_file("[]");
    assert_eq!(empty.siblings_required("g"), Ok(false), "an empty list");
    let keyed = Config::parse(r#"{"host": "builder-1", "repos": {}, "RequireSiblings": ["g"]}"#).expect("usable");
    assert_eq!(keyed.siblings_required("g"), Ok(true), "the key in any case");
}

#[test]
fn a_bad_require_siblings_requires_nothing_and_says_why() {
    for (value, problem) in [
        (r#"{"g": true}"#, "requireSiblings must be an array of repo names"),
        (r#""g""#, "requireSiblings must be an array of repo names"),
        ("null", "requireSiblings must be an array of repo names"),
        (r#"["g", ""]"#, "requireSiblings[1] is not a non-empty string"),
        (r#"["g", 3]"#, "requireSiblings[1] is not a non-empty string"),
        (r#"[["g"]]"#, "requireSiblings[0] is not a non-empty string"),
    ] {
        let config = require_siblings_file(value);
        assert_eq!(config.siblings_required("g"), Err(problem), "{value}");
        assert_eq!(config.host(), "builder-1", "{value}");
        assert_eq!(config.slots(), 2, "{value}");
        assert_eq!(pattern_texts(&config, "g"), ["x"], "{value}");
        assert_eq!(config.allowed_siblings("g"), Ok(&["b".to_owned()][..]), "{value}");
        assert_eq!(config.commits_allowed("g"), Ok(false), "{value}");
    }
}

/// The routing file listing `g` with `ssh` holding `value`.
fn ssh_file(value: &str) -> Config {
    Config::parse(&format!(
        r#"{{"host": "builder-1", "slots": 2, "repos": {{"g": ["x"]}}, "hosts": ["builder-2"], "ssh": {value}}}"#
    ))
    .expect("routing reads the file whatever ssh holds")
}

#[test]
fn ssh_absent_names_no_ssh() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"g": ["x"]}}"#).expect("usable");

    assert_eq!(config.ssh(), Ok(None));
}

#[test]
fn ssh_reads_an_absolute_path() {
    let config = ssh_file(r#""C:\\Program Files\\Git\\usr\\bin\\ssh.exe""#);

    assert_eq!(config.ssh(), Ok(Some(Path::new(r"C:\Program Files\Git\usr\bin\ssh.exe"))));
    let keyed = Config::parse(r#"{"host": "builder-1", "repos": {}, "SSH": "C:\\ssh.exe"}"#).expect("usable");
    assert_eq!(keyed.ssh(), Ok(Some(Path::new(r"C:\ssh.exe"))), "the key in any case");
    let upper = ssh_file(r#""C:\\Program Files\\Git\\usr\\bin\\SSH.EXE""#);
    assert_eq!(
        upper.ssh(),
        Ok(Some(Path::new(r"C:\Program Files\Git\usr\bin\SSH.EXE"))),
        "ssh.exe in any case"
    );
}

#[test]
fn an_unusable_ssh_value_names_no_ssh_and_keeps_the_rest_of_the_file() {
    for (value, problem) in [
        ("3", "ssh must be a string"),
        ("null", "ssh must be a string"),
        (r#"["C:\\ssh.exe"]"#, "ssh must be a string"),
        (r#""""#, "ssh must be an absolute path to ssh.exe"),
        (r#""ssh.exe""#, "ssh must be an absolute path to ssh.exe"),
        (r#""git\\usr\\bin\\ssh.exe""#, "ssh must be an absolute path to ssh.exe"),
        (r#""C:\\tools\\ssh.cmd""#, "ssh must be an absolute path to ssh.exe"),
        (r#""C:\\Program Files\\Git\\usr\\bin\\ssh""#, "ssh must be an absolute path to ssh.exe"),
        (r#""C:\\""#, "ssh must be an absolute path to ssh.exe"),
    ] {
        let config = ssh_file(value);
        assert_eq!(config.ssh(), Err(problem), "{value}");
        assert_eq!(config.host(), "builder-1", "{value}");
        assert_eq!(config.slots(), 2, "{value}");
        assert_eq!(config.builders(), Ok(&["builder-1".to_owned(), "builder-2".to_owned()][..]), "{value}");
        assert_eq!(pattern_texts(&config, "g"), ["x"], "{value}");
    }
}

/// The routing file listing `g` with `sendBuild` holding `value`.
fn send_build_file(value: &str) -> Config {
    Config::parse(&format!(
        r#"{{"host": "builder-1", "slots": 2, "repos": {{"g": ["x"]}}, "siblings": {{"g": ["b"]}}, "sendBuild": {value}}}"#
    ))
    .expect("routing reads the file whatever sendBuild holds")
}

#[test]
fn send_build_names_a_repo_in_any_letter_case() {
    let config = send_build_file(r#"["Yaat", "gate"]"#);

    assert_eq!(config.send_build_allowed("yaat"), Ok(true), "the repo name in any case");
    assert_eq!(config.send_build_allowed("GATE"), Ok(true), "the repo name in any case");
    assert_eq!(config.send_build_allowed("g"), Ok(false), "a repo it does not list");
    assert_eq!(send_build_file("[]").send_build_allowed("g"), Ok(false), "an empty list");
    let keyed = Config::parse(r#"{"host": "builder-1", "repos": {}, "SENDBUILD": ["g"]}"#).expect("usable");
    assert_eq!(keyed.send_build_allowed("g"), Ok(true), "the key in any case");
    let absent = Config::parse(r#"{"host": "builder-1", "repos": {"g": ["x"]}}"#).expect("usable");
    assert_eq!(absent.send_build_allowed("g"), Ok(false), "no key lets no repo send");
}

#[test]
fn an_unusable_send_build_value_lets_no_repo_send_and_keeps_the_rest_of_the_file() {
    for (value, problem) in [
        (r#"{"g": true}"#, "sendBuild must be an array of repo names"),
        (r#""g""#, "sendBuild must be an array of repo names"),
        ("null", "sendBuild must be an array of repo names"),
        (r#"["g", ""]"#, "sendBuild[1] is not a non-empty string"),
        (r#"["g", 3]"#, "sendBuild[1] is not a non-empty string"),
        (r#"[["g"]]"#, "sendBuild[0] is not a non-empty string"),
    ] {
        let config = send_build_file(value);
        assert_eq!(config.send_build_allowed("g"), Err(problem), "{value}");
        assert_eq!(config.host(), "builder-1", "{value}");
        assert_eq!(config.slots(), 2, "{value}");
        assert_eq!(pattern_texts(&config, "g"), ["x"], "{value}");
        assert_eq!(config.allowed_siblings("g"), Ok(&["b".to_owned()][..]), "{value}");
    }
}

/// The routing file listing `g` with `noOutputs` holding `value`.
fn no_outputs_file(value: &str) -> Config {
    Config::parse(&format!(
        r#"{{"host": "builder-1", "slots": 2, "repos": {{"g": ["x"]}}, "siblings": {{"g": ["b"]}}, "noOutputs": {value}}}"#
    ))
    .expect("routing reads the file whatever noOutputs holds")
}

/// The texts of the patterns `noOutputs` lists for `repo`, or why it cannot be used.
fn no_outputs_texts<'a>(config: &'a Config, repo: &str) -> Result<Vec<&'a str>, &'a str> {
    config.no_outputs(repo).map(|patterns| patterns.iter().map(Pattern::as_str).collect())
}

#[test]
fn no_outputs_gives_a_repo_s_patterns_in_any_letter_case() {
    let config = no_outputs_file(r#"{"Yaat": ["pytest *", "cargo clippy*"], "gate": []}"#);

    assert_eq!(
        no_outputs_texts(&config, "yaat"),
        Ok(vec!["pytest *", "cargo clippy*"]),
        "the repo name in any case"
    );
    assert_eq!(no_outputs_texts(&config, "gate"), Ok(Vec::new()), "an empty list");
    assert_eq!(no_outputs_texts(&config, "g"), Ok(Vec::new()), "a repo it does not name");
    let keyed = Config::parse(r#"{"host": "builder-1", "repos": {}, "NOOUTPUTS": {"g": ["x[ab]"]}}"#).expect("usable");
    assert_eq!(
        no_outputs_texts(&keyed, "G"),
        Ok(vec!["x[ab]"]),
        "the key in any case, a set as repos takes one"
    );
    let absent = Config::parse(r#"{"host": "builder-1", "repos": {"g": ["x"]}}"#).expect("usable");
    assert_eq!(no_outputs_texts(&absent, "g"), Ok(Vec::new()), "no key lists none");
}

#[test]
fn an_unusable_no_outputs_value_lists_none_and_keeps_the_rest_of_the_file() {
    for (value, problem) in [
        (r#"["g"]"#, "noOutputs must be a JSON object"),
        ("null", "noOutputs must be a JSON object"),
        (r#"{"g": "x"}"#, r#"noOutputs."g" is not an array of strings"#),
        (r#"{"g": ["x", ""]}"#, r#"noOutputs."g"[1] is not a non-empty string"#),
        (r#"{"g": [3]}"#, r#"noOutputs."g"[0] is not a non-empty string"#),
        (r#"{"g": ["x"], "h": ["[a"]}"#, r#"noOutputs."h"[0] is not a valid wildcard pattern"#),
    ] {
        let config = no_outputs_file(value);
        assert_eq!(no_outputs_texts(&config, "g"), Err(problem), "{value}");
        assert_eq!(config.host(), "builder-1", "{value}");
        assert_eq!(config.slots(), 2, "{value}");
        assert_eq!(pattern_texts(&config, "g"), ["x"], "{value}");
        assert_eq!(config.allowed_siblings("g"), Ok(&["b".to_owned()][..]), "{value}");
    }
}

/// The routing file listing `g` with `onlyReports` holding `value`.
fn only_reports_file(value: &str) -> Config {
    Config::parse(&format!(
        r#"{{"host": "builder-1", "slots": 2, "repos": {{"g": ["x"]}}, "siblings": {{"g": ["b"]}}, "onlyReports": {value}}}"#
    ))
    .expect("routing reads the file whatever onlyReports holds")
}

/// The texts of the patterns `onlyReports` lists for `repo`, or why it cannot be used.
fn only_reports_texts<'a>(config: &'a Config, repo: &str) -> Result<Vec<&'a str>, &'a str> {
    config.only_reports(repo).map(|patterns| patterns.iter().map(Pattern::as_str).collect())
}

#[test]
fn only_reports_gives_a_repo_s_patterns_in_any_letter_case() {
    let config = only_reports_file(r#"{"Yaat": ["pytest *", "cargo clippy*"], "gate": []}"#);

    assert_eq!(
        only_reports_texts(&config, "yaat"),
        Ok(vec!["pytest *", "cargo clippy*"]),
        "the repo name in any case"
    );
    assert_eq!(only_reports_texts(&config, "gate"), Ok(Vec::new()), "an empty list");
    assert_eq!(only_reports_texts(&config, "g"), Ok(Vec::new()), "a repo it does not name");
    let keyed = Config::parse(r#"{"host": "builder-1", "repos": {}, "ONLYREPORTS": {"g": ["x[ab]"]}}"#).expect("usable");
    assert_eq!(
        only_reports_texts(&keyed, "G"),
        Ok(vec!["x[ab]"]),
        "the key in any case, a set as repos takes one"
    );
    let absent = Config::parse(r#"{"host": "builder-1", "repos": {"g": ["x"]}}"#).expect("usable");
    assert_eq!(only_reports_texts(&absent, "g"), Ok(Vec::new()), "no key lists none");
}

#[test]
fn an_unusable_only_reports_value_lists_none_and_keeps_the_rest_of_the_file() {
    for (value, problem) in [
        (r#"["g"]"#, "onlyReports must be a JSON object"),
        ("null", "onlyReports must be a JSON object"),
        (r#"{"g": "x"}"#, r#"onlyReports."g" is not an array of strings"#),
        (r#"{"g": ["x", ""]}"#, r#"onlyReports."g"[1] is not a non-empty string"#),
        (r#"{"g": [3]}"#, r#"onlyReports."g"[0] is not a non-empty string"#),
        (r#"{"g": ["x"], "h": ["[a"]}"#, r#"onlyReports."h"[0] is not a valid wildcard pattern"#),
    ] {
        let config = only_reports_file(value);
        assert_eq!(only_reports_texts(&config, "g"), Err(problem), "{value}");
        assert_eq!(config.host(), "builder-1", "{value}");
        assert_eq!(config.slots(), 2, "{value}");
        assert_eq!(pattern_texts(&config, "g"), ["x"], "{value}");
        assert_eq!(config.allowed_siblings("g"), Ok(&["b".to_owned()][..]), "{value}");
    }
}

/// The routing file listing `g` with `declarations` holding `value`.
fn declarations_file(value: &str) -> Config {
    Config::parse(&format!(
        r#"{{"host": "builder-1", "slots": 2, "repos": {{"g": ["x"]}}, "siblings": {{"g": ["b"]}}, "declarations": {value}}}"#
    ))
    .expect("routing reads the file whatever declarations holds")
}

#[test]
fn declarations_absent_names_no_folder() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"g": ["x"]}}"#).expect("usable");

    assert_eq!(config.declarations_folder("g"), Ok(None));
}

#[test]
fn declarations_names_a_repo_s_folder_in_any_letter_case() {
    let config = declarations_file(r#"{"UE-mcp": "D:\\notes\\ue-mcp\\gate"}"#);

    assert_eq!(
        config.declarations_folder("ue-mcp"),
        Ok(Some(r"D:\notes\ue-mcp\gate")),
        "the repo name in any case"
    );
    assert_eq!(config.declarations_folder("g"), Ok(None), "a repo it does not name");
    let keyed = Config::parse(r#"{"host": "builder-1", "repos": {}, "Declarations": {"g": "relative"}}"#).expect("usable");
    assert_eq!(
        keyed.declarations_folder("G"),
        Ok(Some("relative")),
        "the key in any case, the folder kept as written"
    );
}

#[test]
fn an_unusable_declarations_value_names_no_folder_and_keeps_the_rest_of_the_file() {
    for (value, problem) in [
        (r#"["g"]"#, "declarations must be a JSON object"),
        (r#""D:\\x""#, "declarations must be a JSON object"),
        ("null", "declarations must be a JSON object"),
        (r#"{"g": 3}"#, r#"declarations."g" is not a non-empty string"#),
        (r#"{"g": ["D:\\x"]}"#, r#"declarations."g" is not a non-empty string"#),
        (r#"{"h": "D:\\x", "g": ""}"#, r#"declarations."g" is not a non-empty string"#),
    ] {
        let config = declarations_file(value);
        assert_eq!(config.declarations_folder("g"), Err(problem), "{value}");
        assert_eq!(config.host(), "builder-1", "{value}");
        assert_eq!(config.slots(), 2, "{value}");
        assert_eq!(pattern_texts(&config, "g"), ["x"], "{value}");
        assert_eq!(config.allowed_siblings("g"), Ok(&["b".to_owned()][..]), "{value}");
    }
}

#[test]
fn an_unusable_hooks_value_consents_no_repo_and_keeps_the_rest_of_the_file() {
    for (value, problem) in [
        (r#"{"g": true}"#, "hooks must be an array of repo names"),
        (r#""g""#, "hooks must be an array of repo names"),
        ("null", "hooks must be an array of repo names"),
        (r#"["g", ""]"#, "hooks[1] is not a non-empty string"),
        (r#"["g", 3]"#, "hooks[1] is not a non-empty string"),
        (r#"[["g"]]"#, "hooks[0] is not a non-empty string"),
    ] {
        let config = hooks_file(value);
        assert_eq!(config.hooks_allowed("g"), Err(problem), "{value}");
        assert!(!config.hooks_name_a_repo(), "{value}");
        assert_eq!(config.host(), "builder-1", "{value}");
        assert_eq!(config.slots(), 2, "{value}");
        assert_eq!(pattern_texts(&config, "g"), ["x"], "{value}");
        assert_eq!(config.allowed_siblings("g"), Ok(&["b".to_owned()][..]), "{value}");
    }
}

#[test]
fn desktop_session_gives_each_repo_s_allowed_session_patterns_apart_from_desktop() {
    let config =
        Config::parse(r#"{"host": "builder-1", "repos": {}, "desktop": {"g": ["a*"]}, "DesktopSession": {"G": ["b*", "C*"]}}"#).expect("usable");
    assert_eq!(config.allowed_desktop_session("g"), Ok(&["b*".to_owned(), "C*".to_owned()][..]));
    assert_eq!(config.allowed_desktop("g"), Ok(&["a*".to_owned()][..]), "desktop keeps its own list");
    assert_eq!(config.allowed_desktop_session("missing"), Ok(&[][..]));
    let none = Config::parse(r#"{"host": "builder-1", "repos": {}}"#).expect("usable");
    assert_eq!(none.allowed_desktop_session("g"), Ok(&[][..]), "no desktopSession key consents to none");
}

#[test]
fn a_bad_desktop_session_value_consents_to_none_and_leaves_desktop_alone() {
    for (value, problem) in [
        (r#"["x"]"#, "desktopSession must be a JSON object"),
        (r#"{"g": "x"}"#, r#"desktopSession."g" is not an array of strings"#),
        (r#"{"g": ["x", ""]}"#, r#"desktopSession."g"[1] is not a non-empty string"#),
    ] {
        let config = Config::parse(&format!(
            r#"{{"host": "builder-1", "repos": {{"g": ["x"]}}, "desktop": {{"g": ["y"]}}, "desktopSession": {value}}}"#
        ))
        .expect("routing reads the file whatever desktopSession holds");
        assert_eq!(config.allowed_desktop_session("g"), Err(problem), "{value}");
        assert_eq!(config.allowed_desktop("g"), Ok(&["y".to_owned()][..]), "{value}");
    }
}

#[test]
fn critical_gives_each_repo_s_patterns_and_a_bad_value_lists_none() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {}, "critical": {"G": ["bench *", "tool x"]}}"#).expect("usable");
    let texts: Vec<&str> = config.critical_patterns("g").expect("usable").iter().map(Pattern::as_str).collect();
    assert_eq!(texts, ["bench *", "tool x"]);
    assert_eq!(config.critical_patterns("missing").map(<[Pattern]>::len), Ok(0));
    for (value, problem) in [
        (r#"["x"]"#, "critical must be a JSON object"),
        (r#"{"g": "x"}"#, r#"critical."g" is not an array of strings"#),
        (r#"{"g": ["x", ""]}"#, r#"critical."g"[1] is not a non-empty string"#),
        (r#"{"g": ["[a"]}"#, r#"critical."g"[0] is not a valid wildcard pattern"#),
    ] {
        let config = Config::parse(&format!(r#"{{"host": "builder-1", "repos": {{"g": ["x"]}}, "critical": {value}}}"#))
            .expect("routing reads the file whatever critical holds");
        assert_eq!(config.critical_patterns("g").map(<[Pattern]>::len), Err(problem), "{value}");
        assert_eq!(pattern_texts(&config, "g"), ["x"], "{value}");
    }
}

/// The routing file listing `g` with `desktop` holding `value`.
fn desktop_file(value: &str) -> Config {
    Config::parse(&format!(
        r#"{{"host": "builder-1", "slots": 2, "repos": {{"g": ["x"]}}, "siblings": {{"g": ["b"]}}, "warmup": ["g"], "desktop": {value}}}"#
    ))
    .expect("routing reads the file whatever desktop holds")
}

#[test]
fn desktop_gives_each_repo_s_allowed_patterns_as_written() {
    let config = desktop_file(r#"{"Gate": ["dotnet test *", "Tool*"], "other": []}"#);
    let allowed = |repo: &str| config.allowed_desktop(repo).map(<[String]>::to_vec);
    assert_eq!(
        allowed("gate"),
        Ok(vec!["dotnet test *".to_owned(), "Tool*".to_owned()]),
        "the repo name in any case"
    );
    assert_eq!(allowed("other"), Ok(Vec::new()), "an empty list");
    assert_eq!(allowed("missing"), Ok(Vec::new()), "a repo it does not name consents to none");
    let none = Config::parse(r#"{"host": "builder-1", "repos": {}}"#).expect("usable");
    assert_eq!(none.allowed_desktop("gate"), Ok(&[][..]), "no desktop key consents to none");
    let keyed = Config::parse(r#"{"host": "builder-1", "repos": {}, "DeskTop": {"gate": ["x*"]}}"#).expect("usable");
    assert_eq!(keyed.allowed_desktop("gate"), Ok(&["x*".to_owned()][..]), "the key in any case");
}

#[test]
fn a_bad_desktop_value_consents_to_none_and_leaves_the_rest_of_the_file_alone() {
    for (value, problem) in [
        (r#"["x"]"#, "desktop must be a JSON object"),
        ("null", "desktop must be a JSON object"),
        (r#""x""#, "desktop must be a JSON object"),
        (r#"{"g": "x"}"#, r#"desktop."g" is not an array of strings"#),
        (r#"{"g": {}}"#, r#"desktop."g" is not an array of strings"#),
        (r#"{"g": ["x", ""]}"#, r#"desktop."g"[1] is not a non-empty string"#),
        (r#"{"g": [3]}"#, r#"desktop."g"[0] is not a non-empty string"#),
        (r#"{"other": [null], "g": ["x"]}"#, r#"desktop."other"[0] is not a non-empty string"#),
    ] {
        let config = desktop_file(value);
        assert_eq!(config.allowed_desktop("g"), Err(problem), "{value}");
        assert_eq!(config.host(), "builder-1", "{value}");
        assert_eq!(config.slots(), 2, "{value}");
        assert_eq!(pattern_texts(&config, "g"), ["x"], "{value}");
        assert_eq!(config.allowed_siblings("g"), Ok(&["b".to_owned()][..]), "{value}");
        assert_eq!(config.warmup_consented("g"), Ok(true), "{value}");
    }
}

#[test]
fn an_ssh_alias_or_user_at_host_of_allowed_characters_is_accepted() {
    for host in ["builder", "build-box.lan", "user@build-box", "10.0.0.5", "b_1"] {
        let config = Config::parse(&host_file(host)).expect("usable");
        assert_eq!(config.host(), host);
    }
}

#[test]
fn a_builders_alias_that_repeats_a_hosts_entry_refuses_the_file() {
    let text = r#"{"host": "builder-1", "hosts": [3, "b-2", "Mac-1"], "repos": {},
        "builders": [{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"g": []}}]}"#;
    assert_eq!(reason(text), "builders[0].host repeats hosts[2]");
}

#[test]
fn a_macos_root_of_letters_digits_dots_underscores_and_dashes_is_accepted() {
    let config = Config::parse(&builders_file(
        r#"[{"host": "mac-1", "os": "macos", "root": "/Users/me_2/gate-remote.d", "repos": {"gate": []}}]"#,
    ))
    .expect("usable");
    assert_eq!(
        config.builder("mac-1").and_then(|builder| builder.root.as_deref()),
        Some("/Users/me_2/gate-remote.d")
    );
}

#[test]
fn a_repo_listed_only_in_a_builders_entry_is_routed() {
    let config = Config::parse(&builders_file(
        r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"Solo": ["*"]}}]"#,
    ))
    .expect("usable");
    assert!(config.is_routed("solo"));
    assert!(config.is_routed("gate"), "the top-level repos");
    assert!(!config.is_routed("other"));
}

#[test]
fn a_builder_entry_marked_not_routed_is_read_with_no_repos() {
    for entry in [
        r#"[{"host": "mac-1", "os": "macos", "root": "/m", "routed": false}]"#,
        r#"[{"host": "mac-1", "os": "macos", "root": "/m", "Routed": false, "repos": {}}]"#,
    ] {
        let config = Config::parse(&builders_file(entry)).expect("usable");
        let mac = config.builder("MAC-1").expect("a not-routed entry is still a builder");
        assert_eq!(
            (mac.alias.as_str(), mac.os, mac.root.as_deref()),
            ("mac-1", BuilderOs::Macos, Some("/m")),
            "{entry}"
        );
        assert_eq!(config.builder_entries().count(), 1, "{entry}");
    }
    let routed = Config::parse(&builders_file(r#"[{"host": "mac-1", "os": "macos", "root": "/m", "routed": true}]"#));
    assert_eq!(
        routed.err(),
        Some("builders[0].repos is missing".to_owned()),
        "a routed entry still needs its repos"
    );
}

#[test]
fn a_not_routed_builder_is_not_among_the_routes() {
    let config = Config::parse(&builders_file(
        r#"[{"host": "mac-1", "os": "macos", "root": "/m", "routed": false, "repos": {"Solo": ["*"]}},
            {"host": "mac-2", "os": "macos", "root": "/n", "routed": true, "repos": {"pair": ["*"]}}]"#,
    ))
    .expect("usable");
    assert!(!config.is_routed("solo"), "only the not-routed entry lists it");
    assert!(config.is_routed("pair"), "routed: true is the default's meaning");
    assert!(config.builder("mac-1").is_some());
}

#[test]
fn routed_must_be_a_boolean() {
    for value in ["\"false\"", "0", "null", "[]"] {
        let file = builders_file(&format!(
            r#"[{{"host": "mac-1", "os": "macos", "root": "/m", "routed": {value}, "repos": {{"gate": ["x"]}}}}]"#
        ));
        assert_eq!(reason(&file), "builders[0].routed must be true or false", "{value}");
    }
}

#[test]
fn a_repo_listed_only_by_a_not_routed_entry_is_listed_but_not_routed() {
    let config = Config::parse(&builders_file(
        r#"[{"host": "mac-1", "os": "macos", "root": "/m", "routed": false, "repos": {"Solo": ["*"]}}]"#,
    ))
    .expect("usable");
    assert!(config.lists("solo"), "a not-routed entry's repos list it");
    assert!(!config.is_routed("solo"));
    assert!(config.lists("gate"), "the top-level repos list it");
    assert!(!config.lists("other"));
}

#[test]
fn a_pin_to_a_builders_entry_is_found_beside_an_unusable_hosts_value() {
    let config = Config::parse(
        r#"{"host": "builder-1", "hosts": ["a b"], "repos": {"gate": ["x"]},
            "builders": [{"host": "mac-1", "os": "macos", "root": "/m", "routed": false}]}"#,
    )
    .expect("usable for routing");
    let found = |host: &str| config.named_builder(host).map(|builder| builder.map(|builder| builder.alias));
    assert_eq!(found("MAC-1"), Ok(Some("mac-1".to_owned())), "a builders entry");
    assert_eq!(found("Builder-1"), Ok(Some("builder-1".to_owned())), "host");
    assert_eq!(
        found("win-7"),
        Err("hosts entries must each be an ssh alias or user@host of letters, digits, '.', '_' and '-', not starting with '-'"),
        "a name found nowhere else is refused for why hosts cannot be used"
    );
}

/// A Windows entry's root reaches the payload, the push URL, git's pack command and the `PathMap` word as written, so
/// it is held to the names the builder lays out, joined by `\`: a character pwsh, cmd or `MSBuild` reads, a `/`, or a
/// device name refuses the file.
#[test]
fn a_windows_root_is_held_to_layout_names_joined_by_backslashes() {
    let entry = |root: &str| {
        let root = serde_json::to_string(root).expect("a root can be written as JSON");
        builders_file(&format!(
            r#"[{{"host": "win-2", "os": "windows", "root": {root}, "repos": {{"gate": []}}}}]"#
        ))
    };
    for root in [
        r"D:\x&y", r"D:\it's", r"D:\a;b", r"D:\a,b", "D:/a", r"D:\con", r"D:\a=b", r"D:\a b", r"D:\a.", r"D:\100%", r"D:\a^b", r"D:\.x",
    ] {
        assert_eq!(
            reason(&entry(root)),
            "builders[0].root must be an absolute drive path for a windows builder",
            "{root}"
        );
    }
    for root in [r"D:\gate-remote", r"E:\build_2"] {
        let config = Config::parse(&entry(root)).expect("usable");
        assert_eq!(config.builder("win-2").and_then(|builder| builder.root.as_deref()), Some(root));
    }
}

/// A routing file whose `host` is `builder-1`, with `builders` holding `builders`.
fn builders_file(builders: &str) -> String {
    format!(r#"{{"host": "builder-1", "slots": 2, "repos": {{"gate": ["x"]}}, "builders": {builders}}}"#)
}

#[test]
fn a_pool_id_is_the_first_four_bytes_of_the_alias_hash() {
    assert_eq!(builder_id("mac-1"), "1f0efc62", "the first 4 bytes of the SHA-256, as 8 hex digits");
    assert_eq!(builder_id("MAC-1"), "1f0efc62", "the alias is lower-cased before the hash");
    let config = Config::parse(&builders_file(
        r#"[{"host": "MAC-1", "os": "macos", "root": "/Users/me/gate", "routed": false}]"#,
    ))
    .expect("usable");
    let entry = config.builder_entries().next().expect("the file names one entry");
    assert_eq!(
        entry.id.as_deref(),
        Some(builder_id(&entry.alias).as_str()),
        "an entry's id is the same function's, over its alias as spelled"
    );
}

#[test]
fn a_builders_entry_parses_a_macos_builder_with_its_root_and_a_windows_one_with_the_default_root() {
    let config = Config::parse(&builders_file(
        r#"[{"Host": "mac-1", "OS": "macos", "Root": "/Users/me/gate", "Slots": 3, "Repos": {"gate": ["cargo *"]}},
            {"host": "win-2", "os": "Windows", "repos": {"other": []}},
            {"host": "win-3", "os": "windows", "root": "E:\\gate", "repos": {"gate": []}}]"#,
    ))
    .expect("usable");
    let mac = Builder {
        alias: "mac-1".to_owned(),
        os: BuilderOs::Macos,
        root: Some("/Users/me/gate".to_owned()),
        slots: 3,
        id: Some("1f0efc62".to_owned()),
        data: None,
    };
    let win = Builder {
        alias: "win-2".to_owned(),
        os: BuilderOs::Windows,
        root: None,
        slots: 1,
        id: Some("084c286b".to_owned()),
        data: None,
    };
    let entries: Vec<&Builder> = config.builder_entries().collect();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0], &mac);
    assert_eq!(entries[1], &win);
    assert_eq!(entries[2].root.as_deref(), Some(r"E:\gate"));
    assert_eq!(config.builder("MAC-1"), Some(&mac), "found in any ASCII letter case");
    let host = config.builder("builder-1").expect("host is a builder");
    assert_eq!(
        (host.alias.as_str(), host.os, host.root.as_deref(), host.slots, host.id.as_deref()),
        ("builder-1", BuilderOs::Windows, None, 2, None)
    );
    assert_eq!(config.builder("nobody"), None);
    assert_eq!(config.host(), "builder-1", "host is unchanged");
    assert_eq!(config.slots(), 2, "the top-level slots are host's");
    assert_eq!(config.builders(), Ok(&["builder-1".to_owned()][..]), "builders() stays host and hosts");
}

#[test]
fn a_bad_builders_entry_makes_the_whole_file_unusable() {
    let entry = |fields: &str| format!(r#"[{{"host": "mac-1", "os": "macos", {fields}}}]"#);
    let repos = r#""repos": {"gate": ["x"]}"#;
    let macos_root = "builders[0].root must be an absolute path for a macos builder";
    let windows_root = "builders[0].root must be an absolute drive path for a windows builder";
    let slots = "builders[0].slots must be a whole number 1 to 16";
    let cases = [
        (r#"{"mac-1": {}}"#.to_owned(), "builders must be an array of objects"),
        ("[5]".to_owned(), "builders[0] must be a JSON object"),
        (entry(repos), macos_root),
        (entry(&format!(r#""root": "Users/me", {repos}"#)), macos_root),
        (entry(&format!(r#""root": "/Users\\me", {repos}"#)), macos_root),
        (entry(&format!(r#""root": "/Users/../me", {repos}"#)), macos_root),
        (entry(&format!(r#""root": "/Users/./me", {repos}"#)), macos_root),
        (entry(&format!(r#""root": "/", {repos}"#)), macos_root),
        (entry(&format!(r#""root": "/Users/me/", {repos}"#)), macos_root),
        (entry(&format!(r#""root": "/Users/m\te", {repos}"#)), macos_root),
        (entry(&format!(r#""root": 5, {repos}"#)), macos_root),
        (
            format!(r#"[{{"host": "w", "os": "windows", "root": "gate", {repos}}}]"#),
            "builders[0].host must not be a single letter, which a git host:path URL reads as a drive",
        ),
        (format!(r#"[{{"host": "win", "os": "windows", "root": "gate", {repos}}}]"#), windows_root),
        (
            format!(r#"[{{"host": "win", "os": "windows", "root": "D:\\..\\gate", {repos}}}]"#),
            windows_root,
        ),
        (format!(r#"[{{"host": "win", "os": "windows", "root": "D:\\", {repos}}}]"#), windows_root),
        (
            format!(r#"[{{"host": "Builder-1", "os": "windows", {repos}}}]"#),
            "builders[0].host repeats host",
        ),
        (
            format!(r#"[{{"host": "win", "os": "windows", {repos}}}, {{"host": "WIN", "os": "windows", {repos}}}]"#),
            "builders[1].host repeats builders[0].host",
        ),
        (entry(r#""root": "/m", "repos": {}"#), "builders[0].repos must name at least one repo"),
        (entry(r#""root": "/m""#), "builders[0].repos is missing"),
        (entry(r#""root": "/m", "repos": []"#), "builders[0].repos must be a JSON object"),
        (
            entry(r#""root": "/m", "repos": {"gate": [""]}"#),
            "builders[0].repos.gate[0] is not a non-empty string",
        ),
        (
            entry(&format!(r#""root": "/m", {repos}, "outputs": {{"gate": ["[x]"]}}"#)),
            "builders[0].outputs.gate[0] is not a valid output glob: '[' and ']' are not allowed",
        ),
        (entry(&format!(r#""root": "/m", "slots": 0, {repos}"#)), slots),
        (entry(&format!(r#""root": "/m", "slots": 17, {repos}"#)), slots),
        (
            format!(r#"[{{"host": "mac-1", "os": "linux", "root": "/m", {repos}}}]"#),
            r#"builders[0].os must be "windows" or "macos""#,
        ),
        (format!(r#"[{{"host": "mac-1", "root": "/m", {repos}}}]"#), "builders[0].os is missing"),
        (format!(r#"[{{"os": "macos", "root": "/m", {repos}}}]"#), "builders[0].host is missing"),
        (
            format!(r#"[{{"host": "x;y", "os": "macos", "root": "/m", {repos}}}]"#),
            "builders[0].host must be an ssh alias or user@host of letters, digits, '.', '_' and '-', not starting with '-'",
        ),
        (entry(&format!(r#""root": "/Users/me gate", {repos}"#)), macos_root),
        (entry(&format!(r#""root": "/Users/me\"gate", {repos}"#)), macos_root),
        (entry(&format!(r#""root": "/Users/$HOME", {repos}"#)), macos_root),
    ];
    let failures: Vec<String> = cases
        .iter()
        .filter_map(|(builders, expected)| {
            let got = Config::parse(&builders_file(builders)).map(|_| ());
            (got != Err((*expected).to_owned())).then(|| format!("{builders}: expected {expected:?}, got {got:?}"))
        })
        .collect();
    assert!(failures.is_empty(), "{failures:#?}");
    assert_eq!(
        ignored_line(Path::new("remote.json"), &reason(&builders_file(&entry(repos)))),
        format!("gate: ignored remote.json: {macos_root}; running locally")
    );
}

#[test]
fn a_builders_entry_s_data_is_its_tailnet_ipv4_address_and_none_without_the_key() {
    let config = Config::parse(&builders_file(
        r#"[{"host": "win-2", "os": "windows", "Data": "100.64.0.7", "repos": {"gate": []}},
            {"host": "win-3", "os": "windows", "repos": {"gate": []}}]"#,
    ))
    .expect("usable");

    assert_eq!(entry_builder(&config, "win-2").data, Some(std::net::Ipv4Addr::new(100, 64, 0, 7)));
    assert_eq!(entry_builder(&config, "win-3").data, None, "no data key: no data channel");
    assert_eq!(entry_builder(&config, "builder-1").data, None, "host has no data channel");
}

#[test]
fn a_builders_entry_s_data_that_is_no_ipv4_address_makes_the_whole_file_unusable() {
    let repos = r#""repos": {"gate": ["x"]}"#;
    for data in [
        r#""100.64.0""#,
        r#""::1""#,
        r#""builder.ts.net""#,
        r#""""#,
        "5",
        "null",
        r#"["100.64.0.7"]"#,
    ] {
        let file = builders_file(&format!(r#"[{{"host": "win", "os": "windows", "data": {data}, {repos}}}]"#));
        assert_eq!(
            Config::parse(&file).map(|_| ()),
            Err("builders[0].data must be an IPv4 address".to_owned()),
            "{data}"
        );
    }
}

/// A `data` address no connection can be made to or from, the unspecified address, the broadcast address or a
/// multicast address, is refused as a field error of the whole file.
#[test]
fn a_builders_entry_s_data_that_is_unspecified_broadcast_or_multicast_makes_the_whole_file_unusable() {
    let repos = r#""repos": {"gate": ["x"]}"#;
    for data in ["0.0.0.0", "255.255.255.255", "224.0.0.1", "239.255.255.255"] {
        let file = builders_file(&format!(r#"[{{"host": "win", "os": "windows", "data": "{data}", {repos}}}]"#));
        assert_eq!(
            Config::parse(&file).map(|_| ()),
            Err("builders[0].data must be a unicast IPv4 address".to_owned()),
            "{data}"
        );
    }
}

/// The routing file whose `host` is `builder-1`, with `data` as the top-level key's JSON value, or no such key for `None`.
fn host_data_file(data: Option<&str>) -> String {
    let data = data.map_or_else(String::new, |data| format!(r#", "data": {data}"#));
    format!(r#"{{"host": "builder-1", "slots": 2, "repos": {{"gate": ["x"]}}{data}}}"#)
}

#[test]
fn a_top_level_data_is_the_host_s_tailnet_ipv4_address_and_none_without_the_key() {
    let with = Config::parse(&host_data_file(Some(r#""100.64.0.5""#))).expect("usable");
    let without = Config::parse(&host_data_file(None)).expect("usable");

    assert_eq!(entry_builder(&with, "builder-1").data, Some(std::net::Ipv4Addr::new(100, 64, 0, 5)));
    assert_eq!(entry_builder(&without, "builder-1").data, None, "no data key: no data channel");
}

#[test]
fn a_top_level_data_that_is_no_ipv4_address_makes_the_whole_file_unusable() {
    for data in [r#""nope""#, r#""100.64.0""#, "5", "null"] {
        assert_eq!(
            Config::parse(&host_data_file(Some(data))).map(|_| ()),
            Err("data must be an IPv4 address".to_owned()),
            "{data}"
        );
    }
}

#[test]
fn a_top_level_data_that_is_unspecified_broadcast_or_multicast_makes_the_whole_file_unusable() {
    for data in ["0.0.0.0", "255.255.255.255", "224.0.0.1"] {
        assert_eq!(
            Config::parse(&host_data_file(Some(&format!(r#""{data}""#)))).map(|_| ()),
            Err("data must be a unicast IPv4 address".to_owned()),
            "{data}"
        );
    }
}

/// The routing file with a macOS entry `mac-1` and a Windows entry `win-1`, each listing `g` and `h` with outputs for
/// both, the macOS entry's `crossBuild` holding `mac_cross` and the Windows entry's none.
fn cross_build_file(mac_cross: &str) -> Config {
    Config::parse(&format!(
        r#"{{"host": "builder-1", "slots": 2, "repos": {{"g": ["x"]}},
            "builders": [
              {{"host": "mac-1", "os": "macos", "root": "/m", "repos": {{"g": ["x"], "h": ["x"]}},
                "outputs": {{"g": ["bin/**"], "h": ["bin/**"]}}, "crossBuild": {mac_cross}}},
              {{"host": "win-1", "os": "windows", "repos": {{"g": ["x"]}}, "outputs": {{"g": ["bin/**"]}}}}
            ]}}"#
    ))
    .expect("routing reads the file whatever crossBuild holds")
}

/// The file's builder whose alias is `alias`.
fn entry_builder(config: &Config, alias: &str) -> Builder {
    config.builder(alias).expect("the builder is listed").clone()
}

#[test]
fn cross_build_names_each_repo_s_runtime_identifier_in_any_letter_case() {
    let config = cross_build_file(r#"{"G": "win-x64", "h": "win-arm64"}"#);
    let mac = entry_builder(&config, "mac-1");

    assert_eq!(config.cross_build_rid(&mac, "g"), Ok(Some("win-x64")), "the repo name in any case");
    assert_eq!(config.cross_build_rid(&mac, "H"), Ok(Some("win-arm64")));
    assert_eq!(config.cross_build_rid(&mac, "other"), Ok(None), "a repo it does not name");
    assert_eq!(
        config.cross_build_rid(&entry_builder(&config, "win-1"), "g"),
        Ok(None),
        "an entry without the key"
    );
    assert_eq!(
        config.cross_build_rid(&entry_builder(&config, "builder-1"), "g"),
        Ok(None),
        "host is no entry"
    );
    assert!(config.cross_build_problems().is_empty(), "{:?}", config.cross_build_problems());
}

#[test]
fn an_unusable_cross_build_value_drops_only_that_entry_s_cross_build_and_keeps_the_rest_of_the_file() {
    for (value, problem) in [
        (r#"["g"]"#, "builders[0].crossBuild must be a JSON object"),
        (r#""win-x64""#, "builders[0].crossBuild must be a JSON object"),
        (r#"{"g": 3}"#, r#"builders[0].crossBuild."g" is not a string"#),
        (r#"{"g": ["win-x64"]}"#, r#"builders[0].crossBuild."g" is not a string"#),
        (r#"{"g": "win x64"}"#, r#"builders[0].crossBuild."g" is not a runtime identifier"#),
        (r#"{"g": ".."}"#, r#"builders[0].crossBuild."g" is not a runtime identifier"#),
        (r#"{"g": ""}"#, r#"builders[0].crossBuild."g" is not a runtime identifier"#),
        (
            r#"{"g": "win-x64", "z": "win-x64"}"#,
            r#"builders[0].crossBuild."z" needs an outputs list for the repo on the same entry"#,
        ),
    ] {
        let config = cross_build_file(value);
        let mac = entry_builder(&config, "mac-1");
        assert_eq!(config.cross_build_rid(&mac, "g"), Err(problem), "{value}");
        assert_eq!(config.host(), "builder-1", "{value}");
        assert_eq!(config.slots(), 2, "{value}");
        assert_eq!(config.builder_entries().count(), 2, "{value}: both entries stay");
        assert!(config.builder_routed(&mac), "{value}: the entry still routes");
    }
}

#[test]
fn cross_build_on_a_windows_entry_or_without_its_outputs_drops_only_that_entry_s_cross_build() {
    let config = Config::parse(
        r#"{"host": "builder-1", "repos": {"g": ["x"]},
            "builders": [
              {"host": "win-1", "os": "windows", "repos": {"g": ["x"]}, "outputs": {"g": ["bin/**"]}, "crossBuild": {"g": "win-x64"}},
              {"host": "mac-1", "os": "macos", "root": "/m", "repos": {"g": ["x"]}, "crossBuild": {"g": "win-x64"}},
              {"host": "mac-2", "os": "macos", "root": "/m", "repos": {"g": ["x"]}, "outputs": {"g": []}, "crossBuild": {"g": "win-x64"}},
              {"host": "mac-3", "os": "macos", "root": "/m", "repos": {"g": ["x"]}, "outputs": {"g": ["bin/**"]}, "crossBuild": {"g": "win-x64"}}
            ]}"#,
    )
    .expect("routing reads the file whatever crossBuild holds");

    assert_eq!(
        config.cross_build_rid(&entry_builder(&config, "win-1"), "g"),
        Err("builders[0].crossBuild is a macos builder's key")
    );
    for (alias, index) in [("mac-1", 1), ("mac-2", 2)] {
        let problem = format!(r#"builders[{index}].crossBuild."g" needs an outputs list for the repo on the same entry"#);
        assert_eq!(
            config.cross_build_rid(&entry_builder(&config, alias), "g"),
            Err(problem.as_str()),
            "{alias}"
        );
    }
    assert_eq!(
        config.cross_build_rid(&entry_builder(&config, "mac-3"), "g"),
        Ok(Some("win-x64")),
        "another entry's problem leaves this one's cross build"
    );
    assert_eq!(config.builder_entries().count(), 4);
    assert_eq!(
        config.cross_build_problems(),
        [
            "builders[0].crossBuild is a macos builder's key",
            r#"builders[1].crossBuild."g" needs an outputs list for the repo on the same entry"#,
            r#"builders[2].crossBuild."g" needs an outputs list for the repo on the same entry"#,
        ],
        "one reason per bad entry, in file order"
    );
}
