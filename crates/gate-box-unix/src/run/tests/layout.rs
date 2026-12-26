//! The cases of a run's work folder: its lock, its layout and the checkout into it.

use std::fs;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use gate_wire::stamp::{Tag, unstamped};
use gate_wire::{Refusal, busy_line, checkout_start_line, refused_line};
use serde_json::json;

#[cfg(target_os = "macos")]
use crate::beneath::ANOTHER_VOLUME;
use crate::console::{Output, RecordingSink};
use crate::files::{self, Locked, effective_uid, take_lock};
use crate::run::layout::place_of;
use crate::run::layout::work_cleared;
use crate::run::readying::prepare;
use crate::run::{NotLaidOut, REFUSED_STATUS, Ready};

use super::{Case, KEY, NONCE, after_checkout, decoded, git, git_said, layout_refusal, own_path, quiet_periods, ran, stderr_of, tmp_cleared};

/// `said`, stderr lines of a run of [`NONCE`] whose checkout failed, past the box's checkout start line they start
/// with, which no done line follows.
fn after_checkout_start(said: &[String]) -> &[String] {
    assert_eq!(
        said.first(),
        Some(&checkout_start_line(NONCE)),
        "the checkout's start line comes first: {said:?}"
    );
    said.get(1..).unwrap_or_default()
}

#[test]
fn a_first_run_lays_the_tree_out_checks_the_snapshot_out_and_is_ready_holding_the_lock() {
    let case = Case::new("first");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let payload = decoded(&case.json(&commit, &json!({})));
    let output = Arc::new(Output::new(RecordingSink::default()));

    let mut ready: Ready<'_> = prepare(&payload, &output, quiet_periods(), own_path).expect("the run is ready");
    tmp_cleared(&mut ready);

    assert_eq!(ready.place, PathBuf::from(case.work()));
    assert_eq!(case.head(), commit);
    assert_eq!(fs::read_to_string(format!("{}/a.txt", case.work())).expect("a.txt is checked out"), "a\n");
    let alternates = fs::read_to_string(format!("{}/.git/objects/info/alternates", case.work())).expect("the alternates are written");
    assert_eq!(alternates, format!("{}/objects\n", case.bare()));
    let config = fs::read_to_string(format!("{}/.git/config", case.work())).expect("the tree's config is written");
    assert!(config.contains(&format!("url = {}", case.bare())), "{config}");
    assert!(config.contains("autocrlf = false") && config.contains("eol = lf"), "{config}");
    assert!(matches!(take_lock(Path::new(&case.lock())), Ok(Locked::Busy)), "the lock is held");
    assert!(
        !after_checkout(&stderr_of(&output)).iter().any(|line| line.starts_with("gate")),
        "no gate line: {:?}",
        output.sink().said()
    );
    let raw = output.sink().lines();
    let checkout: Vec<_> = raw
        .iter()
        .map(|(_, line)| unstamped(line))
        .filter(|line| line.text.starts_with("gate-remote-checkout: "))
        .collect();
    assert_eq!(checkout.len(), 2, "{raw:?}");
    assert!(
        checkout.iter().all(|line| line.stamp.is_some() && line.tag == Some(Tag::Gat)),
        "both checkout lines go out on the box's clock, tagged gat: {raw:?}"
    );
    drop(ready);
    assert!(matches!(take_lock(Path::new(&case.lock())), Ok(Locked::Held(_))), "let go once dropped");
}

#[test]
fn a_tree_without_the_line_end_config_gets_it_on_its_next_layout() {
    let case = Case::new("line-ends-again");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    case.laid_out(&commit);
    let work = case.work();
    for setting in ["core.autocrlf", "core.eol"] {
        git(&["-C", &work, "config", "--local", "--unset", setting]);
    }

    case.laid_out(&commit);

    for (setting, value) in [("core.autocrlf", "false"), ("core.eol", "lf")] {
        let (held, _) = git_said(&["-C", &work, "config", "--local", "--get", setting]);
        assert_eq!(held, value, "{setting}");
    }
}

