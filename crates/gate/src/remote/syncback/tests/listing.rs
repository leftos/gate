//! A back commit's listing, the names it may not write, and the attributes its blobs are read with.

use super::*;

#[test]
fn a_back_commit_may_not_touch_git_s_own_files_or_make_a_link_or_a_submodule() {
    let plain = entry("100644", "100644", "M", &["src/a.txt"]);
    let added = entry("000000", "100755", "A", &["run.sh"]);
    assert_eq!(forbidden(&format!("{plain}{added}")), None, "files git does not read itself");
    assert_eq!(forbidden(""), None, "no change");
    for (listing, path) in [
        (entry("100644", "100644", "M", &[".gitignore"]), ".gitignore"),
        (entry("000000", "100644", "A", &["sub/.GitAttributes"]), "sub/.GitAttributes"),
        (entry("000000", "100644", "A", &[".gitmodules"]), ".gitmodules"),
        (
            entry("000000", "100644", "A", &["deep/.git/hooks/pre-commit"]),
            "deep/.git/hooks/pre-commit",
        ),
        (entry("000000", "120000", "A", &["link"]), "link"),
        (entry("100644", "120000", "T", &["was-a-file"]), "was-a-file"),
        (entry("000000", "160000", "A", &["vendor/lib"]), "vendor/lib"),
        (entry("100644", "100644", "R100", &["a.txt", ".gitignore"]), ".gitignore"),
    ] {
        assert_eq!(forbidden(&format!("{plain}{listing}")), Some(path.to_owned()), "{listing:?}");
    }
    let deleted_link = entry("120000", "000000", "D", &["old-link"]);
    assert_eq!(forbidden(&deleted_link), None, "a link the back commit removes");
    let first = format!(
        "{}{}",
        entry("000000", "120000", "A", &["one"]),
        entry("000000", "100644", "A", &[".gitignore"])
    );
    assert_eq!(forbidden(&first), Some("one".to_owned()), "the first path it names");
}

/// The blob ids of the files the `diff-tree -r -z --raw` `listing` writes, in its order.
fn ids(listing: &str) -> Vec<&str> {
    written_blobs(listing).iter().map(|file| file.id).collect()
}

/// One entry of `diff-tree -r -z --raw` whose new blob is `new_id`: its modes, its change and its paths.
fn written_entry(old: &str, new: &str, new_id: &str, change: &str, paths: &[&str]) -> String {
    let mut text = format!(":{old} {new} {SNAPSHOT} {new_id} {change}\0");
    for path in paths {
        text.push_str(path);
        text.push('\0');
    }
    text
}

#[test]
fn a_back_commit_counts_each_path_it_writes_and_nothing_it_deletes() {
    let shared = "1111111111111111111111111111111111111111";
    let other = "2222222222222222222222222222222222222222";
    let zeros = "0000000000000000000000000000000000000000";
    let listing = [
        written_entry("000000", "100644", shared, "A", &["a.bin"]),
        written_entry("000000", "100755", shared, "A", &["run.sh"]),
        written_entry("100644", "100644", other, "M", &["c.txt"]),
        written_entry("100644", "000000", zeros, "D", &["gone.txt"]),
        written_entry("100644", "100644", other, "R100", &[":100644 100644 x y A", "renamed.txt"]),
    ]
    .concat();

    let blobs = ids(&listing);

    assert_eq!(blobs, [shared, shared, other, other], "per path, the deletion left out");
    assert_eq!(total("5\n5\n7\n7\n", &blobs, &[1; 4]), Ok(24), "a blob two paths share counts twice");
    assert_eq!(ids(""), Vec::<&str>::new(), "no change writes nothing");
    assert_eq!(total("", &[], &[]), Ok(0));
    assert_eq!(
        total("18446744073709551615\n1\n", &[shared, other], &[1, 1]),
        Ok(u64::MAX),
        "the sum stops at the most a u64 holds"
    );
}

/// A path field is read by its entry's count, so a name that starts with `:` and looks like a header is a path: the
/// first entry writes that name, and the next real entry's link is still seen.
#[test]
fn a_path_that_looks_like_a_header_is_read_as_a_path() {
    let zeros = "0000000000000000000000000000000000000000";
    let first = "1111111111111111111111111111111111111111";
    let second = "2222222222222222222222222222222222222222";
    let crafted = ":000000 120000 aaaa bbbb A";
    let listing = format!(":000000 100644 {zeros} {first} A\0{crafted}\0:000000 120000 {zeros} {second} A\0evil\0");

    let read = entries(&listing);

    let paths: Vec<&[&str]> = read.iter().map(|entry| entry.paths.as_slice()).collect();
    assert_eq!(paths, [&[crafted][..], &["evil"][..]]);
    assert_eq!(forbidden(&listing), Some("evil".to_owned()), "the link the second entry makes");
    assert_eq!(ids(&listing), [first], "the crafted name is a file the first entry writes");
}

