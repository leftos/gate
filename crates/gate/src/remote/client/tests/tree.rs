//! The tree's listing, its manifest and its project files, and the reboot line.

use super::*;

#[test]
fn only_the_whole_reboot_line_says_a_reboot_is_pending() {
    assert!(reboot_pending(&lines(&["gate: remote version 0.1.0", "gate: remote reboot pending"])));
    assert!(
        !reboot_pending(&lines(&["gate: remote reboot pending since Tuesday"])),
        "a longer line with the prefix is no reboot line"
    );
    assert!(!reboot_pending(&lines(&["gate: remote version 0.1.0"])), "no reboot line says none");
}

#[test]
fn a_listing_reads_each_entry_s_mode_type_object_size_and_path() {
    let listing = "100644 blob 0123456789abcdef0123456789abcdef01234567      21\t.gate/toolchain.toml\0\
                   040000 tree 0123456789abcdef0123456789abcdef01234567       -\tsrc dir\0";
    assert_eq!(
        entries_of(listing),
        Some(vec![
            Entry {
                size: Some(21),
                ..entry("100644", "blob", ".gate/toolchain.toml")
            },
            entry("040000", "tree", "src dir")
        ])
    );
    assert_eq!(entries_of(""), Some(Vec::new()));
    assert_eq!(entries_of("100644 blob\0"), None, "no tab");
    assert_eq!(entries_of("100644 blob x\ta\0"), None, "three words");
    assert_eq!(entries_of("100644 blob x y\ta\0"), None, "a size that is no number");
    assert_eq!(entries_of("100644 blob x 1 z\ta\0"), None, "five words");
}

#[test]
fn the_lfs_listing_takes_small_regular_blobs_and_sees_any_attributes_file() {
    let sized = |mode: &str, kind: &str, size: Option<u64>, path: &str| Entry {
        size,
        ..entry(mode, kind, path)
    };
    let entries = [
        sized("100644", "blob", Some(1024), "a.bin"),
        sized("100644", "blob", Some(1025), "big.bin"),
        sized("120000", "blob", Some(5), "link.bin"),
        sized("160000", "commit", None, "sub"),
        sized("040000", "tree", None, "deep"),
    ];
    let small = small_blobs_of(&entries);
    let paths: Vec<&str> = small.blobs.iter().map(|blob| blob.path.as_str()).collect();
    assert_eq!(paths, ["a.bin"]);
    assert!(!small.attributes);
    let with = [sized("100644", "blob", Some(4000), "deep/.gitattributes")];
    assert!(small_blobs_of(&with).attributes, "an attributes file of any size, at any depth");
}

/// The manifest is found in one recursive listing that names folders too, as `git ls-tree -r -t -z` gives it: the
/// exact spelling at the repo root is read, a case variant alone is, two at once differ only in letter case, a
/// `.gate` that is no folder holds no manifest at all, a folder at the manifest's path is no file, and a
/// `.gate/toolchain.toml` below the root is not the repo's.
#[test]
fn the_manifest_is_found_in_one_recursive_listing() {
    let oid = "0123456789abcdef0123456789abcdef01234567";
    // As `git ls-tree -l` lists them: a blob's size, padded, and `-` for a folder.
    let record = |mode: &str, kind: &str, name: &str| {
        let size = if kind == "blob" { "3" } else { "-" };
        format!("{mode} {kind} {oid} {size:>7}\t{name}\0")
    };
    let tree = |name: &str| record("040000", "tree", name);
    let blob = |name: &str| record("100644", "blob", name);
    let found = |listing: &str| -> Option<Result<Entry, String>> {
        let entries = entries_of(listing).expect("the listing reads");
        manifest_entry(&entries).map(|matched| matched.map(|hit| entry(&hit.mode, &hit.kind, &hit.path)))
    };

    let exact = format!("{}{}{}", blob("a.txt"), tree(".gate"), blob(".gate/toolchain.toml"));
    assert_eq!(
        found(&exact),
        Some(Ok(entry("100644", "blob", ".gate/toolchain.toml"))),
        "the folder and the name as spelled"
    );

    let variant = format!("{}{}", tree(".Gate"), blob(".Gate/Toolchain.TOML"));
    assert_eq!(
        found(&variant),
        Some(Ok(entry("100644", "blob", ".Gate/Toolchain.TOML"))),
        "a case variant alone is read too"
    );

    let both = format!("{}{}{}", tree(".Gate"), blob(".Gate/toolchain.toml"), blob(".Gate/Toolchain.TOML"));
    assert_eq!(
        found(&both),
        Some(Err(".Gate/toolchain.toml and .Gate/Toolchain.TOML differ only in letter case".to_owned()))
    );

    assert_eq!(found(&blob(".gate")), None, "a .gate that is no folder holds no manifest");

    let folder = format!("{}{}{}", tree(".gate"), tree(".gate/toolchain.toml"), blob(".gate/toolchain.toml/x"));
    assert_eq!(found(&folder), Some(Err(".gate/toolchain.toml is a folder, not a file".to_owned())));

    let nested = format!("{}{}{}", tree("sub"), tree("sub/.gate"), blob("sub/.gate/toolchain.toml"));
    assert_eq!(found(&nested), None, "a manifest below the root is not the repo's");
}

