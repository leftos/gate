//! The edit of one list in the text of a repo's own routing declaration: what an add and a remove write, what stays as it
//! was, the lines they say, and what refuses them.

use gate_router::routing_file::read_lists;
use gate_router::{BuilderOs, EditVerb, ListEdit, ListKey, edit_own_list};

/// The comment a new file starts with.
const HEADER: &str = "# What gate routes for this repo, and what a routed run sends and brings back.\n\n";

fn inputs() -> ListKey {
    ListKey::of_section("inputs", BuilderOs::Windows).expect("inputs is a list")
}

fn macos() -> ListKey {
    ListKey::of_section("repos", BuilderOs::Macos).expect("repos is a list")
}

fn edit(own: Option<&str>, key: ListKey, verb: EditVerb, entries: &[&str]) -> ListEdit {
    let entries: Vec<String> = entries.iter().map(|&entry| entry.to_owned()).collect();
    edit_own_list(own.map(str::as_bytes), key, verb, &entries).expect("the edit is made")
}

/// The whole text an add of entries to inputs makes of own.
fn added(own: &str, entries: &[&str]) -> String {
    edit(Some(own), inputs(), EditVerb::Add, entries).text.expect("the list changes")
}

/// The whole text a remove of entry from inputs makes of own.
fn removed(own: &str, entry: &str) -> String {
    edit(Some(own), inputs(), EditVerb::Remove, &[entry]).text.expect("the list changes")
}

fn refusal(own: &str, entry: &str) -> String {
    let refused = edit_own_list(Some(own.as_bytes()), inputs(), EditVerb::Add, &[entry.to_owned()]);
    refused.expect_err("the edit is refused").to_string()
}

#[test]
fn only_the_sections_a_file_declares_as_lists_have_a_key() {
    for (section, name) in [
        ("repos", "patterns.macos"),
        ("inputs", "inputs"),
        ("outputs", "outputs"),
        ("failureOutputs", "failureOutputs"),
        ("noOutputs", "noOutputs"),
        ("carriedFolders", "carriedFolders"),
    ] {
        let key = ListKey::of_section(section, BuilderOs::Macos).expect("the section has a key");
        assert_eq!(key.name(), name);
    }
    for section in ["first", "patterns", "sendBuild", "requireSiblings", "repoRouting"] {
        assert_eq!(ListKey::of_section(section, BuilderOs::Macos), None, "{section}");
    }
}

#[test]
fn an_add_to_a_list_of_one_entry_a_line_goes_on_a_new_last_line() {
    assert_eq!(
        added("# ours\ninputs = [\n  'a',\n  'b',\n] # end\noutputs = ['x']\n", &["c", "d"]),
        "# ours\ninputs = [\n  'a',\n  'b',\n  \"c\",\n  \"d\",\n] # end\noutputs = ['x']\n"
    );
    assert_eq!(
        added("inputs = [\n\t'a',\n\t'b'\n]\n", &["c"]),
        "inputs = [\n\t'a',\n\t'b',\n\t\"c\",\n]\n",
        "a list with no trailing comma gains one"
    );
    let own = "[patterns]\nwindows = ['w']\nmacos = [\n    'a',\n]\n";
    assert_eq!(
        edit(Some(own), macos(), EditVerb::Add, &["b"]).text.as_deref(),
        Some("[patterns]\nwindows = ['w']\nmacos = [\n    'a',\n    \"b\",\n]\n")
    );
}

#[test]
fn an_add_to_a_list_on_one_line_stays_on_it() {
    for (own, expected) in [
        ("inputs = ['a']  # why, all\n", "inputs = ['a', \"c\"]  # why, all\n"),
        ("inputs = [ 'a', 'b' ]\n", "inputs = [ 'a', 'b', \"c\" ]\n"),
        ("inputs = ['a', 'b',]\n", "inputs = ['a', 'b', \"c\",]\n"),
    ] {
        assert_eq!(added(own, &["c"]), expected);
    }
    for own in [
        "[patterns]\nmacos = ['a']\n",
        "patterns.macos = ['a']\n",
        "patterns = { macos = ['a'] }\n",
    ] {
        assert_eq!(
            edit(Some(own), macos(), EditVerb::Add, &["b"]).text,
            Some(own.replace("'a'", "'a', \"b\""))
        );
    }
}

#[test]
fn an_add_to_an_empty_list_lays_it_out_one_entry_a_line() {
    assert_eq!(
        added("inputs = [] # none\n", &["a", "b"]),
        "inputs = [\n    \"a\",\n    \"b\",\n] # none\n"
    );
    assert_eq!(
        added("inputs = [\n    # none yet\n]\n", &["a"]),
        "inputs = [\n    # none yet\n    \"a\",\n]\n"
    );
    assert_eq!(
        edit(Some("[patterns]\nmacos = []\n"), macos(), EditVerb::Add, &["a"]).text.as_deref(),
        Some("[patterns]\nmacos = [\n    \"a\",\n]\n")
    );
}