#[test]
fn a_tree_made_anew_drops_its_stale_warm_record() {
    let case = Case::new("made-anew-warm");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let warm = format!("{}.warm", case.work());
    fs::write(&warm, "a".repeat(64)).expect("a warm record is written");

    case.laid_out(&commit);

    assert!(!Path::new(&warm).exists(), "the record of a tree that was gone is removed");
}

#[test]
fn a_run_on_a_held_lock_is_refused_busy_its_tag_just_before_the_busy_line_and_nothing_else() {
    let case = Case::new("busy");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let held = take_lock(Path::new(&case.lock())).expect("the lock opens");
    assert!(matches!(held, Locked::Held(_)));

    let (status, said) = ran(&case.json(&commit, &json!({})));

    assert_eq!(status, REFUSED_STATUS);
    assert_eq!(said, [refused_line(NONCE, Refusal::Busy), busy_line(KEY)]);
    assert!(!Path::new(&case.work()).exists(), "nothing is laid out or checked out");
}

#[test]
fn a_lock_that_cannot_be_opened_fails_the_run_with_its_line() {
    let case = Case::new("lock-folder");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    fs::create_dir(case.lock()).expect("a folder takes the lock's name");

    let (status, said) = ran(&case.json(&commit, &json!({})));

    assert_eq!(status, 1);
    let start = format!("gate: remote could not open the work folder lock {}: ", case.lock());
    assert!(said.len() == 1 && said[0].starts_with(&start), "{said:?}");
}

#[test]
fn a_bare_repository_outside_the_root_is_a_usage_error_before_the_lock() {
    let case = Case::new("bare-outside");
    let bare = format!("{}/other/repo.git", case.root());

    let (status, said) = ran(&case.json(&"a".repeat(40), &json!({ "Bare": bare })));

    assert_eq!(status, 2);
    assert_eq!(
        said,
        [format!("gate: box payload Bare must be <root>/<name>.git to lock its root down: {bare}")]
    );
    assert!(!Path::new(&case.lock()).exists(), "the lock is not taken");
}

#[test]
fn a_link_at_the_bare_repository_fails_the_run_before_the_lock_and_its_target_is_untouched() {
    let case = Case::new("bare-link");
    let target = format!("{}/elsewhere.git", case.root());
    fs::rename(case.bare(), &target).expect("the bare repository is moved aside");
    symlink(&target, case.bare()).expect("the link is made");

    let (status, said) = ran(&case.json(&"a".repeat(40), &json!({})));

    assert_eq!(status, 1);
    assert_eq!(
        said,
        [format!("gate: remote could not create the folder {}: it is a symbolic link", case.bare())]
    );
    assert!(!Path::new(&case.lock()).exists(), "the lock is not taken");
}

#[test]
fn a_lock_file_a_cut_short_git_left_is_removed_and_a_folder_there_is_refused_layout() {
    let case = Case::new("swept");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    case.laid_out(&commit);
    let index_lock = format!("{}/.git/index.lock", case.work());
    fs::write(&index_lock, "").expect("a stale index lock is planted");
    let back_lock = format!("{}/refs/gate-back/{KEY}.lock", case.bare());
    fs::create_dir_all(Path::new(&back_lock).parent().expect("a lock has a folder")).expect("refs/gate-back is made");
    fs::write(&back_lock, "").expect("a stale back ref lock is planted");

    let (status, said) = ran(&case.json(&commit, &json!({})));

    assert_eq!(status, 0, "{said:?}");
    assert!(
        !Path::new(&index_lock).exists() && !Path::new(&back_lock).exists(),
        "the stale locks are removed"
    );

    let head_lock = format!("{}/.git/HEAD.lock", case.work());
    fs::create_dir(&head_lock).expect("a folder takes the lock's name");
    let (status, said) = ran(&case.json(&commit, &json!({})));
    assert_eq!(status, REFUSED_STATUS, "{said:?}");
    assert_eq!(said, layout_refusal(&format!("{head_lock} is a folder where git's lock file goes")));
}