#[test]
fn the_manifest_is_a_regular_file_at_the_root_whatever_its_letter_case() {
    let file = [entry("100644", "blob", "a.txt"), entry("100644", "blob", ".gate/toolchain.toml")];
    assert_eq!(manifest_entry(&file), Some(Ok(&file[1])));
    let executable = [entry("100755", "blob", ".Gate/Toolchain.TOML")];
    assert_eq!(manifest_entry(&executable), Some(Ok(&executable[0])));
    assert_eq!(
        manifest_entry(&[entry("100644", "blob", "x/.gate/toolchain.toml")]),
        None,
        "not at the root"
    );
    assert_eq!(manifest_entry(&[]), None);
}

#[test]
fn a_manifest_that_is_a_submodule_a_symlink_or_a_folder_is_not_read() {
    for (mode, kind, why) in [
        ("160000", "commit", ".gate/toolchain.toml is a submodule, not a file"),
        ("120000", "blob", ".gate/toolchain.toml is a symbolic link, not a file"),
        ("040000", "tree", ".gate/toolchain.toml is a folder, not a file"),
        ("100664", "blob", ".gate/toolchain.toml is not a regular file (mode 100664)"),
    ] {
        let entries = [entry(mode, kind, ".gate/toolchain.toml")];
        assert_eq!(manifest_entry(&entries), Some(Err(why.to_owned())), "{mode} {kind}");
    }
}

#[test]
fn two_manifests_that_differ_only_in_case_are_not_read_unless_one_is_spelled_exactly() {
    let two = [
        entry("100644", "blob", ".Gate/toolchain.toml"),
        entry("100644", "blob", ".gate/Toolchain.toml"),
    ];
    assert_eq!(
        manifest_entry(&two),
        Some(Err(".Gate/toolchain.toml and .gate/Toolchain.toml differ only in letter case".to_owned()))
    );
    let exact = [
        entry("100644", "blob", ".GATE/toolchain.toml"),
        entry("100644", "blob", ".gate/toolchain.toml"),
    ];
    assert_eq!(manifest_entry(&exact), Some(Ok(&exact[1])), "the exact spelling wins");
    let exact_link = [
        entry("100644", "blob", ".GATE/toolchain.toml"),
        entry("120000", "blob", ".gate/toolchain.toml"),
    ];
    assert_eq!(
        manifest_entry(&exact_link),
        Some(Err(".GATE/toolchain.toml and .gate/toolchain.toml differ only in letter case".to_owned())),
        "an exact spelling that is no regular file wins nothing"
    );
}

/// The pin the version text `text` spells, as a repo writes one.
fn pin_of(text: &str) -> Pin {
    Pin::parse(text).expect("a pin")
}