#[test]
fn an_add_where_there_is_no_key_makes_it() {
    let list = "[\n    \"a\",\n    \"b\",\n]\n";
    let both = ["a", "b", "a"];
    assert_eq!(edit(None, inputs(), EditVerb::Add, &both).text, Some(format!("{HEADER}inputs = {list}")));
    assert_eq!(
        edit(None, macos(), EditVerb::Add, &both).text,
        Some(format!("{HEADER}[patterns]\nmacos = {list}"))
    );
    assert_eq!(
        added("# ours\noutputs = ['x'] # all\n", &both),
        format!("# ours\noutputs = ['x'] # all\ninputs = {list}")
    );
    assert_eq!(
        edit(Some("outputs = ['x']\n"), macos(), EditVerb::Add, &both).text,
        Some(format!("outputs = ['x']\n\n[patterns]\nmacos = {list}"))
    );
    let own = "[patterns]\nwindows = ['x'] # all\n";
    assert_eq!(edit(Some(own), macos(), EditVerb::Add, &both).text, Some(format!("{own}macos = {list}")));
}

#[test]
fn a_comment_after_the_last_entry_stays_on_its_line_when_one_is_added() {
    for (own, expected) in [
        ("inputs = [\n    'a', # why, a\n]\n", "inputs = [\n    'a', # why, a\n    \"c\",\n]\n"),
        ("inputs = [\n    'a' # why, a\n]\n", "inputs = [\n    'a', # why, a\n    \"c\",\n]\n"),
        ("inputs = ['a', # why\n]\n", "inputs = ['a', # why\n    \"c\",\n]\n"),
        (
            "inputs = [\n    'a',\n    # 'old',\n]\n",
            "inputs = [\n    'a',\n    \"c\",\n    # 'old',\n]\n",
        ),
    ] {
        assert_eq!(added(own, &["c"]), expected);
    }
}

#[test]
fn a_comment_above_a_removed_entry_stays_when_another_entry_follows_directly() {
    let own = "inputs = [\n    # Rust\n    'build', # why\n    'test',\n]\n";
    assert_eq!(removed(own, "build"), "inputs = [\n    # Rust\n    'test',\n]\n");
    assert_eq!(
        removed("inputs = [\n    'build',\n    'test',\n]\n", "build"),
        "inputs = [\n    'test',\n]\n",
        "no comment above"
    );
    let both = edit(Some(own), inputs(), EditVerb::Remove, &["build", "test"]);
    assert_eq!(both.text.as_deref(), Some("inputs = []\n"), "the heading goes with the last of its group");
    for (own, expected) in [
        ("inputs = [\n    # Rust\n    'build',\n\n    'x',\n]\n", "inputs = [\n\n    'x',\n]\n"),
        (
            "inputs = [\n    # Rust\n    'build',\n    # Other\n    'x',\n]\n",
            "inputs = [\n    # Other\n    'x',\n]\n",
        ),
        ("inputs = [\n    'x',\n    # Rust\n    'build',\n]\n", "inputs = [\n    'x',\n]\n"),
    ] {
        assert_eq!(removed(own, "build"), expected, "{own}");
    }
}

#[test]
fn a_comment_above_a_removed_entry_goes_with_it_when_no_other_entry_can_have_it() {
    let own = "inputs = [\n    # first\n    'a',\n    # why b,\n    # and more\n    'b',\n    # last\n    'c',\n]\n";
    assert_eq!(removed(own, "b"), "inputs = [\n    # first\n    'a',\n    # last\n    'c',\n]\n");
    assert_eq!(
        removed(own, "a"),
        "inputs = [\n    # why b,\n    # and more\n    'b',\n    # last\n    'c',\n]\n"
    );
    assert_eq!(
        removed(own, "c"),
        "inputs = [\n    # first\n    'a',\n    # why b,\n    # and more\n    'b',\n]\n"
    );
    assert_eq!(
        removed("inputs = [\n    # the maps\n\n    'a',\n]\n", "a"),
        "inputs = [\n    # the maps\n\n]\n",
        "a comment set apart by a blank line is not the entry's"
    );
}

#[test]
fn a_comment_after_a_removed_entry_goes_and_the_one_before_it_stays() {
    let own = "inputs = [ # all\n    'a', # why, a\n    'b', # why, b\n    'c' # why c\n]\n";
    assert_eq!(removed(own, "a"), "inputs = [ # all\n    'b', # why, b\n    'c' # why c\n]\n");
    assert_eq!(removed(own, "b"), "inputs = [ # all\n    'a', # why, a\n    'c' # why c\n]\n");
    assert_eq!(removed(own, "c"), "inputs = [ # all\n    'a', # why, a\n    'b', # why, b\n]\n");
    let shared = "inputs = ['a', # why a\n    'b', 'c', # why c\n    'd']\n";
    assert_eq!(removed(shared, "a"), "inputs = [\n    'b', 'c', # why c\n    'd']\n");
    assert_eq!(removed(shared, "b"), "inputs = ['a', # why a\n    'c', # why c\n    'd']\n");
    assert_eq!(removed(shared, "c"), "inputs = ['a', # why a\n    'b',\n    'd']\n");
    assert_eq!(removed(shared, "d"), "inputs = ['a', # why a\n    'b', 'c', # why c\n]\n");
}