#[test]
fn a_subfolder_outside_the_work_folder_is_refused_and_the_back_ref_deleted() {
    let case = Case::new("subfolder-outside");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    for sub in ["/x", "../k-sibling", "sub/../../x", "..", "../../x"] {
        case.back_ref_set(&commit);

        let (status, said) = ran(&case.json(&commit, &json!({ "Subfolder": sub })));

        assert_eq!(status, 2, "{sub}: {said:?}");
        assert_eq!(said, [format!("gate: remote subfolder {sub} is not a folder inside the work folder")]);
        assert!(!case.has_back_ref(), "{sub}: the back ref is deleted");
        assert!(!Path::new(&case.work()).exists(), "{sub}: nothing is laid out or checked out");
    }
}

#[test]
fn a_subfolder_the_snapshot_links_out_of_the_work_folder_is_refused_after_the_checkout() {
    let case = Case::new("subfolder-link");
    case.snapshot(&[("a.txt", "a\n")]);
    symlink("../..", case.source().join("sub")).expect("the link is made in the snapshot");
    let commit = case.snapshot(&[]);

    let (status, said) = ran(&case.json(&commit, &json!({ "Subfolder": "sub" })));

    assert_eq!(status, 2, "{said:?}");
    assert_eq!(
        after_checkout(&said),
        ["gate: remote subfolder sub is not a folder inside the work folder"]
    );
}

#[test]
fn a_subfolder_is_placed_below_the_work_folder_its_dots_folded() {
    let work = "/r/work/k";
    assert_eq!(place_of(work, ""), Some(PathBuf::from(work)));
    assert_eq!(place_of(work, "sub"), Some(PathBuf::from("/r/work/k/sub")));
    assert_eq!(place_of(work, "sub/../x/./y"), Some(PathBuf::from("/r/work/k/x/y")));
    assert_eq!(place_of(work, "sub/.."), Some(PathBuf::from(work)));
    assert_eq!(place_of(work, "../k/x"), Some(PathBuf::from("/r/work/k/x")), "it climbs out and back in");
    assert_eq!(place_of(work, "../k-sibling"), None);
    assert_eq!(place_of(work, "/r/work/k/x"), None, "a rooted subfolder");
}

#[test]
fn a_work_folder_ending_in_a_separator_is_a_usage_error() {
    let case = Case::new("work-separator");
    let work = format!("{}/", case.work());

    let (status, said) = ran(&case.json(&"a".repeat(40), &json!({ "Work": work })));

    assert_eq!(status, 2);
    assert_eq!(said, [format!("gate: box payload Work must not end with a separator: {work}")]);
}

#[test]
fn an_index_or_a_lock_other_than_the_work_folders_is_a_usage_error() {
    let case = Case::new("index-lock");
    let precious = format!("{}/precious.txt", case.root());
    fs::write(&precious, "keep").expect("the precious file is written");

    let (status, said) = ran(&case.json(&"a".repeat(40), &json!({ "Index": precious })));
    assert_eq!(status, 2);
    assert_eq!(said, [format!("gate: box payload Index must be {}.index", case.work())]);

    let (status, said) = ran(&case.json(&"a".repeat(40), &json!({ "Lock": precious })));
    assert_eq!(status, 2);
    assert_eq!(said, [format!("gate: box payload Lock must be {}.lock", case.work())]);
    assert_eq!(fs::read_to_string(&precious).expect("the precious file is read"), "keep");
}

#[test]
fn a_work_root_holding_a_colon_is_a_usage_error_before_the_lock() {
    let case = Case::rooted("colon-root", "gate:remote");

    let (status, said) = ran(&case.json(&"a".repeat(40), &json!({})));

    assert_eq!(status, 2);
    assert_eq!(
        said,
        [format!(
            "gate: box payload Work must be <root>/work/<key> with no ':' in <root>, which GIT_CEILING_DIRECTORIES cannot hold: {}",
            case.work()
        )]
    );
    assert!(!Path::new(&case.lock()).exists(), "the lock is not taken");
}

#[test]
fn a_failed_fetch_exits_with_git_s_status() {
    let case = Case::new("fetch-failed");

    let (status, said) = ran(&case.json(&"0".repeat(40), &json!({})));

    assert_eq!(status, 128, "{said:?}");
    assert_eq!(
        said.last().map(String::as_str),
        Some("gate: remote fetch failed (status 128)"),
        "{said:?}"
    );
}