#[test]
fn an_answer_that_is_not_a_size_for_each_blob_is_never_a_size() {
    let id = "1111111111111111111111111111111111111111";
    assert_eq!(
        total(&format!("{id} missing\n"), &[id], &[1]),
        Err(format!("it answered '{id} missing' for {id}"))
    );
    assert_eq!(total("5\n", &[id, id], &[1, 1]), Err("it answered 1 line(s) for 2 object(s)".to_owned()));
    assert_eq!(total("5\n5\n", &[id], &[1]), Err("it answered 2 line(s) for 1 object(s)".to_owned()));
    assert_eq!(total("-1\n", &[id], &[1]), Err(format!("it answered '-1' for {id}")));
}

#[test]
fn a_back_commit_that_writes_one_byte_past_the_cap_is_refused() {
    assert_eq!(written_line(1_048_576, 1_048_576, SNAPSHOT, BACK), None, "the cap itself passes");
    assert_eq!(
        written_line(1_048_577, 1_048_576, SNAPSHOT, BACK).as_deref(),
        Some("gate: remote changes not applied: they would write 1.0 MiB into the worktree, more than 1.0 MiB; see git diff b8a48121 8e8777a0")
    );
    assert_eq!(
        written_line(8_388_608, 1_048_576, SNAPSHOT, BACK).as_deref(),
        Some("gate: remote changes not applied: they would write 8.0 MiB into the worktree, more than 1.0 MiB; see git diff b8a48121 8e8777a0")
    );
}

/// Every attribute of a path not given: what `git check-attr` says of a path no attribute file names.
const PLAIN: [&str; 6] = ["unspecified"; 6];

/// The attributes `values` give, in [`ATTRIBUTES`]' order.
fn given(values: [&str; 6]) -> Attributes {
    let [filter, ident, encoding, text, eol, crlf] = values.map(str::to_owned);
    Attributes {
        filter,
        ident,
        encoding,
        text,
        eol,
        crlf,
    }
}

/// What `git check-attr -z` answers for each path and its values, in [`ATTRIBUTES`]' order.
fn answer(paths: &[(&str, [&str; 6])]) -> String {
    let mut text = String::new();
    for (path, values) in paths {
        for (name, value) in ATTRIBUTES.iter().zip(values) {
            text.extend([*path, "\0", name, "\0", value, "\0"]);
        }
    }
    text
}

#[test]
fn check_attr_s_answer_is_read_path_by_path_and_attribute_by_attribute() {
    let lfs = ["lfs", "unspecified", "unspecified", "unset", "unspecified", "unspecified"];
    let whole = answer(&[("a.txt", PLAIN), ("b.lfs", lfs)]);

    assert_eq!(read_attributes(&whole, &["a.txt", "b.lfs"]), Ok(vec![given(PLAIN), given(lfs)]));
    assert_eq!(read_attributes("", &[]), Ok(vec![]), "no path, no answer");
    assert_eq!(
        read_attributes(&answer(&[("c.txt", lfs)]), &["c.txt"]),
        Ok(vec![given(lfs)]),
        "a second slice is read on its own"
    );
    assert_eq!(
        read_attributes(&whole, &["a.txt", "other"]),
        Err("it did not answer filter for other".to_owned()),
        "the wrong path"
    );
    assert_eq!(
        read_attributes(&whole.replacen("\0ident\0", "\0idents\0", 1), &["a.txt", "b.lfs"]),
        Err("it did not answer ident for a.txt".to_owned()),
        "the wrong attribute name"
    );
    assert_eq!(
        read_attributes(&answer(&[("a.txt", PLAIN)]), &["a.txt", "b.lfs"]),
        Err("it did not answer filter for b.lfs".to_owned()),
        "a short answer"
    );
    let cut = whole
        .strip_suffix("b.lfs\0crlf\0unspecified\0")
        .expect("the answer ends with b.lfs's crlf");
    assert_eq!(
        read_attributes(cut, &["a.txt", "b.lfs"]),
        Err("it did not answer crlf for b.lfs".to_owned()),
        "an answer cut short"
    );
    assert_eq!(
        read_attributes(&whole, &["a.txt"]),
        Err("it answered more than the 1 path(s) it was asked".to_owned()),
        "a surplus path"
    );
}