/// A repo's project files are the tree's entries whose name ends in `.csproj`, at any depth and in either letter
/// case — a folder named like one is no file at all and is left out — and each names the `Godot.NET.Sdk` version
/// the root `Sdk` attribute pins; the same version twice is one pin.
#[test]
fn csproj_pins_are_read_from_the_tree() {
    let entries = [
        entry("100644", "blob", "a.txt"),
        entry("100644", "blob", "src/App/App.csproj"),
        entry("100644", "blob", "Sub/Game.CSProj"),
        entry("040000", "tree", "folder.csproj"),
        entry("100644", "blob", "x.csproj/y.txt"),
    ];
    let mut asked: Vec<String> = Vec::new();
    let (pins, skips) = csproj_pins(
        &entries,
        |files| Ok(files.iter().map(|_| 40_u64).collect()),
        |files| {
            asked.extend(files.iter().map(|file| file.path.clone()));
            Ok(files.iter().map(|_| b"<Project Sdk=\"Godot.NET.Sdk/4.7.2\">".to_vec()).collect())
        },
    )
    .expect("no git failure");

    assert_eq!(
        asked,
        ["src/App/App.csproj", "Sub/Game.CSProj"],
        "any depth, either letter case, no folder, nothing else"
    );
    assert_eq!(pins, [pin_of("4.7.2")], "the same version pinned twice is one");
    assert_eq!(skips, Vec::<String>::new());
}

/// What the sizes say decides what is read: a project file past [`CSPROJ_BYTES`] is skipped with its line and never
/// handed to the read, where a file that is no file at all and one whose text is not UTF-8 are skipped with theirs,
/// and the file beside them that reads still pins.
#[test]
fn a_csproj_over_its_cap_is_skipped_with_its_line() {
    let entries = [
        entry("100644", "blob", "big.csproj"),
        entry("100644", "blob", "odd.csproj"),
        entry("120000", "blob", "link.csproj"),
        entry("100644", "blob", "ok.csproj"),
    ];
    let mut asked: Vec<String> = Vec::new();
    let (pins, skips) = csproj_pins(
        &entries,
        |files| {
            assert_eq!(files.len(), 3, "a file that is no regular file is not weighed");
            Ok(vec![CSPROJ_BYTES as u64 + 1, 4, 20])
        },
        |files| {
            asked.extend(files.iter().map(|file| file.path.clone()));
            Ok(vec![vec![0xff, 0xfe], b"<Project Sdk=\"Godot.NET.Sdk/4.7.2\">".to_vec()])
        },
    )
    .expect("no git failure");

    assert_eq!(asked, ["odd.csproj", "ok.csproj"], "the file past its cap is never read");
    assert_eq!(pins, [pin_of("4.7.2")], "the file that reads still pins");
    assert_eq!(skips.len(), 3, "{skips:?}");
    assert_eq!(
        skips[0],
        "gate: cannot read the Godot pin of link.csproj: it is a symbolic link, not a file; not checking it"
    );
    assert_eq!(
        skips[1],
        "gate: cannot read the Godot pin of big.csproj: its text is more than 256 KiB; not checking it"
    );
    assert_eq!(
        skips[2],
        "gate: cannot read the Godot pin of odd.csproj: not valid UTF-8; not checking it"
    );
}

/// Only the first sixty-four project files are read, and one line names how many were left past the cap.
#[test]
fn at_most_64_csproj_files_are_read() {
    let entries: Vec<Entry> = (0..65).map(|at| entry("100644", "blob", &format!("p{at:02}.csproj"))).collect();
    let mut read = 0;
    let (pins, skips) = csproj_pins(
        &entries,
        |files| Ok(files.iter().map(|_| 40_u64).collect()),
        |files| {
            read += files.len();
            Ok(files.iter().map(|_| Vec::<u8>::new()).collect())
        },
    )
    .expect("no git failure");

    assert_eq!(read, CSPROJ_FILES, "sixty-four is the most");
    assert_eq!(pins, Vec::<Pin>::new());
    assert_eq!(skips, ["gate: 1 more project files not read for a Godot pin; not checking them"]);
}