#[test]
fn a_subfolder_the_snapshot_lacks_is_a_usage_error() {
    let case = Case::new("subfolder-missing");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    case.laid_out(&commit);

    let (status, said) = ran(&case.json(&commit, &json!({ "Subfolder": "nope" })));

    assert_eq!(status, 2);
    assert_eq!(after_checkout(&said), ["gate: remote subfolder nope does not exist in the snapshot"]);
}

#[test]
fn the_checkout_keeps_ignored_files_removes_untracked_ones_and_deletes_the_back_ref() {
    let case = Case::new("checkout");
    let first = case.snapshot(&[("a.txt", "a\n"), (".gitignore", "ignored.txt\n")]);
    case.back_ref_set(&first);
    case.laid_out(&first);
    assert_eq!(case.head(), first);
    assert!(!case.has_back_ref(), "the earlier run's back ref is deleted");

    let work = PathBuf::from(case.work());
    fs::write(work.join("ignored.txt"), "build output").expect("an ignored file is written");
    fs::write(work.join("untracked.txt"), "stray").expect("an untracked file is written");
    let second = case.snapshot(&[("a.txt", "b\n")]);

    let (status, said) = ran(&case.json(&second, &json!({})));

    assert_eq!(status, 0, "{said:?}");
    assert_eq!(after_checkout(&said), Vec::<String>::new());
    assert_eq!(case.head(), second);
    assert_eq!(fs::read_to_string(work.join("a.txt")).expect("a.txt is checked out"), "b\n");
    assert!(work.join("ignored.txt").exists(), "an ignored file survives");
    assert!(!work.join("untracked.txt").exists(), "an untracked file is removed");
}

#[test]
fn a_snapshot_that_is_not_40_hex_is_a_usage_error_before_the_lock() {
    let case = Case::new("snapshot-refused");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let held = take_lock(Path::new(&case.lock())).expect("the lock opens");
    assert!(matches!(held, Locked::Held(_)));
    let mut absent = case.json(&commit, &json!({}));
    absent.as_object_mut().expect("the payload is an object").remove("Snapshot");
    let (short, upper) = (commit[..39].to_owned(), commit.to_uppercase());

    for (what, json, quoted) in [
        ("a missing key", absent, ""),
        ("a 39-character value", case.json(&short, &json!({})), short.as_str()),
        ("an upper-case sha", case.json(&upper, &json!({})), upper.as_str()),
        ("a non-string value", case.json("", &json!({ "Snapshot": 3 })), "3"),
    ] {
        let (status, said) = ran(&json);

        assert_eq!(status, 2, "{what}: refused before the lock, never busy");
        assert_eq!(
            said,
            [format!("gate: remote run payload's Snapshot '{quoted}' is not a 40-hex commit sha")],
            "{what}"
        );
    }
}

#[test]
fn the_payload_s_snapshot_is_checked_out_not_the_ref_s_tip() {
    let case = Case::new("not-ref-tip");
    let a = case.snapshot(&[("a.txt", "a\n")]);
    let b = case.snapshot(&[("a.txt", "b\n")]);
    assert_ne!(a, b);

    let (status, said) = ran(&case.json(&a, &json!({})));

    assert_eq!(status, 0, "{said:?}");
    assert_eq!(case.head(), a, "the payload's commit is what is checked out");
    assert_eq!(fs::read_to_string(format!("{}/a.txt", case.work())).expect("a.txt is read"), "a\n");
}

/// Points the bare repository's `refs/gate-base/<key>`, the PC's default branch, at `commit`.
fn base_pushed(case: &Case, commit: &str) {
    git(&[
        &format!("--git-dir={}", case.bare()),
        "update-ref",
        &format!("refs/gate-base/{KEY}"),
        commit,
    ]);
}

#[test]
fn a_payload_s_base_names_the_pushed_default_branch_origin_main_in_the_work_repo() {
    let case = Case::new("base");
    let base = case.snapshot(&[("a.txt", "a\n")]);
    base_pushed(&case, &base);
    let commit = case.snapshot(&[("a.txt", "b\n")]);

    let (status, said) = ran(&case.json(&commit, &json!({ "Base": "main" })));

    assert_eq!(status, 0, "{said:?}");
    assert_eq!(case.head(), commit, "the snapshot is checked out");
    assert_eq!(
        git(&["-C", &case.work(), "rev-parse", "refs/remotes/origin/main"]),
        base,
        "origin/main is the pushed refs/gate-base/<key>"
    );
}