#[test]
fn the_paths_fed_to_check_attr_are_cut_into_slices_that_fit_the_cap() {
    let cost = ATTRIBUTES.len() * (1 + ATTRIBUTE_ROOM);
    let paths = ["a", "b", "c"];

    assert_eq!(attribute_slices(&[], cost), Vec::<&[&str]>::new(), "no path, no slice");
    assert_eq!(attribute_slices(&paths, 3 * cost), [&paths[..]], "exactly at the cap: one slice");
    assert_eq!(
        attribute_slices(&paths, 3 * cost - 1),
        [&paths[..2], &paths[2..]],
        "a byte past the cap: the last path goes on"
    );
    let long = "x".repeat(10 * cost);
    let mixed = ["a", long.as_str(), "b"];
    assert_eq!(
        attribute_slices(&mixed, 2 * cost),
        [&mixed[..1], &mixed[1..2], &mixed[2..]],
        "a path over the cap alone is a slice of its own"
    );
    let many: Vec<String> = (0..50).map(|number| format!("path-{number}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    let slices = attribute_slices(&many, 4 * cost);
    assert!(slices.len() > 1, "{slices:?}");
    assert_eq!(slices.concat(), many, "the slices join back in order");
}

#[test]
fn the_line_end_config_takes_each_key_s_last_value() {
    let native = LineEnds {
        autocrlf: AutoCrlf::False,
        eol_crlf: true,
    };
    assert_eq!(LineEnds::of(""), native, "nothing set: no autocrlf, native CRLF");
    assert_eq!(
        LineEnds::of("core.autocrlf\ntrue\0core.eol\nlf\0core.autocrlf\nfalse\0core.eol\ncrlf\0"),
        native,
        "the last of each key wins"
    );
    assert_eq!(
        LineEnds::of("core.autocrlf\0core.eol\0"),
        LineEnds {
            autocrlf: AutoCrlf::True,
            eol_crlf: true
        },
        "valueless keys"
    );
    assert_eq!(
        LineEnds::of("core.eol\nLF\0core.autocrlf\nINPUT\0"),
        LineEnds {
            autocrlf: AutoCrlf::Input,
            eol_crlf: false
        },
        "values in any letter case"
    );
    assert_eq!(LineEnds::of("user.name\nlf\0core.eolx\nlf\0core.autocrlfx\ntrue\0"), native, "other keys");
}

#[test]
fn core_autocrlf_fails_toward_true() {
    for (value, read) in [
        (None, AutoCrlf::True),
        (Some("yes"), AutoCrlf::True),
        (Some("on"), AutoCrlf::True),
        (Some("1"), AutoCrlf::True),
        (Some("-1"), AutoCrlf::True),
        (Some("0x1"), AutoCrlf::True),
        (Some("1k"), AutoCrlf::True),
        (Some("0"), AutoCrlf::False),
        (Some(""), AutoCrlf::False),
        (Some("FALSE"), AutoCrlf::False),
        (Some("no"), AutoCrlf::False),
        (Some("off"), AutoCrlf::False),
        (Some("INPUT"), AutoCrlf::Input),
    ] {
        assert_eq!(auto_crlf(value), read, "{value:?}");
    }
}

#[test]
fn a_path_counts_as_its_checkout_converts_it() {
    let ends = |autocrlf, eol_crlf| LineEnds { autocrlf, eol_crlf };
    let (auto, lf, native, input) = (
        ends(AutoCrlf::True, false),
        ends(AutoCrlf::False, false),
        ends(AutoCrlf::False, true),
        ends(AutoCrlf::Input, true),
    );
    let u = "unspecified";
    for (values, line_ends, counted) in [
        (PLAIN, lf, 1),
        (PLAIN, auto, 2),
        (PLAIN, native, 1),
        ([u, u, u, "set", u, u], native, 2),
        ([u, u, u, "set", u, u], lf, 1),
        ([u, u, u, "set", u, u], input, 1),
        ([u, u, u, "auto", u, u], native, 2),
        ([u, u, u, "unset", u, u], auto, 1),
        ([u, u, u, "input", u, u], auto, 1),
        ([u, u, u, "set", "lf", u], auto, 1),
        ([u, u, u, u, "lf", u], auto, 1),
        ([u, u, u, u, "crlf", u], lf, 2),
        ([u, u, u, "unset", "crlf", u], lf, 2),
        ([u, u, u, u, u, "set"], native, 2),
        ([u, u, u, u, u, "unset"], auto, 1),
        ([u, u, u, u, u, "input"], auto, 1),
        ([u, u, u, "set", u, "unset"], native, 2),
        ([u, u, "UTF-16", u, u, u], lf, 4),
        ([u, u, "UTF-16", "set", u, u], native, 8),
        ([u, u, "UTF-16", u, "crlf", u], lf, 8),
    ] {
        let attributes = given(values);
        assert_eq!(weight(&attributes, line_ends), counted, "{values:?} under {line_ends:?}");
        assert_eq!(
            converts_to_crlf(&attributes, line_ends),
            matches!(counted, 2 | 8),
            "{values:?} under {line_ends:?}"
        );
    }
}

#[test]
fn a_filter_any_driver_or_none_or_ident_refuses_the_first_path_it_is_on() {
    let u = "unspecified";
    let paths = ["a", "b", "c"];
    let refused = |values: [&str; 6], odd: bool| filtered(&paths, &[given(PLAIN), given(values), given(PLAIN)], odd);

    assert_eq!(refused(PLAIN, false), None, "no filter");
    assert_eq!(refused(["foo", u, u, u, u, u], false), Some(("b", "filter=foo".to_owned())));
    assert_eq!(refused(["set", u, u, u, u, u], false), Some(("b", "filter (no driver)".to_owned())));
    assert_eq!(refused([u, "set", u, u, u, u], false), Some(("b", "ident".to_owned())));
    assert_eq!(
        refused([u, "foo", u, u, u, u], false),
        Some(("b", "ident".to_owned())),
        "an ident with a value"
    );
    assert_eq!(refused(["unset", u, u, u, u, u], false), None, "a filter unset");
    assert_eq!(
        refused(["unset", u, u, u, u, u], true),
        Some(("a", "filter=unspecified".to_owned())),
        "a driver named as a filter not given may be any path's"
    );
    assert!(names_odd_driver("core.eol\nlf\0filter.unset.clean\nx\0"));
    assert!(names_odd_driver("filter.unspecified.smudge\nx\0"));
    assert!(!names_odd_driver("filter.unsets.clean\nx\0filter.lfs.smudge\nx\0"));
    assert!(!names_odd_driver(""));
}

#[test]
fn every_listed_path_is_checked_and_only_the_written_ones_are_counted() {
    let zeros = "0000000000000000000000000000000000000000";
    let new = "1111111111111111111111111111111111111111";
    let listing = [
        written_entry("100644", "000000", zeros, "D", &["gone.x"]),
        written_entry("100644", "100644", new, "R100", &["old.txt", "new.txt"]),
        written_entry("000000", "100644", new, "A", &["added.txt"]),
    ]
    .concat();

    let listed = listed_paths(&listing);
    assert_eq!(listed, ["gone.x", "old.txt", "new.txt", "added.txt"]);
    let written: Vec<&str> = written_blobs(&listing).iter().map(|file| listed[file.at]).collect();
    assert_eq!(written, ["new.txt", "added.txt"], "each written file's place among the listed paths");
}

#[test]
fn a_back_commit_may_not_write_an_lfsconfig_or_any_spelling_of_a_refused_name() {
    for path in [
        ".lfsconfig",
        "sub/.lfsconfig",
        ".LfsConfig",
        ".lfsconfig.",
        ".lfsconfig::$DATA",
        ".lfsconfig. . ",
        r"sub\.gitattributes",
        ".gitignore:stream",
        "GITHUB~1/workflows/x.yml",
        "LFSCON~1",
        "sub/gitatt~1",
        "GIT~1/config",
        "G~1",
        ".gate/routing.toml",
        ".GATE/Routing.TOML",
        ".gate./routing.toml. ",
        ".gate/routing.toml:stream",
        "GATE~1/ROUTIN~1.TOM",
    ] {
        let listing = entry("000000", "100644", "A", &[path]);
        assert_eq!(forbidden(&listing), Some(path.to_owned()), "{path}");
    }
    for path in [
        ".lfsconfig/x",
        "x.lfsconfig",
        "A~1.txt",
        "notes~1.txt",
        "sub/lfs~x",
        "agit~1",
        "sub/.gate/routing.toml",
        ".gate/local.toml",
        ".gate/routing.toml/x",
    ] {
        let listing = entry("000000", "100644", "A", &[path]);
        assert_eq!(forbidden(&listing), None, "{path}");
    }
}

#[test]
fn each_blob_counts_its_weight_and_every_blob_needs_one() {
    let (one, two) = ("1111111111111111111111111111111111111111", "2222222222222222222222222222222222222222");
    assert_eq!(total("5\n7\n", &[one, two], &[2, 8]), Ok(66));
    assert_eq!(total("5\n", &[one], &[]), Err("0 weight(s) were given for 1 object(s)".to_owned()));
    assert_eq!(
        total("18446744073709551615\n", &[one], &[8]),
        Ok(u64::MAX),
        "a weighted size stops at the most a u64 holds"
    );
}