#[test]
fn a_remove_from_a_list_on_one_line_keeps_the_rest_of_it() {
    let own = "inputs = [ 'a', 'b', 'c' ] # all\n";
    assert_eq!(removed(own, "a"), "inputs = [ 'b', 'c' ] # all\n");
    assert_eq!(removed(own, "b"), "inputs = [ 'a', 'c' ] # all\n");
    assert_eq!(removed(own, "c"), "inputs = [ 'a', 'b' ] # all\n");
    assert_eq!(removed("inputs = ['a', 'b',]\n", "b"), "inputs = ['a',]\n");
}

#[test]
fn a_remove_of_the_last_entry_left_leaves_an_empty_list() {
    for own in [
        "inputs = ['a'] # all\n",
        "inputs = [ 'a', ] # all\n",
        "inputs = [\n    # why\n    'a', # so\n] # all\n",
    ] {
        assert_eq!(removed(own, "a"), "inputs = [] # all\n", "{own}");
    }
    let edit = edit(Some("inputs = [\n    'a',\n    'b',\n]\n"), inputs(), EditVerb::Remove, &["a", "b"]);
    assert_eq!(edit.text.as_deref(), Some("inputs = []\n"));
    assert_eq!(
        removed("inputs = [\n    'a',\n    # 'old',\n]\n", "a"),
        "inputs = [\n    # 'old',\n]\n",
        "a comment that is not the entry's stays"
    );
}

#[test]
fn a_remove_takes_an_entry_listed_twice_both_times() {
    assert_eq!(
        removed("inputs = [\n    'a',\n    'b',\n    \"a\",\n]\n", "a"),
        "inputs = [\n    'b',\n]\n"
    );
}

#[test]
fn each_entry_has_its_line_and_an_edit_that_changes_nothing_has_no_text() {
    let own = Some("inputs = ['a']\n");
    let add = edit(own, inputs(), EditVerb::Add, &["a", "b\u{1b}", "b\u{1b}"]);
    assert_eq!(add.lines, ["unchanged (already has a)", r"+ b\u{1b}", r"unchanged (already has b\u{1b})"]);
    let remove = edit(own, inputs(), EditVerb::Remove, &["a", "a", "c"]);
    assert_eq!(remove.lines, ["- a", "absent (no a)", "absent (no c)"]);

    let same = edit(own, inputs(), EditVerb::Add, &["a"]);
    assert_eq!((same.text, same.lines), (None, vec!["unchanged (already has a)".to_owned()]));
    for (own, key) in [(own, inputs()), (own, macos()), (None, inputs())] {
        let absent = edit(own, key, EditVerb::Remove, &["c"]);
        assert_eq!((absent.text, absent.lines), (None, vec!["absent (no c)".to_owned()]));
    }
}

#[test]
fn a_file_with_a_problem_and_an_entry_that_makes_one_are_refused() {
    assert_eq!(refusal("inputs = ['']\n", "a"), "the file has a problem: inputs[0] is empty");
    let why = "the file would have a problem: inputs[1] starts with /: \"/b\"";
    assert_eq!(refusal("inputs = ['a']\n", "/b"), why);
}

#[test]
fn a_byte_order_mark_and_crlf_stay() {
    let windows = |text: &str| format!("\u{feff}{}", text.replace('\n', "\r\n"));
    let own = "# ours\ninputs = [\n    'a', # why\n    'b',\n]\n";
    assert_eq!(
        added(&windows(own), &["c"]),
        windows("# ours\ninputs = [\n    'a', # why\n    'b',\n    \"c\",\n]\n")
    );
    assert_eq!(removed(&windows(own), "b"), windows("# ours\ninputs = [\n    'a', # why\n]\n"));
}

#[test]
fn an_entry_with_quotes_and_backslashes_reads_back_equal() {
    let pattern = r#"pwsh -c "it's" .\tools\*"#;
    let own = Some("[patterns]\nmacos = ['a']\n");

    let text = edit(own, macos(), EditVerb::Add, &[pattern]).text.expect("the list changes");

    let lists = read_lists(text.as_bytes()).expect("the file reads");
    let macos = lists.patterns.macos.expect("the file has macOS patterns");
    assert_eq!(
        macos.iter().map(gate_router::Pattern::as_str).collect::<Vec<_>>(),
        ["a", pattern],
        "{text}"
    );
}
