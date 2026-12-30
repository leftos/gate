//! The family form of a normalised command: filter values, path words after a formatter or test tool, and a script's
//! arguments, each folded into a placeholder.

use crate::journal::ELIDED;

/// What the words naming files become.
pub(crate) const FILES: &str = "<files>";
/// What a filter flag with its values becomes in the family form.
pub(crate) const FILTER: &str = "<filter>";
/// What stands for a script's or program's arguments the family form leaves out.
pub(crate) const ARGS: &str = "<args>";
/// The flags whose following words, up to the next one starting with `-`, name files.
pub(crate) const FILES_FLAGS: [&str; 2] = ["--include", "--files"];
/// The short flags that take filter values for one tool only, each with the words one of which must come before it, in any
/// ASCII case. `-Filter` (any case) and `--filter*` take them everywhere.
const TOOL_FILTER_FLAGS: [(&str, &[&str]); 3] = [("-E", &["nextest"]), ("-k", &["pytest", "unittest"]), ("-t", &["vitest"])];
/// The formatters, linters and test tools after whose word path words fold into [`FILES`].
const FOLDED_TOOLS: [&str; 9] = ["csharpier", "biome", "vitest", "prettier", "eslint", "oxlint", "oxfmt", "ruff", "pytest"];
/// How many of a command's first words are searched for a folded tool.
const TOOL_WORDS: usize = 8;
/// The flags whose next word is a path that says how the tool runs, not what it runs on, so it is kept.
const KEEPING_FLAGS: [&str; 4] = ["--config", "-c", "-p", "--rootdir"];
/// The extensions that make a word without a separator a path word.
const PATH_EXTENSIONS: [&str; 22] = [
    "cs", "ts", "tsx", "js", "mjs", "jsx", "py", "rs", "json", "css", "md", "glsl", "html", "xaml", "xscn", "csproj", "slnx", "ps1", "sh", "toml",
    "yml", "yaml",
];
/// The extensions of a script, whose arguments follow it.
const SCRIPT_EXTENSIONS: [&str; 6] = ["ps1", "py", "js", "mjs", "ts", "sh"];
/// The programs that run the first script among their words.
const SCRIPT_RUNNERS: [&str; 6] = ["pwsh", "powershell", "python", "uv", "node", "bash"];

/// The family form of the exact form's words: filters folded first, then path words, then arguments.
pub(crate) fn family_words(words: &[String]) -> Vec<String> {
    arguments(files(filters(words)))
}

/// Writes [`FILTER`] at the end of `out` unless it already ends with one.
fn push_filter(out: &mut Vec<String>) {
    if out.last().is_none_or(|last| last != FILTER) {
        out.push(FILTER.to_owned());
    }
}

/// Each filter flag with its values as one [`FILTER`]; the program word is never a flag.
fn filters(words: &[String]) -> Vec<String> {
    let Some(program) = words.first() else {
        return Vec::new();
    };
    let mut out = vec![program.clone()];
    let mut index = 1;
    while let Some(word) = words.get(index) {
        let before = &words[..index];
        index += 1;
        if word == FILTER || (word.starts_with("--filter") && word.contains('=')) {
            push_filter(&mut out);
            continue;
        }
        if is_filter_flag(word, before) {
            let values = words[index..].iter().take_while(|value| is_filter_value(value)).count();
            if values > 0 {
                push_filter(&mut out);
                index += values;
                continue;
            }
        }
        out.push(word.clone());
    }
    out
}

/// Whether `word`, after the words `before`, is a flag whose following words are filter values.
fn is_filter_flag(word: &str, before: &[String]) -> bool {
    let after_tool = |tools: &[&str]| before.iter().any(|earlier| tools.iter().any(|tool| earlier.eq_ignore_ascii_case(tool)));
    word.eq_ignore_ascii_case("-Filter")
        || word.starts_with("--filter")
        || TOOL_FILTER_FLAGS.iter().any(|(flag, tools)| word == *flag && after_tool(tools))
}

/// Whether `word` can be a value of the filter flag before it.
fn is_filter_value(word: &str) -> bool {
    !word.starts_with('-') && word != FILTER && word != ARGS
}

/// The path words after the first folded tool as one [`FILES`], where the first of them stood.
fn files(words: Vec<String>) -> Vec<String> {
    let is_tool = |word: &String| FOLDED_TOOLS.iter().any(|tool| word.eq_ignore_ascii_case(tool));
    let Some(tool) = words.iter().take(TOOL_WORDS).position(is_tool) else {
        return words;
    };
    let mut out = words[..=tool].to_vec();
    let mut folded = false;
    for pair in words[tool..].windows(2) {
        fold_path(&mut out, &pair[0], &pair[1], &mut folded);
    }
    out
}

