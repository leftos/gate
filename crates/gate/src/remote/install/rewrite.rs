//! What the outputs install rewrites in a web project's runtime assets file, beside the run's box trees: its name, and
//! the builder's `NuGet` folder, which this PC's takes the place of.

use gate_wire::ordinal_upper;

use super::replaced;

/// The end of the name of a web project's runtime assets file, which names the folders its static files are served from.
const RUNTIME_ASSETS: &str = ".staticwebassets.runtime.json";

/// Whether the file named `name` is a web project's runtime assets file: it ends with [`RUNTIME_ASSETS`], in any ASCII
/// case.
pub(in crate::remote) fn is_runtime_assets(name: &str) -> bool {
    name.len()
        .checked_sub(RUNTIME_ASSETS.len())
        .and_then(|start| name.get(start..))
        .is_some_and(|end| end.eq_ignore_ascii_case(RUNTIME_ASSETS))
}

/// Each `NuGet` folder a content root of the runtime assets file `text` is below, paired with `pc_nuget` without its
/// trailing separators, none twice. A folder that is a box tree of `trees` or lies below one gives no pair, so it follows
/// its tree. Text that is not JSON, or has no `ContentRoots`, gives none.
pub(super) fn nuget_pairs(text: &str, trees: &[(String, String)], pc_nuget: &str) -> Vec<(String, String)> {
    let Ok(assets) = serde_json::from_str::<serde_json::Value>(text) else {
        // Not JSON, so it names no content root to rewrite; the run's box trees are still rewritten in it.
        return Vec::new();
    };
    let pc_nuget = pc_nuget.trim_end_matches(['\\', '/']);
    let roots = assets.get("ContentRoots").and_then(serde_json::Value::as_array);
    let mut pairs: Vec<(String, String)> = Vec::new();
    for folder in roots.into_iter().flatten().filter_map(|root| through_packages(root.as_str()?)) {
        if !in_a_tree(folder, trees) && !pairs.iter().any(|(held, _)| held == folder) {
            pairs.push((folder.to_owned(), pc_nuget.to_owned()));
        }
    }
    pairs
}

/// Whether `folder` is a box tree of `trees` or lies below one, compared as the rewrite compares: without regard to case,
/// by whole path components, and with either separator.
fn in_a_tree(folder: &str, trees: &[(String, String)]) -> bool {
    let compared = |path: &str| ordinal_upper(&path.replace('\\', "/"));
    let folder = format!("{}/", compared(folder));
    trees
        .iter()
        .map(|(tree, _)| compared(tree.trim_end_matches(['\\', '/'])))
        .any(|tree| !tree.is_empty() && folder.starts_with(&format!("{tree}/")))
}

/// `text` with each box tree of `trees` rewritten to the PC root paired with it, as [`replaced`] matches them: their
/// JSON-escaped forms first, then their raw forms. A tree holding no `\`, a Unix box's, reads the same in both forms, so
/// `json` says which root it gets: a JSON file takes the escaped one in the first pass alone, which handled it whole, and
/// the second never matches it again inside a PC folder written with `/`; any other file takes the raw one.
pub(super) fn both_passes(text: &str, trees: &[(String, String)], json: bool) -> String {
    let escaped_trees: Vec<(String, String)> = trees
        .iter()
        .filter(|(tree, _)| json || tree.contains('\\'))
        .map(|(tree, pc_root)| (tree.replace('\\', r"\\"), pc_root.replace('\\', r"\\")))
        .collect();
    let raw_trees: Vec<(String, String)> = trees.iter().filter(|(tree, _)| !json || tree.contains('\\')).cloned().collect();
    replaced(&replaced(text, &escaped_trees), &raw_trees)
}

/// `root` up to and including the first folder `packages` that is in a folder `.nuget`, either separator, in any case.
fn through_packages(root: &str) -> Option<&str> {
    let (mut start, mut in_nuget) = (0, false);
    for part in root.split_inclusive(['\\', '/']) {
        let name = part.trim_end_matches(['\\', '/']);
        if in_nuget && name.eq_ignore_ascii_case("packages") {
            return root.get(..start + name.len());
        }
        in_nuget = name.eq_ignore_ascii_case(".nuget");
        start += part.len();
    }
    None
}

/// This PC's `NuGet` folder: `NUGET_PACKAGES`, else `.nuget\packages` in the user's profile; none when neither is set.
#[cfg(not(test))]
pub(super) fn pc_nuget_folder() -> Option<String> {
    let set = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    let folder = set("NUGET_PACKAGES")
        .map(std::path::PathBuf::from)
        .or_else(|| set("USERPROFILE").map(|profile| std::path::Path::new(&profile).join(".nuget").join("packages")))?;
    Some(folder.display().to_string())
}