#[test]
fn a_payload_without_a_base_makes_no_remote_tracking_ref() {
    let case = Case::new("no-base");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    base_pushed(&case, &commit);

    let (status, said) = ran(&case.json(&commit, &json!({})));

    assert_eq!(status, 0, "{said:?}");
    assert_eq!(
        git(&["-C", &case.work(), "for-each-ref", "refs/remotes/"]),
        "",
        "no Base, no refs/remotes/origin/*"
    );
}

#[test]
fn a_snapshot_missing_after_the_fetch_fails_with_status_1_and_leaves_the_tree_and_the_back_ref() {
    let case = Case::new("snapshot-missing");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    case.laid_out(&commit);
    let untracked = format!("{}/untracked.txt", case.work());
    fs::write(&untracked, "stray").expect("an untracked file is written");
    case.back_ref_set(&commit);
    let absent = "0".repeat(40);

    let (status, said) = ran(&case.json(&absent, &json!({})));

    assert_eq!(status, 1);
    assert_eq!(
        after_checkout_start(&said),
        [format!(
            "gate: remote snapshot {absent} is not in the work folder's repository after the fetch"
        )]
    );
    assert_eq!(case.head(), commit, "HEAD stands");
    assert!(Path::new(&untracked).exists(), "the untracked file stands");
    assert!(case.has_back_ref(), "the back ref stands");
}

#[test]
fn an_identity_name_outside_the_git_identity_is_a_usage_error() {
    let case = Case::new("identity");
    let identity = json!({ "Identity": { "GIT_AUTHOR_NAME": "a", "GIT_CONFIG_COUNT": "1" } });

    let (status, said) = ran(&case.json(&"a".repeat(40), &identity));

    assert_eq!(status, 2);
    assert_eq!(
        said,
        ["gate: box payload Identity may set only GIT_AUTHOR_* and GIT_COMMITTER_* names: GIT_CONFIG_COUNT"]
    );
    assert!(!Path::new(&case.lock()).exists(), "the lock is not taken");
}

#[test]
fn a_malformed_env_is_a_usage_error() {
    let case = Case::new("env");
    for (env, line) in [
        (json!("A=b"), "gate: box payload Env is not an object of texts"),
        (json!({"A": 1}), "gate: box payload Env is not an object of texts"),
        (json!({"ZZ_A_X": "a", "zz_a_x": "b"}), "gate: box payload Env names zz_a_x twice"),
        (
            json!({"MSBUILDUSESERVER": "1"}),
            "gate: box payload Env sets MSBUILDUSESERVER, which the gate sets itself",
        ),
    ] {
        let (status, said) = ran(&case.json(&"a".repeat(40), &json!({ "Env": env })));

        assert_eq!(status, 2, "{line}");
        assert_eq!(said, [line]);
    }
}

#[test]
fn a_malformed_pre_restore_is_a_usage_error() {
    let case = Case::new("pre-restore");
    let line = "gate: box payload PreRestore must be a non-empty list of non-empty texts";
    for pre_restore in [json!("restore p.csproj"), json!([]), json!(["restore", ""]), json!(["restore", 1])] {
        let (status, said) = ran(&case.json(&"a".repeat(40), &json!({ "PreRestore": pre_restore })));

        assert_eq!(status, 2, "{pre_restore}");
        assert_eq!(said, [line], "{pre_restore}");
        assert!(!Path::new(&case.lock()).exists(), "the lock is not taken: {pre_restore}");
    }
}

