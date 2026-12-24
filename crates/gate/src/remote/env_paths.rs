//! Translation of a routed run's `--env` value naming a path in its worktree to the same file's path in the builder's
//! work folder.

use gate_wire::PathForm;

/// The value `value` translated to its place in the builder's work folder when it names a path inside one of `trees`,
/// each a box folder beside the PC root it stands for with the main tree first: `Some` holds the box folder and the rest
/// of the value from the root's separator on, as spelled, with every `/` and `\` turned into `form`'s separator; `None`
/// means send the value as it is.
///
/// Only a whole drive-absolute path counts: an ASCII letter, `:`, then `\` or `/`, and past those no `:` `*` `?` `"`
/// `<` `>` `|` `;` and no control character. A value equals a root or continues it after a separator, compared without
/// regard to ASCII case and with `/` equal to `\`, and the longest matching root wins. Walking the segments after the
/// root, `..` goes up one, an empty segment or `.` stays and any other goes down one; a depth that falls below zero at
/// any point gives `None`.
pub(super) fn translated(value: &str, trees: &[(String, &str)], form: PathForm) -> Option<String> {
    if !whole_path(value) {
        return None;
    }
    let normalized = normalized(value);
    let (folder, root_len) = longest_root(&normalized, trees)?;
    let rest = &value[root_len..];
    if !within_root(rest) {
        return None;
    }
    Some(placed(folder, rest, form))
}

/// The pairs `env` sends with [`translated`] applied to each value, in the same order and with the same names, and the
/// names of the pairs whose value named a path in one of `trees`.
pub(super) fn translated_env(env: &[(String, String)], trees: &[(String, &str)], form: PathForm) -> (Vec<(String, String)>, Vec<String>) {
    let mut pairs = Vec::with_capacity(env.len());
    let mut names = Vec::new();
    for (name, value) in env {
        match translated(value, trees, form) {
            Some(path) => {
                pairs.push((name.clone(), path));
                names.push(name.clone());
            }
            None => pairs.push((name.clone(), value.clone())),
        }
    }
    (pairs, names)
}

/// Whether `value` is a whole drive-absolute path: an ASCII drive letter, `:`, then a separator, and past those no
/// wildcard, quote, angle bracket, pipe, semicolon, stream colon or control character.
fn whole_path(value: &str) -> bool {
    let bytes = value.as_bytes();
    let absolute = bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'\\' | b'/');
    absolute && !value[3..].chars().any(forbidden)
}

/// Whether `c` keeps a value from naming one whole path: a wildcard, quote, angle bracket, pipe, semicolon, stream colon
/// or a control character.
fn forbidden(c: char) -> bool {
    c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|' | ';')
}

/// `text` with every `/` turned into `\` and ASCII letters lower-cased, so two spellings compare as one path.
fn normalized(text: &str) -> String {
    text.chars().map(|c| if c == '/' { '\\' } else { c.to_ascii_lowercase() }).collect()
}

/// The root `root` normalized and without its trailing separators.
fn trimmed_root(root: &str) -> String {
    normalized(root).trim_end_matches('\\').to_owned()
}