/// Adds `word`, which follows `before`, to `out`; `folded` says whether a [`FILES`] stands for the path words already.
fn fold_path(out: &mut Vec<String>, before: &str, word: &str, folded: &mut bool) {
    if is_path(word) && !KEEPING_FLAGS.contains(&before) {
        if !*folded {
            out.push(FILES.to_owned());
        }
        *folded = true;
    } else if word == FILES {
        if !*folded || FILES_FLAGS.contains(&before) {
            out.push(word.to_owned());
        }
        *folded = true;
    } else if word == FILTER {
        push_filter(out);
    } else {
        out.push(word.to_owned());
    }
}

/// Whether `word` names a file or folder: no flag and no placeholder, holding a separator, elided, or with a path extension.
fn is_path(word: &str) -> bool {
    !word.starts_with('-')
        && ![FILTER, ARGS, FILES].contains(&word)
        && (word.contains(['/', '\\']) || word == ELIDED || has_extension(word, &PATH_EXTENSIONS))
}

/// Whether what follows the last dot of `word` is one of `extensions`, in any ASCII case.
fn has_extension(word: &str, extensions: &[&str]) -> bool {
    word.rsplit_once('.')
        .is_some_and(|(_, found)| extensions.iter().any(|extension| found.eq_ignore_ascii_case(extension)))
}

/// The arguments after the cut reduced to the flags and the subcommand, with [`ARGS`] for what was left out.
fn arguments(mut words: Vec<String>) -> Vec<String> {
    let Some(cut) = cut_of(&words) else {
        return words;
    };
    let tail = words.split_off(cut);
    let mut kept: Vec<String> = Vec::new();
    for (index, word) in tail.iter().enumerate() {
        if let Some(word) = kept_word(word, index == 0)
            && !kept.iter().any(|held| held == word)
        {
            kept.push(word.to_owned());
        }
    }
    let left_out = kept != tail;
    words.append(&mut kept);
    if left_out {
        words.push(ARGS.to_owned());
    }
    words
}

/// Where the arguments begin: after the script a runner runs, or after the `--` of a command that passes what follows on.
fn cut_of(words: &[String]) -> Option<usize> {
    let (program, rest) = words.split_first()?;
    let program = program.to_ascii_lowercase();
    let found = if runs_a_script(&program, rest) {
        rest.iter().position(|word| has_extension(word, &SCRIPT_EXTENSIONS))
    } else if passes_after_dashes(&program, rest) {
        rest.iter().position(|word| word == "--")
    } else {
        None
    };
    // `rest` starts at the second word, and the cut is after the word found.
    found.map(|index| index + 2)
}

/// Whether `program`, in lower case, with the words `rest` runs a script.
fn runs_a_script(program: &str, rest: &[String]) -> bool {
    SCRIPT_RUNNERS.contains(&program) || (program == "pnpm" && rest.iter().take(2).any(|word| word == "node"))
}

/// Whether `program`, in lower case, with the words `rest` hands what follows `--` to what it runs.
fn passes_after_dashes(program: &str, rest: &[String]) -> bool {
    let run = matches!(program, "dotnet" | "cargo") && rest.first().is_some_and(|word| word == "run");
    run || program == "blender" || program.starts_with("godot")
}

/// What the family form keeps of the argument `word`, the first one after the cut when `first`.
fn kept_word(word: &str, first: bool) -> Option<&str> {
    if word == FILTER {
        Some(word)
    } else if word.starts_with("--") {
        Some(word.split_once('=').map_or(word, |(name, _)| name))
    } else if is_short_flag(word) {
        Some(word)
    } else {
        (first && (is_name(word) || has_extension(word, &SCRIPT_EXTENSIONS))).then_some(word)
    }
}

/// Whether `word` is `-` followed by anything but a digit.
fn is_short_flag(word: &str) -> bool {
    word.strip_prefix('-')
        .and_then(|name| name.chars().next())
        .is_some_and(|first| !first.is_ascii_digit())
}

/// Whether `word` is a letter followed by letters, digits, `_` or `-` only, as a subcommand is.
fn is_name(word: &str) -> bool {
    word.starts_with(|first: char| first.is_ascii_alphabetic())
        && word
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'))
}