#[cfg(test)]
thread_local! {
    /// The `NuGet` folder a unit test gives as this PC's: a unit test never reads this machine's.
    static TEST_PC_NUGET: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// The `NuGet` folder the test of this thread gives.
#[cfg(test)]
pub(super) fn pc_nuget_folder() -> Option<String> {
    TEST_PC_NUGET.with_borrow(Clone::clone)
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot make its files must fail loudly")]
mod tests {
    use std::fs;

    use super::super::tests::{entry, put, scratch, this_run};
    use super::super::{not_yet_rewritten, rewritten};
    use super::{TEST_PC_NUGET, is_runtime_assets, nuget_pairs};

    const BOX_WORK: &str = r"D:\gate-remote\work\app-1a2b3c4d";
    const PC_ROOT: &str = r"C:\src\app";
    const PC_NUGET: &str = r"M:\caches\nuget";
    const RUNTIME: &str = "bin/App.staticwebassets.runtime.json";

    /// Gives the install of this test's thread `folder` as this PC's `NuGet` folder.
    fn pc_nuget(folder: &str) {
        TEST_PC_NUGET.set(Some(folder.to_owned()));
    }

    /// A runtime assets file whose content roots are `roots`, on one line as the SDK writes it.
    fn assets(roots: &[String]) -> String {
        serde_json::json!({ "ContentRoots": roots, "Root": { "Asset": { "ContentRootIndex": 0, "SubPath": "a.css" } } }).to_string()
    }

    fn pairs(trees: &[(&str, &str)]) -> Vec<(String, String)> {
        trees.iter().map(|(from, to)| ((*from).to_owned(), (*to).to_owned())).collect()
    }

    /// What the install makes of the file at `path` holding `text`, rewritten from `trees`, in the scratch folder `name`.
    fn installed_text(name: &str, path: &str, text: &str, trees: &[(String, String)]) -> String {
        let stage = scratch(name);
        let file = put(&stage, path, text.as_bytes());
        assert_eq!(rewritten(&stage, &[entry(path)], trees), Ok(Vec::new()));
        fs::read_to_string(file).expect("the file is there")
    }

    fn read_json(text: &str) -> serde_json::Value {
        serde_json::from_str(text).expect("the file is still JSON")
    }

    #[test]
    fn a_windows_box_s_runtime_assets_name_the_pc_s_folders() {
        pc_nuget(&format!(r"{PC_NUGET}\"));
        let other = r"E:\shared\assets\".to_owned();
        let text = assets(&[
            format!(r"{BOX_WORK}\wwwroot\"),
            r"C:\Users\b\.nuget\packages\x\1.0\staticwebassets\".to_owned(),
            other.clone(),
        ]);

        let new = installed_text("runtime-windows", RUNTIME, &text, &pairs(&[(BOX_WORK, PC_ROOT)]));

        let expected = assets(&[format!(r"{PC_ROOT}\wwwroot\"), format!(r"{PC_NUGET}\x\1.0\staticwebassets\"), other]);
        assert_eq!(read_json(&new), read_json(&expected), "{new}");
    }

    #[test]
    fn a_unix_box_s_runtime_assets_stay_json_and_name_the_pc_s_folders() {
        pc_nuget(PC_NUGET);
        let unix_work = "/Users/b/gate-remote/work/app-1a2b3c4d";
        let text = assets(&[
            format!("{unix_work}/wwwroot/"),
            "/Users/b/.nuget/packages/x/1.0/staticwebassets/".to_owned(),
            "/opt/assets/".to_owned(),
        ]);

        let new = installed_text("runtime-unix", RUNTIME, &text, &pairs(&[(unix_work, PC_ROOT)]));

        let expected = assets(&[
            format!("{PC_ROOT}/wwwroot/"),
            format!("{PC_NUGET}/x/1.0/staticwebassets/"),
            "/opt/assets/".to_owned(),
        ]);
        assert_eq!(read_json(&new), read_json(&expected), "{new}");
    }

    #[test]
    fn runtime_assets_are_named_in_any_case_and_the_endpoints_file_is_not_one() {
        assert!(is_runtime_assets("App.staticwebassets.runtime.json"));
        assert!(is_runtime_assets("APP.StaticWebAssets.Runtime.JSON"));
        for name in [
            "App.staticwebassets.endpoints.json",
            "staticwebassets.build.json",
            "runtime.json",
            "\u{e9}",
        ] {
            assert!(!is_runtime_assets(name), "{name}");
        }
    }

    #[test]
    fn a_text_that_names_no_nuget_folder_gives_no_pairs() {
        let roots = [r"C:\my.nuget\packages\x\".to_owned(), r"C:\a\.nuget\other\packages\".to_owned()];

        assert_eq!(nuget_pairs(&assets(&roots), &[], PC_NUGET), Vec::new());
        assert_eq!(nuget_pairs(r"C:\Users\b\.nuget\packages", &[], PC_NUGET), Vec::new(), "not JSON");
        assert_eq!(nuget_pairs(r#"{"Root":{}}"#, &[], PC_NUGET), Vec::new(), "no ContentRoots");
    }

    #[test]
    fn two_roots_under_one_nuget_folder_give_one_pair() {
        let roots = [
            r"C:\Users\b\.NuGet\Packages\x\1.0\staticwebassets\".to_owned(),
            r"C:\Users\b\.NuGet\Packages\y\2.0\_framework\".to_owned(),
            "/Users/b/.nuget/packages/x/".to_owned(),
        ];

        let found = nuget_pairs(&assets(&roots), &[], &format!(r"{PC_NUGET}\/"));

        assert_eq!(
            found,
            pairs(&[(r"C:\Users\b\.NuGet\Packages", PC_NUGET), ("/Users/b/.nuget/packages", PC_NUGET)])
        );
    }

    #[test]
    fn a_coverage_mapping_keeps_the_builder_s_nuget_folder() {
        pc_nuget(PC_NUGET);
        let nuget = r"C:\Users\b\.nuget\packages\x";
        let text = format!("{BOX_WORK}\\src={nuget}\n");

        let new = installed_text(
            "runtime-coverage",
            "bin/.msCoverageSourceRootsMapping_App",
            &text,
            &pairs(&[(BOX_WORK, PC_ROOT)]),
        );

        assert_eq!(new, format!("{PC_ROOT}\\src={nuget}\n"));
    }

    const UNIX_WORK: &str = "/Users/u/gate-remote/work/app-1a2b3c4d";

    #[test]
    fn a_unix_box_s_nuget_folder_is_not_matched_again_inside_the_pc_s() {
        pc_nuget("C:/Users/u/.nuget/packages");
        let text = assets(&["/Users/u/.nuget/packages/x/1.0/".to_owned()]);

        let new = installed_text("runtime-again", RUNTIME, &text, &pairs(&[(UNIX_WORK, PC_ROOT)]));

        assert_eq!(new, assets(&["C:/Users/u/.nuget/packages/x/1.0/".to_owned()]));
    }

    #[test]
    fn a_unix_box_s_tree_is_not_matched_again_inside_the_pc_root_in_a_test_host_manifest() {
        let new = installed_text(
            "runtime-again-host",
            "bin/MvcTestingAppManifest.json",
            r#"{"App":"/Users/u/app/src"}"#,
            &pairs(&[("/Users/u/app", "C:/Users/u/app")]),
        );

        assert_eq!(new, r#"{"App":"C:/Users/u/app/src"}"#);
    }

    #[test]
    fn a_nuget_folder_in_a_windows_box_s_tree_follows_the_tree() {
        pc_nuget(PC_NUGET);
        let text = assets(&[format!(r"{BOX_WORK}\.nuget\packages\x\")]);

        let new = installed_text("runtime-inside", RUNTIME, &text, &pairs(&[(BOX_WORK, PC_ROOT)]));

        assert_eq!(new, assets(&[format!(r"{PC_ROOT}\.nuget\packages\x\")]));
    }

    #[test]
    fn a_nuget_folder_in_a_unix_box_s_tree_follows_the_tree() {
        pc_nuget(PC_NUGET);
        let text = assets(&[format!("{UNIX_WORK}/.nuget/packages/x/")]);

        let new = installed_text("runtime-inside-unix", RUNTIME, &text, &pairs(&[(UNIX_WORK, PC_ROOT)]));

        assert_eq!(new, assets(&[format!("{PC_ROOT}/.nuget/packages/x/")]));
    }

    #[test]
    fn only_a_nuget_folder_outside_every_box_tree_gives_a_pair() {
        let trees = pairs(&[(BOX_WORK, PC_ROOT), ("/Users/u/.nuget/packages", PC_ROOT)]);
        let inside = [
            r"d:/Gate-Remote\work\APP-1a2b3c4d/.nuget/packages/x/".to_owned(),
            "/users/U/.nuget/packages/x/".to_owned(),
        ];
        let beside = format!(r"{BOX_WORK}-x\.nuget\packages");

        assert_eq!(nuget_pairs(&assets(&inside), &trees, PC_NUGET), Vec::new());
        let found = nuget_pairs(&assets(&[format!(r"{beside}\y\")]), &trees, PC_NUGET);
        assert_eq!(found, pairs(&[(&beside, PC_NUGET)]));
    }

    #[test]
    fn a_second_install_of_the_same_runtime_assets_finds_the_file_in_place() {
        pc_nuget(PC_NUGET);
        let (stage, root) = (scratch("runtime-stage"), scratch("runtime-root"));
        let text = assets(&[format!(r"{BOX_WORK}\wwwroot\"), r"C:\Users\b\.nuget\packages\x\".to_owned()]);
        let trees = pairs(&[(BOX_WORK, PC_ROOT)]);
        let staged = put(&stage, RUNTIME, text.as_bytes());
        assert_eq!(rewritten(&stage, &[entry(RUNTIME)], &trees), Ok(Vec::new()));
        put(&root, RUNTIME, &fs::read(&staged).expect("the file is there"));
        put(&stage, RUNTIME, text.as_bytes());

        let going = not_yet_rewritten((&stage, &root), this_run(&[entry(RUNTIME)]), &trees);

        assert!(going.is_empty(), "{going:?}");
    }
}
