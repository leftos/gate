//! The restore a builder runs before a routed dotnet command that keeps its `--no-restore`.

use super::{
    CONFIGURATION_OPTIONS, DOTNET, DotnetTarget, NO_RESTORE, NO_RESTORE_DROP_VERBS, RUNTIME_OPTIONS, dotnet_own, dotnet_target, first_word,
    names_program, property_list, sets_property, verb_at, verb_in, without_no_restore,
};

/// The source option a pre-restore carries with its value ([`pre_restore_carried`]).
const SOURCE_OPTION: &str = "--source";
/// The spellings of the switch a pre-restore carries alone ([`pre_restore_carried`]).
const USE_CURRENT_RUNTIME: [&str; 2] = ["--use-current-runtime", "--ucr"];
/// The property whose override a routed dotnet command's builder restores before it ([`pre_restore_words`]).
const TARGET_FRAMEWORK: &str = "TargetFramework";
/// The dotnet verb a pre-restore runs ([`pre_restore_words`]).
const RESTORE_VERB: &str = "restore";
/// The dotnet verb whose own words name no target platform ([`platform_carried`]).
const FORMAT_VERB: &str = "format";
/// The target architecture option, which the pre-restore writes its short spelling as ([`platform_carried`]).
const ARCH_OPTION: &str = "--arch";
/// The short spelling of [`ARCH_OPTION`].
const ARCH_SHORT_OPTION: &str = "-a";
/// The target platform options a pre-restore carries as written ([`platform_carried`]).
const PLATFORM_OPTIONS: [&str; 2] = [ARCH_OPTION, "--os"];

/// The words after `dotnet` of the restore the builder runs before a routed dotnet command that keeps its `--no-restore`,
/// as the builder's implicit restore does not restore a target framework a property sets: `restore <target>`, then each
/// of the command's own words after its verb that a restore reads ([`pre_restore_carried`]), in their order.
///
/// `Some` only for a direct dotnet command (its first non-empty word's file name without extension is `dotnet`, not a
/// wrapping script's) whose own words name no response file, whose verb is one of [`NO_RESTORE_DROP_VERBS`], whose own
/// words hold `--no-restore` and set `TargetFramework` ([`sets_property`]), which names a project or solution file, or
/// a folder as its `--project` value ([`dotnet_target`]), and of whose carried words none is empty. `None` for every
/// other command, one naming a positional folder or no target among them, whose `--no-restore` [`without_no_restore`]
/// drops.
#[must_use]
pub fn pre_restore_words(words: &[String]) -> Option<Vec<String>> {
    let direct = first_word(words).is_some_and(|(_, word)| names_program(word, DOTNET));
    let own = &words[dotnet_own(words).filter(|_| direct)?];
    let wanted = verb_in(own, &NO_RESTORE_DROP_VERBS) && own.iter().any(|word| word == NO_RESTORE) && sets_property(own, TARGET_FRAMEWORK);
    let (DotnetTarget::Project(target) | DotnetTarget::Solution(target)) = dotnet_target(words).filter(|_| wanted)?;
    if target.is_empty() {
        return None;
    }
    let mut restore = vec![RESTORE_VERB.to_owned(), target];
    let mut at = verb_at(own)? + 1;
    while at < own.len() {
        let (carried, taken) = pre_restore_carried(own, at);
        restore.extend(carried);
        at += taken;
    }
    restore.iter().all(|word| !word.is_empty()).then_some(restore)
}

/// A routed command's builder words after their `--no-build` drop, and its pre-restore: `--no-restore` kept beside the
/// pre-restore when there is one ([`pre_restore_words`]), else dropped as ever ([`without_no_restore`]).
pub(super) fn with_pre_restore(words: Vec<String>) -> (Vec<String>, Option<Vec<String>>) {
    match pre_restore_words(&words) {
        Some(pre_restore) => (words, Some(pre_restore)),
        None => (without_no_restore(words), None),
    }
}

/// What the pre-restore ([`pre_restore_words`]) carries of the dotnet command's own word at `at` (`own`, its dotnet word
/// first), and how many words that reads: a property word starting with `-` or `/` in each form [`property_list`]
/// reads, as written, a two-word one with its next word; a configuration in each spelling [`build_settings`] reads as
/// `-p:Configuration=<c>`; a runtime or `--source` with its value, as written; `--use-current-runtime` or `--ucr`; for
/// every verb but `format`, a target platform ([`platform_carried`]). Nothing of any other word,
/// a bare one such as an option's value among them, one word read.
fn pre_restore_carried(own: &[String], at: usize) -> (Vec<String>, usize) {
    let word = &own[at];
    let next = own.get(at + 1);
    let switch = word.starts_with(['-', '/']);
    if (switch && property_list(word, None).is_some()) || USE_CURRENT_RUNTIME.contains(&word.as_str()) {
        return (vec![word.clone()], 1);
    }
    if switch && property_list(word, next).is_some() {
        return (own[at..at + 2].to_vec(), 2);
    }
    option_carried(own, at)
}

/// What [`pre_restore_carried`] carries of the word at `at` that sets no property: an option's value, or nothing.
fn option_carried(own: &[String], at: usize) -> (Vec<String>, usize) {
    let word = &own[at];
    let next = own.get(at + 1);
    if !verb_in(own, &[FORMAT_VERB])
        && let Some(platform) = platform_carried(own, at)
    {
        return platform;
    }
    if let Some((configuration, taken)) = spelled_value(word, next, &CONFIGURATION_OPTIONS) {
        return (vec![format!("-p:Configuration={configuration}")], taken);
    }
    match spelled_value(word, next, &RUNTIME_OPTIONS).or_else(|| spelled_value(word, next, &[SOURCE_OPTION])) {
        Some((_, taken)) => (own[at..at + taken].to_vec(), taken),
        None => (Vec::new(), 1),
    }
}

/// The target platform the word at `at` sets and how many words that reads: `--arch` or `--os` with its value, as
/// written; `-a` as `--arch` and its value. An empty value is carried as an empty word, which keeps the pre-restore off
/// ([`pre_restore_words`]). `None` for any other word.
fn platform_carried(own: &[String], at: usize) -> Option<(Vec<String>, usize)> {
    let word = &own[at];
    let next = own.get(at + 1);
    if let Some((arch, taken)) = spelled_value(word, next, &[ARCH_SHORT_OPTION]) {
        return Some((vec![ARCH_OPTION.to_owned(), arch], taken));
    }
    let (value, taken) = spelled_value(word, next, &PLATFORM_OPTIONS)?;
    let carried = if value.is_empty() { vec![value] } else { own[at..at + taken].to_vec() };
    Some((carried, taken))
}

/// The value `word` gives an option spelled as one of `spellings`, as [`option_value`] reads it, and how many words
/// that reads: `next` for the spelling alone (two), the text after `=` or `:` for `-c=X` or `-c:X` (one).
fn spelled_value(word: &str, next: Option<&String>, spellings: &[&str]) -> Option<(String, usize)> {
    spellings.iter().find_map(|spelling| {
        if word == *spelling {
            return next.map(|next| (next.clone(), 2));
        }
        word.strip_prefix(spelling)
            .and_then(|after| after.strip_prefix(['=', ':']))
            .map(|value| (value.to_owned(), 1))
    })
}