/// The longest of `trees`' roots that `normalized_value` equals or continues after a separator: its box folder and the
/// length of that root normalized and trimmed, or `None` when no root matches.
fn longest_root<'a>(normalized_value: &str, trees: &'a [(String, &str)]) -> Option<(&'a str, usize)> {
    let mut best: Option<(&'a str, usize)> = None;
    for (folder, root) in trees {
        let root = trimmed_root(root);
        let matched = normalized_value
            .strip_prefix(root.as_str())
            .is_some_and(|after| after.is_empty() || after.starts_with('\\'));
        if matched && best.is_none_or(|(_, length)| root.len() > length) {
            best = Some((folder.as_str(), root.len()));
        }
    }
    best
}

/// Whether `rest`, the value from the root's separator on, never climbs above the root: `..` goes up one, an empty
/// segment or `.` stays, and any other segment goes down one.
fn within_root(rest: &str) -> bool {
    let mut depth: i64 = 0;
    for segment in rest.split(['\\', '/']) {
        match segment {
            "" | "." => {}
            ".." => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => depth += 1,
        }
    }
    true
}

/// The box folder `folder` and `rest` as spelled, with every `/` and `\` turned into the separator `form` joins paths
/// with.
fn placed(folder: &str, rest: &str, form: PathForm) -> String {
    let separator = match form {
        PathForm::Windows => '\\',
        PathForm::Unix => '/',
    };
    let mut out = String::with_capacity(folder.len() + rest.len());
    out.push_str(folder);
    out.extend(rest.chars().map(|c| if c == '\\' || c == '/' { separator } else { c }));
    out
}

#[cfg(test)]
mod tests {
    use gate_wire::PathForm;

    use super::translated;

    /// The case table's main tree: the box folder `D:\w\k` beside the PC root `X:\dev\app`.
    fn trees() -> Vec<(String, &'static str)> {
        vec![("D:\\w\\k".to_owned(), "X:\\dev\\app")]
    }

    /// The value `value` translated under [`PathForm::Windows`] with [`trees`].
    fn windows(value: &str) -> Option<String> {
        translated(value, &trees(), PathForm::Windows)
    }

    /// A value below the root is sent as its place in the work folder.
    #[test]
    fn a_value_below_the_root_is_sent_in_the_work_folder() {
        assert_eq!(windows(r"X:\dev\app\.tmp\r.json").as_deref(), Some(r"D:\w\k\.tmp\r.json"));
    }

    /// The root itself is sent as the work folder.
    #[test]
    fn the_root_itself_is_sent_as_the_work_folder() {
        assert_eq!(windows(r"X:\dev\app").as_deref(), Some(r"D:\w\k"));
    }

    /// The root with a trailing separator keeps it after the work folder.
    #[test]
    fn the_root_with_a_trailing_separator_keeps_it() {
        assert_eq!(windows(r"X:\dev\app\").as_deref(), Some(r"D:\w\k\"));
    }

    /// A root spelled with a trailing separator and a drive's top root each translate a value below them and the value
    /// equal to them.
    #[test]
    fn a_root_with_a_trailing_separator_and_a_drive_s_top_translate_values_below_and_equal_to_them() {
        let trailing = [("D:\\w\\k".to_owned(), "X:\\dev\\app\\")];
        assert_eq!(
            translated(r"X:\dev\app\r.json", &trailing, PathForm::Windows).as_deref(),
            Some(r"D:\w\k\r.json")
        );
        assert_eq!(translated("X:\\dev\\app\\", &trailing, PathForm::Windows).as_deref(), Some("D:\\w\\k\\"));

        let top = [("D:\\w\\k".to_owned(), "X:\\")];
        assert_eq!(translated(r"X:\r.json", &top, PathForm::Windows).as_deref(), Some(r"D:\w\k\r.json"));
        assert_eq!(translated("X:\\", &top, PathForm::Windows).as_deref(), Some("D:\\w\\k\\"));
    }

    /// A value in another case and with slashes matches the root and is sent in the work folder.
    #[test]
    fn a_value_in_another_case_and_with_slashes_is_sent_in_the_work_folder() {
        assert_eq!(windows("x:/DEV/App/sub/r.json").as_deref(), Some(r"D:\w\k\sub\r.json"));
    }

    /// A value holding a space is sent in the work folder.
    #[test]
    fn a_value_holding_a_space_is_sent_in_the_work_folder() {
        assert_eq!(windows(r"X:\dev\app\my file.txt").as_deref(), Some(r"D:\w\k\my file.txt"));
    }

    /// A value that stays inside the root is sent as spelled, `..` included.
    #[test]
    fn a_value_inside_the_root_is_sent_as_spelled() {
        assert_eq!(windows(r"X:\dev\app\sub\..\r.json").as_deref(), Some(r"D:\w\k\sub\..\r.json"));
    }

    /// A `.` segment stays at its depth, neither climbing nor stepping down.
    #[test]
    fn a_dot_segment_stays_at_its_depth() {
        assert_eq!(windows(r"X:\dev\app\.\..\x"), None);
        assert_eq!(windows(r"X:\dev\app\a\.\..\x").as_deref(), Some(r"D:\w\k\a\.\..\x"));
    }

    /// Non-ASCII text after the root and in the root itself is kept as spelled.
    #[test]
    fn non_ascii_text_is_kept_as_spelled() {
        assert_eq!(windows(r"X:\dev\app\é\ß.json").as_deref(), Some(r"D:\w\k\é\ß.json"));
        let trees = [("D:\\w\\k".to_owned(), "X:\\dev\\é")];
        assert_eq!(translated(r"X:\DEV\é\a", &trees, PathForm::Windows).as_deref(), Some(r"D:\w\k\a"));
    }

    /// A Unix box's work folder is joined with `/`.
    #[test]
    fn a_unix_box_gets_the_work_folder_joined_with_slashes() {
        let trees = [("/w/k".to_owned(), "X:\\dev\\app")];
        assert_eq!(
            translated(r"X:\dev\app\sub/r.json", &trees, PathForm::Unix).as_deref(),
            Some("/w/k/sub/r.json")
        );
    }

    /// A root spelled with slashes matches a value spelled with backslashes.
    #[test]
    fn a_root_spelled_with_slashes_matches_a_value_with_backslashes() {
        let trees = [("D:\\w\\k".to_owned(), "X:/dev/app")];
        assert_eq!(
            translated(r"X:\dev\app\r.json", &trees, PathForm::Windows).as_deref(),
            Some(r"D:\w\k\r.json")
        );
    }

    /// A folder whose name starts with the root's name is not the root.
    #[test]
    fn a_folder_sharing_the_root_s_prefix_is_sent_as_it_is() {
        assert_eq!(windows(r"X:\dev\app2\r.json"), None);
    }

    /// A folder above the root is sent as it is.
    #[test]
    fn a_folder_above_the_root_is_sent_as_it_is() {
        assert_eq!(windows(r"X:\dev"), None);
    }

    /// A value climbing out of the root once is sent as it is.
    #[test]
    fn a_value_climbing_out_of_the_root_is_sent_as_it_is() {
        assert_eq!(windows(r"X:\dev\app\..\other\r.json"), None);
    }

    /// A value climbing out of the root and back in is sent as it is.
    #[test]
    fn a_value_climbing_out_and_back_is_sent_as_it_is() {
        assert_eq!(windows(r"X:\dev\app\a\..\..\app\r.json"), None);
    }

    /// A value holding a semicolon-separated list is sent as it is.
    #[test]
    fn a_list_value_is_sent_as_it_is() {
        assert_eq!(windows(r"X:\dev\app\a;X:\dev\app\b"), None);
    }

    /// Each character that keeps a value from naming one whole path, alone below the root, sends the value as it is.
    #[test]
    fn a_value_holding_one_forbidden_character_is_sent_as_it_is() {
        for c in [';', '*', '?', '"', '<', '>', '|', ':', '\n'] {
            let value = format!("X:\\dev\\app\\a{c}sub\\b");
            assert_eq!(windows(&value), None, "the character {c:?} alone keeps the value as it is: {value:?}");
        }
    }

    /// A wildcard value is sent as it is.
    #[test]
    fn a_wildcard_value_is_sent_as_it_is() {
        assert_eq!(windows(r"X:\dev\app\*.json"), None);
    }

    /// A value naming an alternate data stream is sent as it is.
    #[test]
    fn a_stream_value_is_sent_as_it_is() {
        assert_eq!(windows(r"X:\dev\app\a:stream"), None);
    }

    /// A quoted path is sent as it is.
    #[test]
    fn a_quoted_value_is_sent_as_it_is() {
        assert_eq!(windows(r#""X:\dev\app\a""#), None);
    }

    /// A device path is sent as it is.
    #[test]
    fn a_device_path_is_sent_as_it_is() {
        assert_eq!(windows(r"\\?\X:\dev\app\a"), None);
    }

    /// A drive-relative, root-relative or plain relative path is sent as it is.
    #[test]
    fn a_relative_value_is_sent_as_it_is() {
        for value in [r"X:dev\app\a", r"\dev\app\a", r"sub\a"] {
            assert_eq!(windows(value), None, "{value:?}");
        }
    }

    /// A value that is not drive-absolute is sent as it is even when a tree's PC root is spelled to match it.
    #[test]
    fn a_value_that_is_not_drive_absolute_is_sent_as_it_is() {
        for (root, value) in [
            ("X:dev", r"X:dev\app\a"),
            (r"\dev\app", r"\dev\app\a"),
            ("sub", r"sub\a"),
            (r"\\?\X:\dev\app", r"\\?\X:\dev\app\a"),
            ("file:///X:/dev/app", "file:///X:/dev/app/a"),
            ("", ""),
        ] {
            let trees = [("D:\\w\\k".to_owned(), root)];
            assert_eq!(translated(value, &trees, PathForm::Windows), None, "{value:?} under root {root:?}");
        }
    }

    /// A URL is sent as it is.
    #[test]
    fn a_url_value_is_sent_as_it_is() {
        for value in ["file:///X:/dev/app/a", "https://example.com/a"] {
            assert_eq!(windows(value), None, "{value:?}");
        }
    }

    /// An empty value and plain text are sent as they are.
    #[test]
    fn an_empty_or_plain_value_is_sent_as_it_is() {
        for value in ["", "Release"] {
            assert_eq!(windows(value), None, "{value:?}");
        }
    }

    /// A value in a sibling's tree is sent in the sibling's work folder.
    #[test]
    fn a_value_in_a_sibling_tree_is_sent_in_the_sibling_s_work_folder() {
        let trees = [("D:\\w\\k".to_owned(), "X:\\dev\\app"), ("D:\\w\\k\\lib".to_owned(), "X:\\dev\\lib")];
        assert_eq!(translated(r"X:\dev\lib\a", &trees, PathForm::Windows).as_deref(), Some(r"D:\w\k\lib\a"));
    }

    /// The longest matching root wins whichever order the trees come in.
    #[test]
    fn the_longest_matching_root_wins() {
        let main_first = [
            ("D:\\w\\k".to_owned(), "X:\\dev\\app"),
            ("D:\\w\\other".to_owned(), "X:\\dev\\app\\nested"),
        ];
        let nested_first = [
            ("D:\\w\\other".to_owned(), "X:\\dev\\app\\nested"),
            ("D:\\w\\k".to_owned(), "X:\\dev\\app"),
        ];
        for trees in [main_first, nested_first] {
            assert_eq!(
                translated(r"X:\dev\app\nested\a", &trees, PathForm::Windows).as_deref(),
                Some(r"D:\w\other\a")
            );
        }
    }

    /// A value holding a line feed is sent as it is.
    #[test]
    fn a_value_holding_a_control_character_is_sent_as_it_is() {
        assert_eq!(windows("X:\\dev\\app\\a\nb"), None);
    }
}