#[test]
fn a_layout_change_clears_the_whole_work_folder_both_ways() {
    let case = Case::new("pair-relaid");
    let main = case.snapshot(&[("a.txt", "a\n")]);
    let lib = case.lib_snapshot(&[("b.txt", "b\n")]);
    case.laid_out(&main);
    fs::write(format!("{}/left.txt", case.work()), "left\n").expect("a file the single run left is written");
    fs::write(format!("{}.warm", case.work()), "a".repeat(64)).expect("a warm record is written");

    let (status, said) = ran(&case.pair_json(&main, &lib, &json!({})));
    assert_eq!(status, 0, "{said:?}");
    assert_eq!(case.work_names(), ["lib", "repo"], "the single tree is cleared");
    assert_eq!(case.layout_record(), "pair repo lib");
    assert!(
        !Path::new(&format!("{}.warm", case.work())).exists(),
        "the warm record goes with the clear"
    );

    case.laid_out(&main);
    assert_eq!(case.work_names(), [".git", "a.txt"], "the pair's trees are cleared");
    assert_eq!(case.layout_record(), "single");
    assert_eq!(case.head(), main);
}

#[test]
fn a_layout_change_removes_a_link_in_the_work_folder_and_keeps_the_folder_it_leads_to() {
    let case = Case::new("relaid-link");
    let main = case.snapshot(&[("a.txt", "a\n")]);
    let lib = case.lib_snapshot(&[("b.txt", "b\n")]);
    case.laid_out(&main);
    let outside = case.base.with_file_name("outside");
    fs::create_dir_all(&outside).expect("the outside folder is made");
    fs::write(outside.join("kept.txt"), "kept\n").expect("the outside file is written");
    symlink(&outside, format!("{}/out", case.work())).expect("the link in the work folder is made");

    let (status, said) = ran(&case.pair_json(&main, &lib, &json!({})));
    assert_eq!(status, 0, "{said:?}");
    assert_eq!(case.work_names(), ["lib", "repo"], "the link is cleared with the single tree");
    assert_eq!(
        fs::read(outside.join("kept.txt")).expect("the outside file is read"),
        b"kept\n",
        "the folder the link led to keeps its file"
    );
}

/// Why `cleared` refused the clear; the case fails unless it was refused.
#[expect(clippy::panic, reason = "a clear that was not refused must fail the case loudly")]
fn refusal_of(cleared: Result<(), NotLaidOut>) -> String {
    match cleared {
        Err(NotLaidOut::Refused(why)) => why,
        Ok(()) => panic!("the clear went through"),
        Err(NotLaidOut::Busy | NotLaidOut::Failed(_)) => panic!("the clear failed other than refused"),
    }
}

#[test]
fn a_work_folder_that_is_a_link_is_not_cleared_and_the_folder_it_leads_to_kept() {
    let case = Case::new("clear-link");
    let outside = case.base.with_file_name("outside");
    fs::create_dir_all(&outside).expect("the outside folder is made");
    fs::write(outside.join("kept.txt"), "kept\n").expect("the outside file is written");
    symlink(&outside, case.work()).expect("the link at the work folder is made");

    let why = refusal_of(work_cleared(Path::new(&case.work())));
    assert!(why.starts_with("cannot list "), "{why}");
    assert_eq!(fs::read(outside.join("kept.txt")).expect("the outside file is read"), b"kept\n");
}

/// Runs `hdiutil` with `args`; whether it exited 0, and what it said: its exit status, standard output and error.
#[cfg(target_os = "macos")]
#[expect(clippy::disallowed_methods, reason = "the spawn lock is the Windows gate's; this sets a case's volume up")]
fn hdiutil(args: &[&str]) -> (bool, String) {
    let ran = Command::new("hdiutil").args(args).stdin(Stdio::null()).output().expect("hdiutil starts");
    let said = format!(
        "hdiutil {args:?} {}; stdout {:?}; stderr {:?}",
        ran.status,
        String::from_utf8_lossy(&ran.stdout),
        String::from_utf8_lossy(&ran.stderr)
    );
    (ran.status.success(), said)
}

/// A volume attached at `mount` from the disk image `image`; detached and its image removed when the case ends.
#[cfg(target_os = "macos")]
struct Attached {
    mount: String,
    image: String,
}

#[cfg(target_os = "macos")]
impl Drop for Attached {
    fn drop(&mut self) {
        // Best effort: a volume left attached shows in `hdiutil info`, and an image left behind sits in this
        // process's case folder, both named for this process's case.
        let _ = hdiutil(&["detach", "-force", &self.mount]);
        let _ = fs::remove_file(&self.image);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_clear_refuses_a_volume_mounted_in_the_work_folder_and_keeps_its_files() {
    // The mount point in the work folder, and the work folder's child the refusal names.
    for (at, child) in [("mnt", "mnt"), ("a/b/mnt", "a")] {
        let case = Case::new(&format!("clear-mount-{child}"));
        let work = case.work();
        let mount = format!("{work}/{at}");
        fs::create_dir_all(&mount).expect("the mount point is made");
        let image = case.base.with_file_name("volume.dmg");
        let image = image.to_str().expect("the temp folder is UTF-8");
        let volume = format!("gate-clear-{}-{child}", std::process::id());
        let (made, said) = hdiutil(&["create", "-quiet", "-size", "1m", "-fs", "HFS+", "-volname", &volume, image]);
        assert!(made, "the image is made: {said}");
        let (attached, said) = hdiutil(&["attach", "-quiet", "-nobrowse", "-mountpoint", &mount, image]);
        assert!(attached, "the image is attached: {said}");
        let _attached = Attached {
            mount: mount.clone(),
            image: image.to_owned(),
        };
        fs::write(format!("{mount}/kept.txt"), "kept\n").expect("a file on the volume is written");

        let why = refusal_of(work_cleared(Path::new(&work)));
        assert_eq!(why, format!("cannot remove {work}/{child}: {ANOTHER_VOLUME}"), "{at}; attached by {said}");
        assert_eq!(
            fs::read(format!("{mount}/kept.txt")).expect("the volume's file is read"),
            b"kept\n",
            "{at}; attached by {said}"
        );
    }
}

#[test]
fn a_layout_change_removes_the_inputs_record() {
    let case = Case::new("relaid-inputs");
    let main = case.snapshot(&[("a.txt", "a\n")]);
    let lib = case.lib_snapshot(&[("b.txt", "b\n")]);
    case.laid_out(&main);
    let inputs = format!("{}.inputs", case.work());
    fs::write(&inputs, "a record of the single tree's inputs\n").expect("the inputs record is written");

    let (status, said) = ran(&case.pair_json(&main, &lib, &json!({})));
    assert_eq!(status, 0, "{said:?}");
    assert!(!Path::new(&inputs).exists(), "the inputs record goes with the clear");
    assert_eq!(case.layout_record(), "pair repo lib");
}

#[test]
fn another_user_s_folder_is_not_one_the_layout_uses() {
    if effective_uid() == 0 {
        // The case runs as root, whose own folder `/usr` is; no other user's folder is at hand.
        return;
    }
    let line = files::unusable_folder(Path::new("/usr"), false).expect("a root-owned folder is not the box user's");
    let user = files::user_name(effective_uid());
    assert_eq!(
        line,
        crate::lines::FolderFlaw::Failed(format!("gate: remote could not create the folder /usr: it is not owned by {user}"))
    );
}

#[test]
fn a_tree_without_its_head_is_made_again_with_git_init() {
    let case = Case::new("no-head");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    case.laid_out(&commit);
    fs::remove_file(format!("{}/.git/HEAD", case.work())).expect("HEAD is removed");

    let (status, said) = ran(&case.json(&commit, &json!({})));

    assert_eq!(status, 0, "{said:?}");
    assert_eq!(case.head(), commit, "the tree is made again and checked out");
}

#[test]
fn a_link_at_the_tree_s_git_folders_or_files_is_refused_layout_and_its_target_untouched() {
    for (at, kind) in [
        (".git", "folder"),
        (".git/objects", "folder"),
        (".git/objects/info", "folder"),
        (".git/config", "file"),
        (".git/HEAD", "file"),
    ] {
        let case = Case::new("git-link");
        let commit = case.snapshot(&[("a.txt", "a\n")]);
        case.laid_out(&commit);
        let linked = format!("{}/{at}", case.work());
        let target = format!("{}/elsewhere", case.root());
        fs::rename(&linked, &target).expect("the original is moved aside");
        symlink(&target, &linked).expect("the link is made");

        let (status, said) = ran(&case.json(&commit, &json!({})));

        assert_eq!(status, REFUSED_STATUS, "{at}: {said:?}");
        assert_eq!(said, layout_refusal(&format!("{linked} is a link or not a {kind}")), "{at}");
        assert!(fs::symlink_metadata(&linked).expect("the link stands").file_type().is_symlink(), "{at}");
    }
}

#[test]
fn a_tree_s_git_folder_or_file_others_may_write_is_refused_layout_and_left_alone() {
    for (at, mode) in [
        (".git", 0o775),
        (".git/objects", 0o757),
        (".git/objects/info", 0o770),
        (".git/config", 0o666),
        (".git/HEAD", 0o620),
    ] {
        let case = Case::new("git-open");
        let commit = case.snapshot(&[("a.txt", "a\n")]);
        case.laid_out(&commit);
        let path = format!("{}/{at}", case.work());
        fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(mode)).expect("the mode is set");

        let (status, said) = ran(&case.json(&commit, &json!({})));

        assert_eq!(status, REFUSED_STATUS, "{at}: {said:?}");
        assert_eq!(said, layout_refusal(&format!("{path} is writable by others")), "{at}");
        let left = fs::symlink_metadata(&path).expect("it is looked at").mode() & 0o777;
        assert_eq!(left, mode, "{at} is not changed");
    }
}

#[test]
fn a_lock_file_another_user_owns_is_refused_layout_and_any_other_lock_failure_fails() {
    let lock = "/g/work/k.lock";
    let not_owned = files::lock_not_owned(Path::new(lock));
    let owned = std::io::Error::new(std::io::ErrorKind::PermissionDenied, not_owned.clone());
    assert!(
        matches!(super::lock_untaken(&owned, lock), NotLaidOut::Refused(why) if why == not_owned),
        "another user's lock is a layout refusal"
    );

    for other in [
        std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"),
        std::io::Error::other(not_owned.clone()),
    ] {
        let line = format!("gate: remote could not open the work folder lock {lock}: {other}");
        assert!(
            matches!(super::lock_untaken(&other, lock), NotLaidOut::Failed(failed) if failed.lines == [line.clone()] && failed.status == 1),
            "{line}"
        );
    }
}

#[test]
fn a_tree_whose_git_names_another_repository_s_folders_is_refused_layout_and_left_alone() {
    let case = Case::new("commondir");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    case.laid_out(&commit);
    let commondir = format!("{}/.git/commondir", case.work());
    fs::write(&commondir, "../elsewhere\n").expect("the commondir file is written");

    let (status, said) = ran(&case.json(&commit, &json!({})));

    assert_eq!(status, REFUSED_STATUS, "{said:?}");
    assert_eq!(said, layout_refusal(&format!("{commondir} names another repository's folders")));
    assert_eq!(fs::read(&commondir).expect("the file is read"), b"../elsewhere\n");
}

#[test]
fn a_tree_others_may_only_read_is_laid_out_and_run() {
    let case = Case::new("git-readable");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    case.laid_out(&commit);
    for (at, mode) in [
        ("", 0o755),
        (".git", 0o755),
        (".git/objects", 0o755),
        (".git/objects/info", 0o755),
        (".git/config", 0o644),
        (".git/HEAD", 0o644),
    ] {
        let path = format!("{}/{at}", case.work());
        fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(mode)).expect("the mode is set");
    }

    let (status, said) = ran(&case.json(&commit, &json!({})));

    assert_eq!(status, 0, "{said:?}");
    assert_eq!(case.head(), commit);
}

#[test]
fn a_folder_at_the_alternates_file_is_refused_layout_and_kept() {
    let case = Case::new("alternates-folder");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    case.laid_out(&commit);
    let alternates = format!("{}/.git/objects/info/alternates", case.work());
    fs::remove_file(&alternates).expect("the alternates file is removed");
    fs::create_dir(&alternates).expect("a folder takes its name");

    let (status, said) = ran(&case.json(&commit, &json!({})));

    assert_eq!(status, REFUSED_STATUS, "{said:?}");
    assert_eq!(said, layout_refusal(&format!("cannot write {alternates}: it is not a plain file")));
    assert!(Path::new(&alternates).is_dir(), "the folder is kept");
}
