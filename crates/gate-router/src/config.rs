//! The routing file, `remote.json`, read from its text: the builder's `host` and its optional `data` (as a `builders`
//! entry's), the optional `hosts` (further builders,
//! which `gate push` reaches and routing neither reads nor refuses), the remote pool's `slots` (a whole
//! number 1 to 16, 1 when missing), `repos` (each repo name's list of `-like` patterns for the commands that route) and
//! the optional `first` (each repo name's list of the patterns whose commands rank the builder before every other while
//! it has a free slot) and the optional `outputs` (each repo name's globs for the files a routed run brings back), the optional `inputs` (each
//! repo name's globs for the ignored files a routed run sends) and the optional `noOutputs` (each repo name's list of the
//! `-like` patterns whose commands bring nothing back) and the optional `onlyReports` (each repo name's list of those whose
//! commands bring back only their test reports and a failed one's failure outputs) and the optional `siblings` (each repo name's list of
//! the sibling folder names a routed run of it may carry) and the optional `warmup` (the repo names whose
//! `.gate/warmup.toml` may warm their builder work folders) and the optional `desktop` (each repo name's list of the
//! `.gate/desktop.toml` patterns whose commands may run on the builder's desktop) and the optional `desktopSession`
//! (each repo name's list of the `.gate/desktop.toml` `session` patterns whose commands may run in the builder's
//! console session without the desktop lock) and the optional `hooks` (the repo
//! names whose gates started inside a git hook may route) and the optional `requireSiblings` (the repo names whose
//! declared siblings must all be beside the worktree for a run to route) and the optional `sendBuild` (the repo names whose routed
//! `dotnet test --no-build` may send the PC's build) and the optional `declarations` (each repo name's folder
//! holding the `.gate` files the repo has none of) and the optional `builders` (further builders a routed run may go
//! to, each with its own `host`, `os`, `root`, `slots`, `repos`, `first` and `outputs`, and an optional `data`, the builder's
//! tailnet IPv4 address a data channel dials). Keys match in any letter case and
//! unknown keys are ignored.
//! The text may hold `//` and `/* */` comments and trailing commas, as the
//! PowerShell gate's JSON reader allows; single-quoted strings are refused. A file that breaks a rule is unusable as a
//! whole, for the reason the PowerShell gate gives (or, for a host ssh or git would misread, a reason of its own),
//! which the caller says in [`ignored_line`].

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::governed::Governing;
use crate::key::{is_layout_char, is_layout_name};
use crate::like::{Pattern, eq_ignoring_case};
use crate::routing_file::{Kinds, ListedOutputs, RepoRouting, consented, judge_kind, read_consent};

/// The output globs of a repo the `outputs` key does not name.
pub const DEFAULT_OUTPUTS: [&str; 2] = ["**/bin/**", "**/.godot/mono/temp/bin/**"];

/// The output globs of a cargo repo the `outputs` key does not name: the top-level files of each profile folder, not
/// `deps/`, `build/` or `incremental/`.
pub const CARGO_OUTPUTS: [&str; 3] = ["target/*/*.exe", "target/*/*.dll", "target/*/*.pdb"];

/// The most slots the remote pool may have.
const MAX_SLOTS: u32 = 16;

/// The operating system a builder runs, which sets how a routed run's paths are written for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuilderOs {
    /// A Windows builder: paths keep the separator they were written with.
    Windows,
    /// A macOS builder: every path the rewrite recognises is written with `/`.
    Macos,
}

/// A builder a routed run may go to: the top-level `host`, or a `builders` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Builder {
    /// The builder's ssh host alias, as the file spells it.
    pub alias: String,
    /// The builder's operating system; `host` is always Windows.
    pub os: BuilderOs,
    /// The builder's root as the file writes it; `None` for the Windows default.
    pub root: Option<String>,
    /// The builder's remote pool size.
    pub slots: u32,
    /// The first 8 lower-case hex digits of the SHA-256 of the lower-cased alias for a `builders` entry and for a `hosts`
    /// entry ([`Config::named_builder`]), so neither shares `host`'s remote pool or hash caches; `None` for `host`.
    pub id: Option<String>,
    /// The builder's tailnet IPv4 address a data channel dials, a `builders` entry's `data`; `None` when the entry has
    /// none, and always for `host` and a `hosts` entry, which then send every byte over ssh.
    pub data: Option<std::net::Ipv4Addr>,
}

/// A `builders` entry: the builder, the repos it runs with their patterns, its own output globs, and whether a pick
/// may send a run to it; a not-routed entry is reached only by a run pinned to it, `gate push` and `gate check`.
#[derive(Debug, Clone)]
struct BuilderEntry {
    builder: Builder,
    repos: RepoTable,
    /// Each repo name's patterns whose commands rank this builder first while it is free ([`Config::first_patterns`]).
    first: RepoTable,
    outputs: RepoTable,
    failure_outputs: RepoTable,
    routed: bool,
    /// Each repo name's runtime identifier its routed dotnet builds are cross-built for, or why `crossBuild` cannot be
    /// used, which cross-builds none of the entry's repos.
    cross_build: Result<Vec<(String, String)>, String>,
}

/// A usable routing file.
#[derive(Debug, Clone)]
pub struct Config {
    /// `host`, then each `hosts` entry; never empty.
    builders: Vec<String>,
    /// Why `hosts` cannot be used, which routing ignores.
    hosts_problem: Option<String>,
    /// `host` as a builder, with the top-level `slots`.
    host: Builder,
    /// The `builders` entries, in file order.
    entries: Vec<BuilderEntry>,
    repos: Vec<(String, Vec<Pattern>)>,
    /// Each repo name's patterns whose commands rank `host` first while it is free ([`Config::first_patterns`]).
    first: RepoTable,
    outputs: Vec<(String, Vec<Pattern>)>,
    /// Each repo name's globs for the files a failed routed run brings back beside its test reports.
    failure_outputs: Vec<(String, Vec<Pattern>)>,
    inputs: Vec<(String, Vec<Pattern>)>,
    /// Each repo name's patterns whose commands bring nothing back, or why `noOutputs` cannot be used, which lists none.
    no_outputs: Result<RepoTable, String>,
    /// Each repo name's patterns whose commands bring back only their test reports and a failed one's failure outputs, or
    /// why `onlyReports` cannot be used, which lists none.
    only_reports: Result<RepoTable, String>,
    /// Each repo name's allowed sibling names, or why `siblings` cannot be used, which allows none.
    siblings: Result<Vec<(String, Vec<String>)>, String>,
    /// Each repo name's folder globs whose folders a routed run carries whole when a word names a path in one, or why
    /// `carriedFolders` cannot be used, which carries none.
    carried_folders: Result<Vec<(String, Vec<FolderGlob>)>, String>,
    /// Each repo name's user-level tools a routed run checks the builder's copy of, or why `userTools` cannot be used,
    /// which checks none.
    user_tools: Result<Vec<(String, Vec<UserTool>)>, String>,
    /// The repo names whose warm-up may run, or why `warmup` cannot be used, which consents to none.
    warmup: Result<Vec<String>, String>,
    /// Each repo name's allowed desktop patterns, or why `desktop` cannot be used, which allows none.
    desktop: Result<Vec<(String, Vec<String>)>, String>,
    /// Each repo name's allowed desktop session patterns, or why `desktopSession` cannot be used, which allows none.
    desktop_session: Result<Vec<(String, Vec<String>)>, String>,
    /// Each repo name's patterns whose commands a critical run may hold a builder for, or why `critical` cannot be used,
    /// which lists none.
    critical: Result<RepoTable, String>,
    /// The repo names whose gates started inside a git hook may route, or why `hooks` cannot be used, which consents to
    /// none.
    hooks: Result<Vec<String>, String>,
    /// The repo names whose commits' pre-commit hook stage may route, or why `commits` cannot be used, which consents to
    /// none.
    commits: Result<Vec<String>, String>,
    /// The repo names whose declared siblings are all required beside the worktree for a run to route, or why
    /// `requireSiblings` cannot be used, which requires none.
    require_siblings: Result<Vec<String>, String>,
    /// The ssh every gate ssh call runs, `None` when the key is missing, or why `ssh` cannot be used.
    ssh: Result<Option<PathBuf>, String>,
    /// The repo names whose routed `dotnet test --no-build` may send the PC's build, or why `sendBuild` cannot be used,
    /// which lets none.
    send_build: Result<Vec<String>, String>,
    /// Each repo name's declarations folder, as written, or why `declarations` cannot be used, which names none.
    declarations: Result<Vec<(String, String)>, String>,
    /// Each repo name's consent for its own `.gate/routing.toml`, or why `repoRouting` cannot be used, which consents to none.
    repo_routing: RepoRouting,
    /// What a worktree's own file says of its repo in place of this one's lists, in a decision about that worktree
    /// ([`crate::governed`]); `None` in the file as it reads.
    governing: Option<Governing>,
}

/// A routing file that is there but cannot be used: not a file, unreadable, or refused by [`Config::parse`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigProblem {
    /// The routing file's path.
    pub path: PathBuf,
    /// Why it cannot be used, as [`ignored_line`] says it.
    pub reason: String,
}

/// One repo name's pattern list.
type RepoTable = Vec<(String, Vec<Pattern>)>;

/// The line the caller says when it ignores the routing file at `path` for `reason`:
/// `gate: ignored <path>: <reason>; running locally`.
#[must_use]
pub fn ignored_line(path: &Path, reason: &str) -> String {
    format!("gate: ignored {}: {reason}; running locally", path.display())
}

impl Config {
    /// Reads the routing file's text; a leading byte order mark, comments and trailing commas are skipped.
    ///
    /// # Errors
    ///
    /// The reason the file is unusable, worded as the PowerShell gate words it: text that is not JSON, two keys of one
    /// object differing only in letter case, a value that is not a JSON object, a missing or empty `host`, a `slots`
    /// that is not a whole number 1 to 16, a missing `repos`, a `repos`, `first`, `outputs` or `inputs` that is not an object of
    /// arrays of non-empty valid patterns, or an output or input glob holding `[` or `]`.
    ///
    /// A `builders` that is not an array of objects, or an entry with a bad `host`, `os`, `root`, `slots`, `repos`,
    /// `first` or `outputs`, or whose `host` repeats the top-level `host`, a `hosts` entry or an earlier entry's in any ASCII letter
    /// case, is refused
    /// with a reason of the gate's own naming the entry (`builders[0].root must be an absolute path for a macos
    /// builder`): it changes where commands go.
    ///
    /// A `host` that is not an ssh alias or `user@host` of letters, digits, `.`, `_` and `-` is refused with a reason of
    /// the gate's own, since the PowerShell gate accepts it. A bad `hosts` leaves the file usable for routing, and
    /// [`Config::builders`] gives its reason. A bad `siblings` leaves it usable too, allowing no sibling, and
    /// [`Config::allowed_siblings`] gives its reason. So does a bad `carriedFolders`, carrying no folder, and
    /// [`Config::carried_folders`] gives its reason, and a bad `userTools`, checking no user tool, and
    /// [`Config::user_tools`] gives its reason, and a bad `warmup`, consenting to no warm-up, and
    /// [`Config::warmup_consented`] gives its reason, and a bad `desktop`, allowing no desktop pattern, and
    /// [`Config::allowed_desktop`] gives its reason, and a bad `desktopSession`, allowing no session pattern, and
    /// [`Config::allowed_desktop_session`] gives its reason, and a bad `critical`, letting no critical run hold a builder,
    /// and [`Config::critical_patterns`] gives its reason, and a bad `hooks`, consenting to no hook routing, and
    /// [`Config::hooks_allowed`] gives its reason, and a bad `commits`, consenting to no commit's hook stage routing, and
    /// [`Config::commits_allowed`] gives its reason, and a bad `requireSiblings`, requiring no sibling, and
    /// [`Config::siblings_required`] gives its reason, and a bad `ssh`, naming no ssh, and [`Config::ssh`] gives its
    /// reason, and a bad `sendBuild`, letting no repo send its build, and
    /// [`Config::send_build_allowed`] gives its reason, and a bad `noOutputs`, declaring no command, and
    /// [`Config::no_outputs`] gives its reason, and a bad `onlyReports`, declaring no command either, and
    /// [`Config::only_reports`] gives its reason, and a bad `declarations`, naming no folder, and
    /// [`Config::declarations_folder`] gives its reason, and a bad `repoRouting`, consenting to no repo's own routing
    /// file, and [`Config::repo_kinds`] gives its reason. A `builders` entry's bad `crossBuild` (no object, on an entry
    /// whose `os` is not `macos`, a value that is no string or no runtime identifier, or a repo without a non-empty
    /// list in the entry's `outputs`) leaves the file usable too, cross-building none of that entry's repos, and
    /// [`Config::cross_build_rid`] gives its reason.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = strict_json(text.strip_prefix('\u{feff}').unwrap_or(text));
        // PowerShell's JSON reader gives no value at all for blank text, which is then no JSON object.
        if text.trim().is_empty() {
            return Err("not a JSON object".to_owned());
        }
        let value: Value = serde_json::from_str(&text).map_err(|error| format!("Conversion from JSON failed with error: {error}"))?;
        check_key_casing(&value)?;
        let Value::Object(data) = value else {
            return Err("not a JSON object".to_owned());
        };
        let host = read_host(&data)?;
        let slots = read_slots(&data, "")?;
        let repos = read_table(&data, "repos", true, "")?;
        let first = read_table(&data, "first", false, "")?;
        let outputs = read_table(&data, "outputs", false, "")?;
        let failure_outputs = read_table(&data, "failureOutputs", false, "")?;
        let inputs = read_table(&data, "inputs", false, "")?;
        let host_data = read_data(&data, "")?;
        let entries = read_builder_entries(&data, &host)?;
        let (builders, hosts_problem) = match read_builders(&data, &host) {
            Ok(builders) => (builders, None),
            Err(problem) => (vec![host.clone()], Some(problem)),
        };
        Ok(Self {
            builders,
            hosts_problem,
            host: Builder {
                alias: host,
                os: BuilderOs::Windows,
                root: None,
                slots,
                id: None,
                data: host_data,
            },
            entries,
            repos,
            first,
            outputs,
            failure_outputs,
            inputs,
            no_outputs: read_item_table(&data, "noOutputs", judge_command_pattern),
            only_reports: read_item_table(&data, "onlyReports", judge_command_pattern),
            siblings: read_siblings(&data),
            carried_folders: read_carried_folders(&data),
            user_tools: read_user_tools(&data),
            warmup: read_warmup_consent(&data),
            desktop: read_item_table(&data, "desktop", judge_consent_pattern),
            desktop_session: read_item_table(&data, "desktopSession", judge_consent_pattern),
            critical: read_item_table(&data, "critical", judge_command_pattern),
            hooks: read_hooks_consent(&data),
            commits: read_commits_consent(&data),
            require_siblings: read_names(&data, "requireSiblings"),
            ssh: read_ssh(&data),
            send_build: read_names(&data, "sendBuild"),
            declarations: read_declarations(&data),
            repo_routing: read_consent(property(&data, "repoRouting")),
            governing: None,
        })
    }

    /// This file as it reads: itself, or a copy without the view of a worktree it holds.
    pub(crate) fn as_read(&self) -> Cow<'_, Config> {
        if self.governing.is_none() {
            return Cow::Borrowed(self);
        }
        Cow::Owned(Config {
            governing: None,
            ..self.clone()
        })
    }

    /// Whether the worktree's own file gives the Windows builders their patterns for `repo`, in a decision about it.
    pub(crate) fn declares_windows_patterns(&self, repo: &str) -> bool {
        self.governing
            .as_ref()
            .is_some_and(|governing| governing.patterns(BuilderOs::Windows, repo).is_some())
    }

    /// A copy of this file as a decision about the worktree `governing` speaks for sees it.
    pub(crate) fn governed_by(&self, governing: Governing) -> Config {
        Config {
            governing: Some(governing),
            ..self.clone()
        }
    }

    /// Whether `repoRouting` lets `repo`'s own file declare its patterns, which alone makes the repo a listed one.
    #[must_use]
    pub fn patterns_consented(&self, repo: &str) -> bool {
        consented(self, repo).patterns
    }

    /// The patterns of a builder that runs `os` for `repo`: those the worktree's own file declares in a decision about it,
    /// else `listed`, the builder's own in this file.
    fn patterns_or<'a>(&'a self, os: BuilderOs, repo: &str, listed: Option<&'a [Pattern]>) -> Option<&'a [Pattern]> {
        self.governing.as_ref().and_then(|governing| governing.patterns(os, repo)).or(listed)
    }

    /// The name of the list that gives a builder that runs `os` its patterns for `repo`, as [`Config::patterns_or`] finds
    /// them: `listed` for the builder's own in this file.
    fn list_name(&self, os: BuilderOs, repo: &str, listed: String) -> String {
        let governing = self.governing.as_ref().filter(|governing| governing.patterns(os, repo).is_some());
        governing.map_or(listed, |governing| governing.list_name(os))
    }

    /// The kinds of list `repoRouting` lets `repo`'s own `.gate/routing.toml` declare, its repo name matched in any
    /// letter case: none when it does not name the repo or there is no such key.
    ///
    /// # Errors
    ///
    /// Why the consent cannot be used: `repoRouting` is not an object, or the repo's entry is not an array holding only
    /// kinds ([`crate::routing_file::ListKind`]). Such a table consents to no repo, such an entry to nothing for its own, and the rest of the file is
    /// read whatever they hold.
    pub fn repo_kinds(&self, repo: &str) -> Result<Kinds, &str> {
        let table = self.repo_routing.as_ref().map_err(String::as_str)?;
        let entry = table.iter().find(|(name, _)| eq_ignoring_case(name, repo));
        entry.map_or(Ok(Kinds::default()), |(_, kinds)| kinds.as_ref().copied().map_err(String::as_str))
    }

    /// The folder `declarations` names for `repo`, as written, its repo name matched in any letter case: `None` when it
    /// does not name the repo or there is no such key. Whether the folder can be read is its reader's to judge.
    ///
    /// # Errors
    ///
    /// Why `declarations` cannot be used: not an object of non-empty strings. Such a value names no folder, and the
    /// rest of the file is read whatever it holds.
    pub fn declarations_folder(&self, repo: &str) -> Result<Option<&str>, &str> {
        match &self.declarations {
            Err(problem) => Err(problem),
            Ok(table) => Ok(table
                .iter()
                .find(|(name, _)| eq_ignoring_case(name, repo))
                .map(|(_, folder)| folder.as_str())),
        }
    }

    /// The `.gate/desktop.toml` patterns `desktop` allows `repo`'s commands to run on the builder's desktop, its repo
    /// name matched in any letter case: none when it does not name the repo. A declared pattern is allowed only when it
    /// is listed exactly, letter case included.
    ///
    /// # Errors
    ///
    /// Why `desktop` cannot be used: not an object of arrays of non-empty strings. Such a value allows no desktop
    /// pattern, and the rest of the file is read whatever it holds.
    pub fn allowed_desktop(&self, repo: &str) -> Result<&[String], &str> {
        match &self.desktop {
            Err(problem) => Err(problem),
            Ok(table) => Ok(find(table, repo).unwrap_or(&[])),
        }
    }

    /// The `.gate/desktop.toml` `session` patterns `desktopSession` allows `repo`'s commands to run in the builder's
    /// console session without the desktop lock, its repo name matched in any letter case: none when it does not name
    /// the repo. A declared session pattern is allowed only when it is listed exactly, letter case included; `desktop`
    /// never allows one.
    ///
    /// # Errors
    ///
    /// Why `desktopSession` cannot be used: not an object of arrays of non-empty strings. Such a value allows no session
    /// pattern, and the rest of the file is read whatever it holds.
    pub fn allowed_desktop_session(&self, repo: &str) -> Result<&[String], &str> {
        match &self.desktop_session {
            Err(problem) => Err(problem),
            Ok(table) => Ok(find(table, repo).unwrap_or(&[])),
        }
    }

    /// The patterns `critical` lists for `repo`, its repo name matched in any letter case: none when it does not name the
    /// repo or there is no such key. A critical run given `--builder` or `--os` holds a builder only for a command one of
    /// them matches, on the words the `repos` patterns are matched on.
    ///
    /// # Errors
    ///
    /// Why `critical` cannot be used: not an object of arrays of non-empty valid patterns. Such a value lists none, and
    /// the rest of the file is read whatever it holds.
    pub fn critical_patterns(&self, repo: &str) -> Result<&[Pattern], &str> {
        match &self.critical {
            Err(problem) => Err(problem),
            Ok(table) => Ok(find(table, repo).unwrap_or(&[])),
        }
    }

    /// Whether `desktop` or `desktopSession` allows any repo a pattern: `false` when neither key can be used or both list
    /// only empty arrays.
    #[must_use]
    pub fn has_desktop_consent(&self) -> bool {
        let any = |table: &Result<Vec<(String, Vec<String>)>, String>| {
            table.as_ref().is_ok_and(|table| table.iter().any(|(_, patterns)| !patterns.is_empty()))
        };
        any(&self.desktop) || any(&self.desktop_session)
    }

    /// Whether `desktop` or `desktopSession` allows `repo` a pattern, its repo name matched in any letter case: `false`
    /// when neither key can be used or neither lists one for it.
    #[must_use]
    pub fn has_desktop_consent_for(&self, repo: &str) -> bool {
        let consents = |allowed: Result<&[String], &str>| allowed.is_ok_and(|patterns| !patterns.is_empty());
        consents(self.allowed_desktop(repo)) || consents(self.allowed_desktop_session(repo))
    }

    /// Whether `warmup` lets `repo` run its warm-up, its repo name matched in any letter case: `false` when it does not
    /// name the repo or there is no such key.
    ///
    /// # Errors
    ///
    /// Why `warmup` cannot be used: not an array of non-empty strings. Such a value consents to no warm-up, and the rest
    /// of the file is read whatever it holds.
    pub fn warmup_consented(&self, repo: &str) -> Result<bool, &str> {
        match &self.warmup {
            Err(problem) => Err(problem),
            Ok(names) => Ok(names.iter().any(|name| eq_ignoring_case(name, repo))),
        }
    }

    /// Whether `hooks` lets a gate started inside a git hook in `repo` route, its repo name matched in any letter case:
    /// `false` when it does not name the repo or there is no such key.
    ///
    /// # Errors
    ///
    /// Why `hooks` cannot be used: not an array of non-empty strings. Such a value consents to no repo, and the rest of
    /// the file is read whatever it holds.
    pub fn hooks_allowed(&self, repo: &str) -> Result<bool, &str> {
        match &self.hooks {
            Err(problem) => Err(problem),
            Ok(names) => Ok(names.iter().any(|name| eq_ignoring_case(name, repo))),
        }
    }

    /// Whether `commits` lets a commit of `repo` route its pre-commit hook stage, its repo name matched in any letter
    /// case: `false` when it does not name the repo or there is no such key.
    ///
    /// # Errors
    ///
    /// Why `commits` cannot be used: not an array of non-empty strings. Such a value consents to no repo, and the rest of
    /// the file is read whatever it holds.
    pub fn commits_allowed(&self, repo: &str) -> Result<bool, &str> {
        match &self.commits {
            Err(problem) => Err(problem),
            Ok(names) => Ok(names.iter().any(|name| eq_ignoring_case(name, repo))),
        }
    }

    /// Whether `requireSiblings` requires every declared sibling of `repo` beside the worktree for its run to route, its
    /// repo name matched in any letter case: `false` when it does not name the repo or there is no such key. In a decision
    /// about a worktree whose own file answers, that answer, whatever `requireSiblings` holds.
    ///
    /// # Errors
    ///
    /// Why `requireSiblings` cannot be used: not an array of non-empty strings. Such a value requires no sibling, and the
    /// rest of the file is read whatever it holds.
    pub fn siblings_required(&self, repo: &str) -> Result<bool, &str> {
        if let Some(required) = self.governing.as_ref().and_then(|governing| governing.require_siblings(repo)) {
            return Ok(required);
        }
        match &self.require_siblings {
            Err(problem) => Err(problem),
            Ok(names) => Ok(names.iter().any(|name| eq_ignoring_case(name, repo))),
        }
    }

    /// The ssh `ssh` names, which every gate ssh call runs in place of the `ssh.exe` found along `PATH`: `None` when
    /// there is no such key.
    ///
    /// # Errors
    ///
    /// Why `ssh` cannot be used: not a string, or not an absolute path to a file named `ssh.exe`. Such a value names no ssh, and the rest of the
    /// file is read whatever it holds.
    pub fn ssh(&self) -> Result<Option<&Path>, &str> {
        match &self.ssh {
            Err(problem) => Err(problem),
            Ok(path) => Ok(path.as_deref()),
        }
    }

    /// Whether `sendBuild` lets a routed `dotnet test --no-build` of `repo` send the PC's build of its project, so the
    /// builder keeps the word, its repo name matched in any letter case: `false` when it does not name the repo or there
    /// is no such key, and the run's `--no-build` is dropped on the builder as before.
    ///
    /// # Errors
    ///
    /// Why `sendBuild` cannot be used: not an array of non-empty strings. Such a value lets no repo send, and the rest of
    /// the file is read whatever it holds.
    pub fn send_build_allowed(&self, repo: &str) -> Result<bool, &str> {
        match &self.send_build {
            Err(problem) => Err(problem),
            Ok(names) => Ok(names.iter().any(|name| eq_ignoring_case(name, repo))),
        }
    }

    /// The patterns `noOutputs` lists for `repo`, its repo name matched in any letter case: none when it does not name the
    /// repo or there is no such key. A command one of them matches, on the words the `repos` patterns are matched on,
    /// brings neither its outputs nor its failure outputs back, on every builder.
    ///
    /// # Errors
    ///
    /// Why `noOutputs` cannot be used: not an object of arrays of non-empty valid patterns. Such a value lists none, and
    /// the rest of the file is read whatever it holds.
    pub fn no_outputs(&self, repo: &str) -> Result<&[Pattern], &str> {
        match &self.no_outputs {
            Err(problem) => Err(problem),
            Ok(table) => Ok(find(table, repo).unwrap_or(&[])),
        }
    }

    /// The patterns `onlyReports` lists for `repo`, its repo name matched in any letter case: none when it does not name the
    /// repo or there is no such key. A command one of them matches, on the words the `repos` patterns are matched on,
    /// brings back only the outputs under its globs that name a `TestResults` folder and, when it fails, its failure
    /// outputs, on every builder, unless `noOutputs` lists it too ([`Config::no_outputs`]).
    ///
    /// # Errors
    ///
    /// Why `onlyReports` cannot be used: not an object of arrays of non-empty valid patterns. Such a value lists none, and
    /// the rest of the file is read whatever it holds.
    pub fn only_reports(&self, repo: &str) -> Result<&[Pattern], &str> {
        match &self.only_reports {
            Err(problem) => Err(problem),
            Ok(table) => Ok(find(table, repo).unwrap_or(&[])),
        }
    }

    /// Whether `hooks` names any repo at all: `false` when the key is missing, the list is empty, or its value cannot
    /// be used ([`Config::hooks_allowed`]).
    #[must_use]
    pub fn hooks_name_a_repo(&self) -> bool {
        match &self.hooks {
            Ok(names) => !names.is_empty(),
            Err(_) => false,
        }
    }

    /// The sibling names `siblings` allows `repo` to carry, its repo name matched in any letter case: none when it does
    /// not name the repo.
    ///
    /// # Errors
    ///
    /// Why `siblings` cannot be used: not an object of arrays of folder names the builder can lay out
    /// ([`is_layout_name`]). Such a value allows no sibling, and the rest of the file is read whatever it holds.
    pub fn allowed_siblings(&self, repo: &str) -> Result<&[String], &str> {
        match &self.siblings {
            Err(problem) => Err(problem),
            Ok(table) => Ok(find(table, repo).unwrap_or(&[])),
        }
    }

    /// The folder globs `carriedFolders` gives `repo`, as written, its repo name matched in any letter case: none when
    /// it does not name the repo. A routed run whose word names a path inside a folder one of them matches carries that
    /// folder whole.
    ///
    /// # Errors
    ///
    /// Why `carriedFolders` cannot be used: not an object of arrays of folder globs below the worktree root
    /// ([`is_folder_glob`]). Such a value carries no folder for any repo, and the rest of the file is read whatever it
    /// holds.
    pub fn carried_folders(&self, repo: &str) -> Result<&[FolderGlob], &str> {
        match &self.carried_folders {
            Err(problem) => Err(problem),
            Ok(table) => Ok(find(table, repo).unwrap_or(&[])),
        }
    }

    /// The user-level tools `userTools` gives `repo`, in file order, its repo name matched in any letter case: none when
    /// it does not name the repo. A routed run whose command one of a tool's `commands` patterns matches checks the
    /// builder's copy of that tool.
    ///
    /// # Errors
    ///
    /// Why `userTools` cannot be used: not an object of arrays of `{"path", "commands"}` objects, each path
    /// home-relative and each command a valid pattern. Such a value checks no tool for any repo, and the rest of the file
    /// is read whatever it holds.
    pub fn user_tools(&self, repo: &str) -> Result<&[UserTool], &str> {
        match &self.user_tools {
            Err(problem) => Err(problem),
            Ok(table) => Ok(find(table, repo).unwrap_or(&[])),
        }
    }

    /// Every repo name's user-level tools, in file order ([`Config::user_tools`]).
    ///
    /// # Errors
    ///
    /// Why `userTools` cannot be used, as [`Config::user_tools`] gives it.
    pub fn all_user_tools(&self) -> Result<&[(String, Vec<UserTool>)], &str> {
        self.user_tools.as_deref().map_err(String::as_str)
    }

    /// The builder's host alias, the one a routed run goes to.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.builders[0]
    }

    /// Every builder: `host`, then each `hosts` entry in file order, an entry equal to an earlier one in any letter case
    /// skipped.
    ///
    /// # Errors
    ///
    /// Why `hosts` cannot be used: not an array of strings, or an entry `host` would refuse. Routing reads the file
    /// whatever `hosts` holds.
    pub fn builders(&self) -> Result<&[String], &str> {
        match &self.hosts_problem {
            Some(problem) => Err(problem),
            None => Ok(&self.builders),
        }
    }

    /// The remote pool's size.
    #[must_use]
    pub fn slots(&self) -> u32 {
        self.host.slots
    }

    /// The `builders` entries' builders, in file order.
    pub fn builder_entries(&self) -> impl Iterator<Item = &Builder> {
        self.entries.iter().map(|entry| &entry.builder)
    }

    /// Whether `builder`, a `builders` entry as [`Config::builder_entries`] gives it, may be among the builders a pick
    /// sends a run to: `false` for an entry the file marks `"routed": false`, which only a run pinned to it, `gate push`
    /// and `gate check` reach. It is `false` too for `host` and for a `hosts` entry, which are no entry of this list.
    #[must_use]
    pub fn builder_routed(&self, builder: &Builder) -> bool {
        self.entries.iter().any(|entry| entry.routed && entry.builder == *builder)
    }

    /// The builder whose alias is `alias` in any ASCII letter case: `host`, else a `builders` entry; `None` for any
    /// other alias, a `hosts` entry among them.
    #[must_use]
    pub fn builder(&self, alias: &str) -> Option<&Builder> {
        std::iter::once(&self.host)
            .chain(self.builder_entries())
            .find(|builder| builder.alias.eq_ignore_ascii_case(alias))
    }

    /// The builder the file lists as `host` in any ASCII letter case, its alias as the file spells it: `host`, a `hosts`
    /// entry, or a `builders` entry, routed or not. A `hosts` entry that is no `builders` entry is a Windows builder with
    /// the default root and the top-level slots, as `host` is, and an id of its own as a `builders` entry has, so its
    /// remote pool and its hash caches are not `host`'s. `host` and the `builders` entries are looked at first, so an
    /// unusable `hosts` value refuses only a name found nowhere else. `Ok(None)` for a host the file does not list.
    /// What `gate run --builder` and `gate check --builder` both name a builder by.
    ///
    /// # Errors
    ///
    /// Why `hosts` cannot be used ([`Config::builders`]), for a host that is neither `host` nor a `builders` entry.
    pub fn named_builder(&self, host: &str) -> Result<Option<Builder>, &str> {
        if let Some(builder) = self.builder(host) {
            return Ok(Some(builder.clone()));
        }
        let in_hosts = self.builders()?.iter().find(|alias| alias.eq_ignore_ascii_case(host));
        Ok(in_hosts.map(|alias| Builder {
            alias: alias.clone(),
            os: BuilderOs::Windows,
            root: None,
            slots: self.slots(),
            id: Some(builder_id(alias)),
            data: None,
        }))
    }

    /// The patterns `builder`'s own listing gives `repo`: its `builders` entry's `repos`, routed or not, or the top-level
    /// `repos` for `host`; `None` when that listing does not name the repo, and for a `hosts` entry, which lists none. A list the
    /// worktree's own file declares for the builder's system stands in place of it, whichever builder it is.
    pub(crate) fn own_patterns(&self, builder: &Builder, repo: &str) -> Option<&[Pattern]> {
        let listed = match self.entries.iter().find(|entry| entry.builder == *builder) {
            Some(entry) => find(&entry.repos, repo),
            None if *builder == self.host => self.patterns(repo),
            None => None,
        };
        self.patterns_or(builder.os, repo, listed)
    }

    /// The patterns `builder`'s own `first` gives `repo`: its `builders` entry's `first`, routed or not, or the top-level
    /// `first` for `host`; `None` when that listing does not name the repo, and for a `hosts` entry, which lists none. A
    /// command one of them matches ranks the builder before every other while it has room for the run; it never makes the
    /// builder a candidate, which only `repos` does.
    #[must_use]
    pub fn first_patterns(&self, builder: &Builder, repo: &str) -> Option<&[Pattern]> {
        match self.entries.iter().find(|entry| entry.builder == *builder) {
            Some(entry) => find(&entry.first, repo),
            None if *builder == self.host => find(&self.first, repo),
            None => None,
        }
    }

    /// `host` as a builder.
    pub(crate) fn host_builder(&self) -> &Builder {
        &self.host
    }

    /// The builders that may run `repo`'s commands, in file order, each with the patterns listed for the repo: each
    /// routed `builders` entry whose `repos` lists it, then `host` when `repos` does. It is the order the pick's scorer
    /// is fed and breaks its ties by. An entry marked `"routed": false` is never among them. In a decision about a worktree
    /// whose own file declares the patterns of a system, every such builder of that system has those.
    pub(crate) fn routes(&self, repo: &str) -> Vec<(&Builder, &[Pattern])> {
        let entries = self.entries.iter().filter(|entry| entry.routed).filter_map(|entry| {
            self.patterns_or(entry.builder.os, repo, find(&entry.repos, repo))
                .map(|patterns| (&entry.builder, patterns))
        });
        let host = self.patterns_or(self.host.os, repo, self.patterns(repo));
        entries.chain(host.map(|patterns| (&self.host, patterns))).collect()
    }

    /// The builders that may run `repo`'s commands, in file order ([`Config::routes`]), each with the name of the list
    /// that holds its patterns: `repos.<repo>` for the top-level `repos`, `builders[<n>].repos.<repo>` for a `builders`
    /// entry's own, `n` its index in the file's `builders` array and the repo spelled as `repo` is, or
    /// `patterns.<system> of <file>` for the one the worktree's own file declares.
    #[must_use]
    pub(crate) fn routes_with_lists(&self, repo: &str) -> Vec<(&Builder, &[Pattern], String)> {
        let entries = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.routed)
            .filter_map(|(index, entry)| {
                let os = entry.builder.os;
                let name = || self.list_name(os, repo, format!("builders[{index}].repos.{repo}"));
                self.patterns_or(os, repo, find(&entry.repos, repo))
                    .map(|patterns| (&entry.builder, patterns, name()))
            });
        let os = self.host.os;
        let host = self.patterns_or(os, repo, self.patterns(repo));
        entries
            .chain(host.map(|patterns| (&self.host, patterns, self.list_name(os, repo, format!("repos.{repo}")))))
            .collect()
    }

    /// Whether any builder may run `repo`'s commands: `repos` or a `builders` entry's `repos` lists it, its name matched
    /// in any letter case, or `repoRouting` lets its own file declare its patterns ([`Config::patterns_consented`]).
    #[must_use]
    pub fn is_routed(&self, repo: &str) -> bool {
        self.patterns_consented(repo) || !self.routes(repo).is_empty()
    }

    /// Whether `repo`'s warm-ups may have a target on `host`: the top-level `repos` lists it, its name matched in any letter
    /// case, or `repoRouting` lets its own file declare its patterns.
    #[must_use]
    pub fn lists_on_host(&self, repo: &str) -> bool {
        self.patterns_consented(repo) || self.patterns(repo).is_some()
    }

    /// How many patterns the lists of the builders that run `os` hold for `repo` in this file, `host`'s and each
    /// `builders` entry's, routed or not, added up.
    #[must_use]
    pub fn listed_patterns(&self, repo: &str, os: BuilderOs) -> usize {
        let host = self.patterns(repo).filter(|_| self.host.os == os);
        let entries = self.entries.iter().filter(|entry| entry.builder.os == os);
        let lists = entries.filter_map(|entry| find(&entry.repos, repo)).chain(host);
        lists.map(<[Pattern]>::len).sum()
    }

    /// Whether any listing names `repo`, matched in any letter case: the top-level `repos`, or a `builders` entry's
    /// `repos`, routed or not. A repo only a not-routed entry lists is reached only by a run pinned to that entry.
    /// A repo whose own file `repoRouting` lets declare its patterns is listed whatever they name.
    #[must_use]
    pub fn lists(&self, repo: &str) -> bool {
        self.patterns_consented(repo) || self.patterns(repo).is_some() || self.entries.iter().any(|entry| find(&entry.repos, repo).is_some())
    }

    /// The output globs listed for `repo` on `builder`: the entry's own `outputs` for a `builders` entry; for `host` and a
    /// `hosts` entry those the repo's own file declares, `declared`, else the top-level `outputs`. `None` when that list
    /// does not name the repo.
    pub(crate) fn own_outputs_on(&self, builder: &Builder, repo: &str, declared: Option<&[String]>) -> Option<ListedOutputs> {
        match self.entries.iter().find(|entry| entry.builder == *builder) {
            Some(entry) => find(&entry.outputs, repo).map(globs_text).map(ListedOutputs::unlisted),
            None => declared
                .map(ListedOutputs::declared)
                .or_else(|| self.own_outputs(repo).map(ListedOutputs::unlisted)),
        }
    }

    /// The failure output globs listed for `repo` on `builder`: the entry's own `failureOutputs` for a `builders` entry; for
    /// `host` and a `hosts` entry those the repo's own file declares, `declared`, else the top-level `failureOutputs`. None
    /// when that list does not name the repo.
    pub(crate) fn failure_outputs_on(&self, builder: &Builder, repo: &str, declared: Option<&[String]>) -> Vec<String> {
        match self.entries.iter().find(|entry| entry.builder == *builder) {
            Some(entry) => find(&entry.failure_outputs, repo).map_or_default(globs_text),
            None => declared.map_or_else(|| self.failure_outputs(repo), <[String]>::to_vec),
        }
    }

    /// The failure output globs the top-level `failureOutputs` lists for `repo`: none when it does not name it.
    #[must_use]
    pub fn failure_outputs(&self, repo: &str) -> Vec<String> {
        find(&self.failure_outputs, repo).map_or_default(globs_text)
    }

    /// The runtime identifier `builder`'s `builders` entry cross-builds `repo`'s routed dotnet builds for, its repo name
    /// matched in any letter case: `None` when its `crossBuild` does not name the repo or there is no such key, and for
    /// `host` and a `hosts` entry, which are no `builders` entry.
    ///
    /// # Errors
    ///
    /// Why the entry's `crossBuild` cannot be used ([`Config::parse`]). Such a value cross-builds none of the entry's
    /// repos, and the rest of the file is read whatever it holds.
    pub fn cross_build_rid(&self, builder: &Builder, repo: &str) -> Result<Option<&str>, &str> {
        let Some(entry) = self.entries.iter().find(|entry| entry.builder == *builder) else {
            return Ok(None);
        };
        match &entry.cross_build {
            Err(problem) => Err(problem),
            Ok(table) => Ok(table.iter().find(|(name, _)| eq_ignoring_case(name, repo)).map(|(_, rid)| rid.as_str())),
        }
    }

    /// Why each `builders` entry's `crossBuild` cannot be used, one reason per such entry in file order, as
    /// [`Config::cross_build_rid`] gives it; none when every entry's value can be.
    #[must_use]
    pub fn cross_build_problems(&self) -> Vec<&str> {
        self.entries
            .iter()
            .filter_map(|entry| entry.cross_build.as_ref().err().map(String::as_str))
            .collect()
    }

    /// The patterns `repos` lists for `repo`, matched in any letter case, or `None` when it does not list it.
    #[must_use]
    pub fn patterns(&self, repo: &str) -> Option<&[Pattern]> {
        find(&self.repos, repo)
    }

    /// The output globs `outputs` lists for `repo`, or `None` when it does not name it.
    #[must_use]
    pub fn own_outputs(&self, repo: &str) -> Option<Vec<String>> {
        find(&self.outputs, repo).map(globs_text)
    }

    /// The input globs `inputs` lists for `repo`, matched in any letter case: none when it does not name it.
    #[must_use]
    pub fn inputs(&self, repo: &str) -> Vec<String> {
        find(&self.inputs, repo).map_or_else(Vec::new, |globs| globs.iter().map(|glob| glob.as_str().to_owned()).collect())
    }
}

/// The text as strict JSON: its `//` line comments, `/* */` block comments and trailing commas (a `,` followed only by
/// white space or comments before `}` or `]`) taken out, each only outside a string. A block comment leaves a space
/// and its line breaks, so the tokens around it stay apart and the parser's line numbers stay true; one never closed
/// is left for the parser to refuse.
fn strict_json(text: &str) -> String {
    drop_trailing_commas(&drop_comments(text))
}

/// Where a JSON text's strings are, one character at a time.
#[derive(Default)]
struct Strings {
    inside: bool,
    escaped: bool,
}

impl Strings {
    /// Whether `ch`, the next character, lies outside every string; a string's quotes count as inside it.
    fn outside(&mut self, ch: char) -> bool {
        if !self.inside {
            self.inside = ch == '"';
            return !self.inside;
        }
        if self.escaped {
            self.escaped = false;
        } else if ch == '\\' {
            self.escaped = true;
        } else if ch == '"' {
            self.inside = false;
        }
        false
    }
}

fn drop_comments(text: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    let mut strings = Strings::default();
    let mut rest = text;
    while let Some(ch) = rest.chars().next() {
        if strings.outside(ch)
            && let Some(after) = skip_comment(rest, &mut kept)
        {
            rest = after;
            continue;
        }
        kept.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    kept
}

/// When `rest` starts with a comment, the text after it, with what stands for it pushed to `kept`: nothing for a line
/// comment, whose line break stays in the text, and a space and its line breaks for a closed block comment.
fn skip_comment<'a>(rest: &'a str, kept: &mut String) -> Option<&'a str> {
    if let Some(after) = rest.strip_prefix("//") {
        return Some(after.find('\n').map_or("", |end| &after[end..]));
    }
    let after = rest.strip_prefix("/*")?;
    let end = after.find("*/")?;
    kept.push(' ');
    kept.extend(after[..end].chars().filter(|ch| *ch == '\n'));
    Some(&after[end + 2..])
}

/// The text with each comma outside a string that only white space separates from a `}` or `]` made a space.
fn drop_trailing_commas(text: &str) -> String {
    let mut strings = Strings::default();
    text.char_indices()
        .map(|(index, ch)| {
            let outside = strings.outside(ch);
            let trailing = outside && ch == ',' && text[index + 1..].trim_start().starts_with(['}', ']']);
            if trailing { ' ' } else { ch }
        })
        .collect()
}

/// The globs' texts.
fn globs_text(globs: &[Pattern]) -> Vec<String> {
    globs.iter().map(|glob| glob.as_str().to_owned()).collect()
}

/// The list `table` holds for `repo`, its name matched in any letter case.
fn find<'a, T>(table: &'a [(String, Vec<T>)], repo: &str) -> Option<&'a [T]> {
    table
        .iter()
        .find(|(name, _)| eq_ignoring_case(name, repo))
        .map(|(_, items)| items.as_slice())
}

/// Refuses an object anywhere in the file holding two keys that differ only in letter case, as PowerShell's
/// `ConvertFrom-Json` does: its objects look keys up in any case.
fn check_key_casing(value: &Value) -> Result<(), String> {
    match value {
        Value::Object(object) => {
            let keys: Vec<&String> = object.keys().collect();
            for (index, key) in keys.iter().enumerate() {
                if let Some(existing) = keys[..index].iter().find(|earlier| eq_ignoring_case(earlier, key)) {
                    return Err(format!(
                        "Cannot convert the JSON string because it contains keys with different casing. Please use the \
                         -AsHashTable switch instead. The key that was attempted to be added to the existing key \
                         '{existing}' was '{key}'."
                    ));
                }
            }
            object.values().try_for_each(check_key_casing)
        }
        Value::Array(items) => items.iter().try_for_each(check_key_casing),
        _ => Ok(()),
    }
}

/// The value of an object's key, matched in any letter case.
fn property<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    object.iter().find(|(name, _)| eq_ignoring_case(name, key)).map(|(_, value)| value)
}

/// The `host`: an ssh alias or `user@host`, both parts of letters, digits, `.`, `_` and `-`, neither starting with
/// `-`. The host reaches ssh's argument list, a git `host:path` URL and `ssh_config` `%h` expansion, so only those
/// characters are safe in all three.
fn read_host(data: &Map<String, Value>) -> Result<String, String> {
    let value = property(data, "host").ok_or_else(|| "host is missing".to_owned())?;
    checked_host(value, &HOST_REFUSALS)
}

/// The builders: `host`, then each entry of the optional `hosts`, an array of strings each checked as `host` is, in
/// file order, an entry equal to an earlier builder in any letter case skipped.
fn read_builders(data: &Map<String, Value>, host: &str) -> Result<Vec<String>, String> {
    let mut builders = vec![host.to_owned()];
    let Some(value) = property(data, "hosts") else {
        return Ok(builders);
    };
    let Value::Array(entries) = value else {
        return Err("hosts must be an array of strings".to_owned());
    };
    for entry in entries {
        let entry = checked_host(entry, &HOSTS_REFUSALS)?;
        if !builders.iter().any(|earlier| eq_ignoring_case(earlier, &entry)) {
            builders.push(entry);
        }
    }
    Ok(builders)
}

/// The reasons a key holding a host gives for each kind of host it refuses.
struct HostRefusals {
    /// Not a string, or an empty one.
    empty: &'static str,
    /// One letter, which git reads as a drive.
    drive: &'static str,
    /// Not an ssh alias or `user@host` of letters, digits, `.`, `_` and `-`.
    characters: &'static str,
}

/// The reasons of `host`. A host that is not an ssh alias or `user@host` of letters, digits, `.`, `_` and `-` is
/// refused for a reason of the gate's own, since the PowerShell gate accepts such a host; one of one letter because
/// git reads `b:path` as a path on drive `B:`, not as `path` on the host.
const HOST_REFUSALS: HostRefusals = HostRefusals {
    empty: "host must be a non-empty string",
    drive: "host must not be a single letter, which a git host:path URL reads as a drive",
    characters: "host must be an ssh alias or user@host of letters, digits, '.', '_' and '-', not starting with '-'",
};

/// The reasons of a `hosts` entry, worded as those of `host`.
const HOSTS_REFUSALS: HostRefusals = HostRefusals {
    empty: "hosts entries must each be a non-empty string",
    drive: "hosts entries must not be a single letter, which a git host:path URL reads as a drive",
    characters: "hosts entries must each be an ssh alias or user@host of letters, digits, '.', '_' and '-', not starting with '-'",
};

/// Whether `host` is one a routing file's `host` may hold: an ssh alias or `user@host` of letters, digits, `.`, `_`
/// and `-`, not starting with `-`, and not one letter.
#[must_use]
pub fn is_usable_host(host: &str) -> bool {
    checked_host(&Value::String(host.to_owned()), &HOST_REFUSALS).is_ok()
}

/// `value` as a host, or the reason from `refusals` it is refused for.
fn checked_host(value: &Value, refusals: &HostRefusals) -> Result<String, String> {
    match value {
        Value::String(host) if is_drive_letter(host) => Err(refusals.drive.to_owned()),
        Value::String(host) if is_host(host) => Ok(host.clone()),
        Value::String(host) if !host.is_empty() => Err(refusals.characters.to_owned()),
        _ => Err(refusals.empty.to_owned()),
    }
}

/// Whether `host` is one ASCII letter, which a git `host:path` URL reads as a drive.
fn is_drive_letter(host: &str) -> bool {
    host.len() == 1 && host.bytes().all(|byte| byte.is_ascii_alphabetic())
}

/// Whether `host` is an ssh alias or `user@host`: at most one `@`, each part a [`host_part`].
fn is_host(host: &str) -> bool {
    match host.split_once('@') {
        Some((user, name)) => host_part(user) && host_part(name),
        None => host_part(host),
    }
}

/// Whether `part` is a non-empty run of ASCII letters, digits, `.`, `_` and `-` that does not start with `-`.
fn host_part(part: &str) -> bool {
    let mut chars = part.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first != '-' && host_part_char(first) && chars.all(host_part_char)
}

/// Whether `ch` may stand in a host part: an ASCII letter, a digit, `.`, `_` or `-`.
fn host_part_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-')
}

/// `slots`, 1 when missing: any JSON number that is a whole number 1 to 16, so `2` and `2.0` are both 2. A reason
/// starts with `prefix`, which names the object holding the key (`builders[0].`), empty at the top level.
fn read_slots(data: &Map<String, Value>, prefix: &str) -> Result<u32, String> {
    let Some(value) = property(data, "slots") else {
        return Ok(1);
    };
    value
        .as_f64()
        .and_then(|number| (1..=MAX_SLOTS).find(|count| f64::from(*count).total_cmp(&number).is_eq()))
        .ok_or_else(|| format!("{prefix}slots must be a whole number 1 to {MAX_SLOTS}"))
}

/// The `repos`, `outputs` or `inputs` table: each repo name's pattern list, in file order; an empty table when the key is
/// missing and not `required`. A reason starts with `prefix`, which names the object holding the key
/// (`builders[0].`), empty at the top level.
fn read_table(data: &Map<String, Value>, key: &str, required: bool, prefix: &str) -> Result<RepoTable, String> {
    let Some(value) = property(data, key) else {
        return if required {
            Err(format!("{prefix}{key} is missing"))
        } else {
            Ok(Vec::new())
        };
    };
    let Value::Object(table) = value else {
        return Err(format!("{prefix}{key} must be a JSON object"));
    };
    table
        .iter()
        .map(|(name, list)| Ok((name.clone(), read_list(prefix, key, name, list)?)))
        .collect()
}

/// The `builders` entries, in file order; none when the key is missing. Any problem refuses the file.
fn read_builder_entries(data: &Map<String, Value>, host: &str) -> Result<Vec<BuilderEntry>, String> {
    let Some(value) = property(data, "builders") else {
        return Ok(Vec::new());
    };
    let Value::Array(items) = value else {
        return Err("builders must be an array of objects".to_owned());
    };
    let hosts: Vec<(usize, &str)> = match property(data, "hosts") {
        Some(Value::Array(hosts)) => hosts
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| entry.as_str().map(|entry| (index, entry)))
            .collect(),
        _ => Vec::new(),
    };
    let mut entries: Vec<BuilderEntry> = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let prefix = format!("builders[{index}].");
        let Value::Object(object) = item else {
            return Err(format!("builders[{index}] must be a JSON object"));
        };
        let entry = read_builder_entry(object, &prefix)?;
        if let Some(named) = named_already(&entry.builder.alias, host, &hosts, &entries) {
            return Err(format!("{prefix}host repeats {named}"));
        }
        entries.push(entry);
    }
    Ok(entries)
}

/// Where the file already names the builder `alias`, in any ASCII letter case: `host`, a string entry of `hosts`
/// (`hosts[M]`, `hosts` holding each string entry with its index) or an earlier `builders` entry (`builders[M].host`).
fn named_already(alias: &str, host: &str, hosts: &[(usize, &str)], entries: &[BuilderEntry]) -> Option<String> {
    if alias.eq_ignore_ascii_case(host) {
        return Some("host".to_owned());
    }
    if let Some((index, _)) = hosts.iter().find(|(_, entry)| entry.eq_ignore_ascii_case(alias)) {
        return Some(format!("hosts[{index}]"));
    }
    entries
        .iter()
        .position(|earlier| earlier.builder.alias.eq_ignore_ascii_case(alias))
        .map(|earlier| format!("builders[{earlier}].host"))
}

/// One `builders` entry, its reasons starting with `prefix` (`builders[0].`): `host` checked as the top-level one is,
/// `os` `windows` or `macos` in any ASCII letter case, `root` ([`read_builder_root`]), `slots` as the top-level one,
/// `routed` `true` (the default) or `false`, `repos` an object naming at least one repo, which a not-routed entry may
/// leave empty or missing, and `first`, `outputs` and `failureOutputs` as the top-level ones.
fn read_builder_entry(object: &Map<String, Value>, prefix: &str) -> Result<BuilderEntry, String> {
    let host = property(object, "host").ok_or_else(|| format!("{prefix}host is missing"))?;
    let alias = checked_host(host, &HOST_REFUSALS).map_err(|reason| format!("{prefix}{reason}"))?;
    let os = read_builder_os(object, prefix)?;
    let root = read_builder_root(object, os, prefix)?;
    let slots = read_slots(object, prefix)?;
    let routed = match property(object, "routed") {
        None => true,
        Some(Value::Bool(routed)) => *routed,
        Some(_) => return Err(format!("{prefix}routed must be true or false")),
    };
    let repos = read_table(object, "repos", routed, prefix)?;
    if routed && repos.is_empty() {
        return Err(format!("{prefix}repos must name at least one repo"));
    }
    let first = read_table(object, "first", false, prefix)?;
    let outputs = read_table(object, "outputs", false, prefix)?;
    let failure_outputs = read_table(object, "failureOutputs", false, prefix)?;
    let cross_build = read_cross_build(object, os, &outputs, prefix);
    let data = read_data(object, prefix)?;
    let id = Some(builder_id(&alias));
    Ok(BuilderEntry {
        builder: Builder {
            alias,
            os,
            root,
            slots,
            id,
            data,
        },
        repos,
        first,
        outputs,
        failure_outputs,
        routed,
        cross_build,
    })
}

/// A `builders` entry's `os`: `windows` or `macos` in any ASCII letter case. A reason starts with `prefix`
/// (`builders[0].`).
fn read_builder_os(object: &Map<String, Value>, prefix: &str) -> Result<BuilderOs, String> {
    match property(object, "os") {
        None => Err(format!("{prefix}os is missing")),
        Some(Value::String(os)) if os.eq_ignore_ascii_case("windows") => Ok(BuilderOs::Windows),
        Some(Value::String(os)) if os.eq_ignore_ascii_case("macos") => Ok(BuilderOs::Macos),
        Some(_) => Err(format!(r#"{prefix}os must be "windows" or "macos""#)),
    }
}

/// The `data` of `host` (the top level) or of a `builders` entry, the builder's tailnet address in dotted IPv4 form;
/// `None` when the key is missing. The unspecified address, the broadcast address and a multicast address, which no
/// connection is made to, are refused. Its reasons start with `prefix` (empty at the top level, `builders[0].` for an
/// entry).
fn read_data(object: &Map<String, Value>, prefix: &str) -> Result<Option<std::net::Ipv4Addr>, String> {
    let address = match property(object, "data") {
        None => return Ok(None),
        Some(Value::String(text)) => text.parse::<std::net::Ipv4Addr>().ok(),
        Some(_) => None,
    };
    match address {
        None => Err(format!("{prefix}data must be an IPv4 address")),
        Some(address) if address.is_unspecified() || address.is_broadcast() || address.is_multicast() => {
            Err(format!("{prefix}data must be a unicast IPv4 address"))
        }
        Some(address) => Ok(Some(address)),
    }
}

/// A `builders` entry's `crossBuild` table: each repo name's runtime identifier ([`is_runtime_identifier`]), in file
/// order; an empty table when the key is missing. Its reasons start with `prefix` (`builders[0].`) and write the repo
/// name quoted and escaped. A value that is no object, an entry whose `os` is not `macos`, a value that is no string or
/// no runtime identifier, and a repo the entry's `outputs` gives no non-empty list are each why the table cannot be
/// used; the rest of the file is read whatever it holds.
fn read_cross_build(object: &Map<String, Value>, os: BuilderOs, outputs: &RepoTable, prefix: &str) -> Result<Vec<(String, String)>, String> {
    let Some(value) = property(object, "crossBuild") else {
        return Ok(Vec::new());
    };
    let Value::Object(table) = value else {
        return Err(format!("{prefix}crossBuild must be a JSON object"));
    };
    if os != BuilderOs::Macos {
        return Err(format!("{prefix}crossBuild is a macos builder's key"));
    }
    table
        .iter()
        .map(|(repo, rid)| {
            let rid = judge_cross_build(repo, rid, outputs).map_err(|reason| format!("{prefix}crossBuild.{repo:?} {reason}"))?;
            Ok((repo.clone(), rid))
        })
        .collect()
}

/// The runtime identifier `rid` gives `repo` on an entry whose `outputs` is `outputs`, or why it cannot be used: not a
/// string, not a runtime identifier ([`is_runtime_identifier`]), or a repo the entry's `outputs` gives no non-empty
/// list.
fn judge_cross_build(repo: &str, rid: &Value, outputs: &RepoTable) -> Result<String, &'static str> {
    let Value::String(rid) = rid else {
        return Err("is not a string");
    };
    if !is_runtime_identifier(rid) {
        return Err("is not a runtime identifier");
    }
    if find(outputs, repo).is_none_or(<[Pattern]>::is_empty) {
        return Err("needs an outputs list for the repo on the same entry");
    }
    Ok(rid.clone())
}

/// Whether `rid` is a runtime identifier a cross build may be asked for, as the box's payload reader takes one: a
/// non-empty text of ASCII letters, digits, `-` and `.`, not starting with `.`.
fn is_runtime_identifier(rid: &str) -> bool {
    !rid.is_empty() && !rid.starts_with('.') && rid.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.')
}

/// A `builders` entry's `root`. A macOS builder needs one: `/`, then names separated by single `/`, none empty, `.` or
/// `..`, each of ASCII letters, digits, `.`, `_` and `-` only. A Windows builder's is `None` when missing, the default
/// root, else an absolute drive path the wire can carry as written: a letter, `:`, `\`, then names separated by single
/// `\`, each a name the builder can lay out ([`is_layout_name`]): ASCII letters, digits, `.`, `_` and `-`, neither
/// starting nor ending with `.`, and no reserved device name.
fn read_builder_root(object: &Map<String, Value>, os: BuilderOs, prefix: &str) -> Result<Option<String>, String> {
    let value = property(object, "root");
    match os {
        BuilderOs::Macos => match value {
            Some(Value::String(root)) if is_unix_root(root) => Ok(Some(root.clone())),
            _ => Err(format!("{prefix}root must be an absolute path for a macos builder")),
        },
        BuilderOs::Windows => match value {
            None => Ok(None),
            Some(Value::String(root)) if is_drive_root(root) => Ok(Some(root.clone())),
            Some(_) => Err(format!("{prefix}root must be an absolute drive path for a windows builder")),
        },
    }
}

/// Whether `root` is an absolute macOS path a builder root may be ([`read_builder_root`]): `/`, then names separated by
/// single `/`, none empty, `.` or `..`, each of ASCII letters, digits, `.`, `_` and `-` only, so no shell reads any of
/// it as more than one plain word.
#[must_use]
pub fn is_unix_root(root: &str) -> bool {
    root.strip_prefix('/')
        .is_some_and(|rest| rest.split('/').all(|name| root_name(name) && name.chars().all(is_layout_char)))
}

/// Whether `root` is an absolute drive path a Windows builder root may be ([`read_builder_root`]).
fn is_drive_root(root: &str) -> bool {
    let bytes = root.as_bytes();
    let drive = bytes.len() > 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\';
    drive && root[3..].split('\\').all(is_layout_name)
}

/// Whether `name`, one name of a builder root, is neither empty, `.` nor `..` and holds no control character.
fn root_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.chars().any(char::is_control)
}

/// A `builders` entry's id: the first 8 lower-case hex digits of the SHA-256 of `alias` in ASCII lower case.
///
/// A `hosts` entry's id is the same function over its alias, and the gate names that entry's remote slots, its claims
/// and its cache folders by it; `host` has none.
#[must_use]
pub fn builder_id(alias: &str) -> String {
    let digest = Sha256::digest(alias.to_ascii_lowercase().as_bytes());
    let mut id = String::with_capacity(8);
    id.extend(digest.iter().take(4).map(|byte| format!("{byte:02x}")));
    id
}

/// The `siblings` table: each repo name's allowed sibling names, in file order, each a folder name the builder can lay
/// out ([`is_layout_name`]); an empty table when the key is missing. A problem writes the repo name quoted and escaped,
/// so no control character in it reaches the console.
fn read_siblings(data: &Map<String, Value>) -> Result<Vec<(String, Vec<String>)>, String> {
    let Some(value) = property(data, "siblings") else {
        return Ok(Vec::new());
    };
    let Value::Object(table) = value else {
        return Err("siblings must be a JSON object".to_owned());
    };
    table
        .iter()
        .map(|(repo, list)| {
            let Value::Array(items) = list else {
                return Err(format!("siblings.{repo:?} is not an array of strings"));
            };
            let names = items
                .iter()
                .enumerate()
                .map(|(index, item)| judge_sibling(item).map_err(|reason| format!("siblings.{repo:?}[{index}] {reason}")))
                .collect::<Result<Vec<String>, String>>()?;
            Ok((repo.clone(), names))
        })
        .collect()
}

/// The sibling name `item` gives, or why it cannot be used: not a layout name ([`is_layout_name`]) or not a non-empty
/// string.
fn judge_sibling(item: &Value) -> Result<String, &'static str> {
    match item {
        Value::String(name) if is_layout_name(name) => Ok(name.clone()),
        Value::String(name) if !name.is_empty() => Err("is not a folder name the builder can lay out"),
        _ => Err("is not a non-empty string"),
    }
}

/// One `carriedFolders` entry: its text as written and each of its `/`-separated names read as a `-like` pattern
/// ([`Pattern`]), so a `*` matches any run of characters within one name and a `?` one, ignoring letter case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderGlob {
    text: String,
    names: Vec<Pattern>,
}

impl FolderGlob {
    /// The entry `text`, read once: `None` when [`is_folder_glob`] refuses it.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        if !is_folder_glob(text) {
            return None;
        }
        let names = text.split('/').map(Pattern::parse).collect::<Result<Vec<Pattern>, _>>().ok()?;
        Some(Self {
            text: text.to_owned(),
            names,
        })
    }

    /// The entry as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Whether `names`, a leading run of a path's names, is a folder this entry matches: as many names as it has, each
    /// matching its own.
    #[must_use]
    pub fn matches(&self, names: &[&str]) -> bool {
        names.len() == self.names.len() && self.names.iter().zip(names).all(|(pattern, name)| pattern.is_match(name))
    }
}

/// The `carriedFolders` table: each repo name's folder globs, in file order, each one [`is_folder_glob`] accepts, read
/// once ([`FolderGlob`]); an empty table when the key is missing. A problem writes the repo name quoted and escaped, so
/// no control character in it reaches the console.
fn read_carried_folders(data: &Map<String, Value>) -> Result<Vec<(String, Vec<FolderGlob>)>, String> {
    let Some(value) = property(data, "carriedFolders") else {
        return Ok(Vec::new());
    };
    let Value::Object(table) = value else {
        return Err("carriedFolders must be a JSON object".to_owned());
    };
    table
        .iter()
        .map(|(repo, list)| {
            let Value::Array(items) = list else {
                return Err(format!("carriedFolders.{repo:?} is not an array of strings"));
            };
            let globs = items
                .iter()
                .enumerate()
                .map(|(index, item)| judge_carried_folder(item).map_err(|reason| format!("carriedFolders.{repo:?}[{index}] {reason}")))
                .collect::<Result<Vec<FolderGlob>, String>>()?;
            Ok((repo.clone(), globs))
        })
        .collect()
}

/// The folder glob `item` gives as a [`FolderGlob`], or why it cannot be used: not a folder glob ([`is_folder_glob`])
/// or not a non-empty string.
fn judge_carried_folder(item: &Value) -> Result<FolderGlob, &'static str> {
    match item {
        Value::String(glob) if !glob.is_empty() => judge_folder(glob),
        _ => Err("is not a non-empty string"),
    }
}

/// The folder glob of the non-empty text `text`, or what is wrong with it, as [`judge_carried_folder`] says it.
pub(crate) fn judge_folder(text: &str) -> Result<FolderGlob, &'static str> {
    const NOT_A_GLOB: &str = "is not a folder glob below the worktree root: names separated by /, * and ? within a name, no . or .. name and \
                              no **";
    FolderGlob::parse(text).ok_or(NOT_A_GLOB)
}

/// Whether `glob` is a `carriedFolders` entry: a folder below the worktree root written as `/`-separated names, none
/// empty, `.` or `..`, none holding `**`, and no `\`, nor a `:`, `[`, `]`, `"`, `<`, `>` or `|`, which no path a word
/// names holds, nor the backtick a `-like` pattern escapes with; a `*` matches any run of characters within one name, a
/// `?` one character.
fn is_folder_glob(glob: &str) -> bool {
    !glob.contains(['\\', ':', '[', ']', '"', '<', '>', '|', '`'])
        && glob
            .split('/')
            .all(|name| !name.is_empty() && name != "." && name != ".." && !name.contains("**"))
}

/// A `userTools` entry: a user-level tool's folder and the commands that use it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserTool {
    /// The tool's folder, home-relative, as written: `~/` and then `/`-separated names ([`is_home_folder`]).
    pub path: String,
    /// The patterns of the commands that use the tool, matched as `repos` patterns are, in file order.
    pub commands: Vec<Pattern>,
    /// How this PC's copy is read and shipped: a git folder, or an installed one of a layout the entry's `installed`
    /// names.
    pub kind: UserToolKind,
}

/// How a user tool's folder on this PC is read: its tracked files, or the files of an installed layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserToolKind {
    /// A git folder: its tracked files, as `git ls-files` lists them.
    Git,
    /// An installed, non-git folder of a layout built into the gate.
    Installed(InstalledLayout),
}

/// A layout built into the gate that an `installed` user tool names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstalledLayout {
    /// godot-mcp's install: the launcher `godot-mcp.exe`, `VERSION`, `current` and the version folder `current` names
    /// under `versions`; written in `userTools` as `godot-mcp`.
    GodotMcp,
}

impl InstalledLayout {
    /// The layout `name` writes in an `installed` value, compared exactly; `None` for any other.
    #[must_use]
    pub fn named(name: &str) -> Option<InstalledLayout> {
        (name == InstalledLayout::GodotMcp.name()).then_some(InstalledLayout::GodotMcp)
    }

    /// The name an `installed` value writes for the layout.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            InstalledLayout::GodotMcp => "godot-mcp",
        }
    }
}

/// The `userTools` table: each repo name's tools, in file order, read once ([`UserTool`]); an empty table when the key
/// is missing. A problem writes the repo name quoted and escaped, so no control character in it reaches the console;
/// two paths where one holds the other make the table unusable ([`nested_tools`]).
fn read_user_tools(data: &Map<String, Value>) -> Result<Vec<(String, Vec<UserTool>)>, String> {
    let Some(value) = property(data, "userTools") else {
        return Ok(Vec::new());
    };
    let Value::Object(table) = value else {
        return Err("userTools must be a JSON object".to_owned());
    };
    let table = table
        .iter()
        .map(|(repo, list)| {
            let Value::Array(items) = list else {
                return Err(format!("userTools.{repo:?} is not an array"));
            };
            let tools = items
                .iter()
                .enumerate()
                .map(|(index, item)| read_user_tool(repo, index, item))
                .collect::<Result<Vec<UserTool>, String>>()?;
            Ok((repo.clone(), tools))
        })
        .collect::<Result<Vec<(String, Vec<UserTool>)>, String>>()?;
    nested_tools(&table).map_or(Ok(table), Err)
}

/// The problem with `table` when two of its paths, across every repo's entries, name folders one of which holds the
/// other, or the same folder written in another letter case: compared by their `/`-separated names, ignoring case. The
/// same path written the same way twice, in one repo or two, is one tool and no problem, unless the two entries give it
/// different kinds ([`pair_problem`]).
fn nested_tools(table: &[(String, Vec<UserTool>)]) -> Option<String> {
    let entries: Vec<(&str, usize, &UserTool)> = table
        .iter()
        .flat_map(|(repo, tools)| tools.iter().enumerate().map(move |(index, tool)| (repo.as_str(), index, tool)))
        .collect();
    entries
        .iter()
        .enumerate()
        .find_map(|(at, one)| entries.iter().skip(at + 1).find_map(|two| pair_problem(*one, *two)))
}

/// The problem with the `userTools` entries `one` and `two`, each its repo, its index and the tool: one path holds the
/// other ([`nests`]), or both write the same path with different kinds; `None` when neither holds.
fn pair_problem(one: (&str, usize, &UserTool), two: (&str, usize, &UserTool)) -> Option<String> {
    let ((repo, index, tool), (other_repo, other_index, other_tool)) = (one, two);
    let (path, other) = (&tool.path, &other_tool.path);
    let nested = path != other && nests(path, other);
    let mixed = path == other && tool.kind != other_tool.kind;
    if !nested && !mixed {
        return None;
    }
    let one = format!("userTools.{repo:?}[{index}].path {path:?}");
    let two = format!("userTools.{other_repo:?}[{other_index}].path {other:?}");
    if nested {
        return Some(format!("{one} holds or is held by {two}"));
    }
    Some(format!(
        "{one} is {} folder and {two} {} one",
        kind_text(tool.kind),
        kind_text(other_tool.kind)
    ))
}

/// How a refusal names the kind `kind`: `a git`, or `an installed` and the layout's name quoted.
fn kind_text(kind: UserToolKind) -> String {
    match kind {
        UserToolKind::Git => "a git".to_owned(),
        UserToolKind::Installed(layout) => format!("an installed {:?}", layout.name()),
    }
}

/// Whether the folder `one` names holds the one `other` names, or `other` holds `one`, or both name the same: one's
/// `/`-separated names start the other's, ignoring case.
fn nests(one: &str, other: &str) -> bool {
    one.split('/').zip(other.split('/')).all(|(name, other_name)| {
        name.chars()
            .flat_map(char::to_lowercase)
            .eq(other_name.chars().flat_map(char::to_lowercase))
    })
}

/// The `userTools` entry `item`, at `index` of `repo`'s list: an object of exactly a string `path`, a `commands` array
/// and, optionally, an `installed` naming a layout ([`InstalledLayout::named`]), keys in any letter case, or what is
/// wrong with it. With no `installed` the tool is a git folder.
fn read_user_tool(repo: &str, index: usize, item: &Value) -> Result<UserTool, String> {
    let installed = item.as_object().and_then(|entry| property(entry, "installed"));
    let keys = 2 + usize::from(installed.is_some());
    let entry = item.as_object().filter(|entry| entry.len() == keys);
    let fields = entry.and_then(|entry| Some((property(entry, "path")?.as_str()?, property(entry, "commands")?)));
    let Some((path, commands)) = fields else {
        return Err(format!("userTools.{repo:?}[{index}] is not an object with a path and commands"));
    };
    let kind = match installed {
        None => UserToolKind::Git,
        Some(value) => value
            .as_str()
            .and_then(InstalledLayout::named)
            .map(UserToolKind::Installed)
            .ok_or_else(|| format!(r#"userTools.{repo:?}[{index}].installed names no layout gate knows ("godot-mcp"): {value}"#))?,
    };
    if !is_home_folder(path) {
        return Err(format!(
            "userTools.{repo:?}[{index}].path is not a home-relative folder (~/...): {path:?}"
        ));
    }
    let items = commands.as_array().filter(|items| !items.is_empty());
    let Some(items) = items else {
        return Err(format!("userTools.{repo:?}[{index}].commands is not a non-empty array"));
    };
    let commands = items
        .iter()
        .enumerate()
        .map(|(at, item)| read_pattern("commands", item).map_err(|why| format!("userTools.{repo:?}[{index}].commands[{at}] {why}")))
        .collect::<Result<Vec<Pattern>, String>>()?;
    Ok(UserTool {
        path: path.to_owned(),
        commands,
        kind,
    })
}

/// Whether `path` is a `userTools` path: `~/` and then `/`-separated names, none empty, `.` or `..`, and no `\`, `:`
/// or control character below U+0020 anywhere. The builder checks a path with it before it reads below its home folder.
#[must_use]
pub fn is_home_folder(path: &str) -> bool {
    !path.contains(['\\', ':'])
        && !path.chars().any(|character| character < ' ')
        && path
            .strip_prefix("~/")
            .is_some_and(|rest| rest.split('/').all(|name| !name.is_empty() && name != "." && name != ".."))
}

/// The `warmup` list: the repo names whose warm-up may run, in file order; none when the key is missing.
fn read_warmup_consent(data: &Map<String, Value>) -> Result<Vec<String>, String> {
    let Some(value) = property(data, "warmup") else {
        return Ok(Vec::new());
    };
    let Value::Array(items) = value else {
        return Err("warmup must be an array of repo names".to_owned());
    };
    items
        .iter()
        .enumerate()
        .map(|(index, item)| match item {
            Value::String(name) if !name.is_empty() => Ok(name.clone()),
            _ => Err(format!("warmup[{index}] is not a non-empty string")),
        })
        .collect()
}

/// The `hooks` list: the repo names whose gates started inside a git hook may route, in file order; none when the key
/// is missing.
fn read_hooks_consent(data: &Map<String, Value>) -> Result<Vec<String>, String> {
    read_names(data, "hooks")
}

/// The `commits` list: the repo names whose commits' pre-commit hook stage may route, in file order; none when the key
/// is missing.
fn read_commits_consent(data: &Map<String, Value>) -> Result<Vec<String>, String> {
    read_names(data, "commits")
}

/// The `ssh` path: the ssh every gate ssh call runs; none when the key is missing. A value that is no string, or no
/// absolute path to a file named `ssh.exe` in any letter case, is why it cannot be used: no `ssh.cmd` or `ssh.bat` shim
/// runs in its place, as none does along `PATH`.
fn read_ssh(data: &Map<String, Value>) -> Result<Option<PathBuf>, String> {
    let Some(value) = property(data, "ssh") else {
        return Ok(None);
    };
    let Value::String(text) = value else {
        return Err("ssh must be a string".to_owned());
    };
    let path = PathBuf::from(text);
    let named_ssh_exe = path.file_name().is_some_and(|name| name.eq_ignore_ascii_case("ssh.exe"));
    if !path.is_absolute() || !named_ssh_exe {
        return Err("ssh must be an absolute path to ssh.exe".to_owned());
    }
    Ok(Some(path))
}

/// The list of repo names at `key`, in file order; none when the key is missing. A value that is no array, or an entry
/// that is no non-empty string, is why the list cannot be used.
fn read_names(data: &Map<String, Value>, key: &str) -> Result<Vec<String>, String> {
    let Some(value) = property(data, key) else {
        return Ok(Vec::new());
    };
    let Value::Array(items) = value else {
        return Err(format!("{key} must be an array of repo names"));
    };
    items
        .iter()
        .enumerate()
        .map(|(index, item)| match item {
            Value::String(name) if !name.is_empty() => Ok(name.clone()),
            _ => Err(format!("{key}[{index}] is not a non-empty string")),
        })
        .collect()
}

/// The `declarations` table: each repo name's declarations folder, in file order, a non-empty string kept as written;
/// an empty table when the key is missing. A problem writes the repo name quoted and escaped, so no control character
/// in it reaches the console.
fn read_declarations(data: &Map<String, Value>) -> Result<Vec<(String, String)>, String> {
    let Some(value) = property(data, "declarations") else {
        return Ok(Vec::new());
    };
    let Value::Object(table) = value else {
        return Err("declarations must be a JSON object".to_owned());
    };
    table
        .iter()
        .map(|(repo, folder)| match folder {
            Value::String(folder) if !folder.is_empty() => Ok((repo.clone(), folder.clone())),
            _ => Err(format!("declarations.{repo:?} is not a non-empty string")),
        })
        .collect()
}

/// The `desktop`, `desktopSession`, `critical`, `noOutputs` or `onlyReports` table, `key`: each repo name's patterns, in file
/// order, each as `judge` reads it; an empty table when the key is missing. A problem writes the repo name quoted and escaped, so no
/// control character in it reaches the console.
fn read_item_table<T>(data: &Map<String, Value>, key: &str, judge: fn(&Value) -> Result<T, &'static str>) -> Result<Vec<(String, Vec<T>)>, String> {
    let Some(value) = property(data, key) else {
        return Ok(Vec::new());
    };
    let Value::Object(table) = value else {
        return Err(format!("{key} must be a JSON object"));
    };
    table
        .iter()
        .map(|(repo, list)| {
            let Value::Array(items) = list else {
                return Err(format!("{key}.{repo:?} is not an array of strings"));
            };
            let patterns = items
                .iter()
                .enumerate()
                .map(|(index, item)| judge(item).map_err(|reason| format!("{key}.{repo:?}[{index}] {reason}")))
                .collect::<Result<Vec<T>, String>>()?;
            Ok((repo.clone(), patterns))
        })
        .collect()
}

/// The desktop or desktopSession pattern `item` gives, or why it cannot be used: not a non-empty string.
fn judge_consent_pattern(item: &Value) -> Result<String, &'static str> {
    match item {
        Value::String(pattern) if !pattern.is_empty() => Ok(pattern.clone()),
        _ => Err("is not a non-empty string"),
    }
}

/// The `critical`, `noOutputs` or `onlyReports` pattern `item` gives, or why it cannot be used, judged as a `repos` pattern
/// is ([`read_pattern`]).
fn judge_command_pattern(item: &Value) -> Result<Pattern, &'static str> {
    read_pattern("noOutputs", item)
}

/// What makes a soft problem the same problem across an edit: its table (a `builders` entry's `crossBuild` carries the
/// entry's `builders[n].` prefix), its repo when the problem names one, the offending JSON value and the reason, with no
/// list index.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct SoftProblemKey {
    table: String,
    repo: Option<String>,
    value: String,
    reason: String,
}

/// A problem of a soft table an edit can change: its [`SoftProblemKey`] and the text the table's reader reports, list
/// index included.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SoftProblem {
    /// What the problem is, without the list index.
    pub(crate) key: SoftProblemKey,
    /// The text the reader reports.
    pub(crate) message: String,
}

impl SoftProblem {
    fn table(table: &str, value: &Value, reason: &str) -> Self {
        Self {
            key: SoftProblemKey {
                table: table.to_owned(),
                repo: None,
                value: value.to_string(),
                reason: reason.to_owned(),
            },
            message: format!("{table} {reason}"),
        }
    }

    fn repo(table: &str, repo: &str, value: &Value, reason: &str) -> Self {
        Self {
            key: SoftProblemKey {
                table: table.to_owned(),
                repo: Some(repo.to_owned()),
                value: value.to_string(),
                reason: reason.to_owned(),
            },
            message: format!("{table}.{repo:?} {reason}"),
        }
    }

    fn item(table: &str, repo: &str, value: &Value, reason: &str, index: usize) -> Self {
        Self {
            key: SoftProblemKey {
                table: table.to_owned(),
                repo: Some(repo.to_owned()),
                value: value.to_string(),
                reason: reason.to_owned(),
            },
            message: format!("{table}.{repo:?}[{index}] {reason}"),
        }
    }
}

/// Every problem of the soft tables an edit can change: `siblings`, `carriedFolders`, `desktop`, `desktopSession`,
/// `critical`, `noOutputs`, `onlyReports`, `repoRouting` and each `builders` entry's `crossBuild`, in that order.
pub(crate) fn soft_table_problems(file: &Value) -> Vec<SoftProblem> {
    let Some(data) = file.as_object() else {
        return Vec::new();
    };
    let mut problems = Vec::new();
    collect_item_table(data, "siblings", judge_sibling, &mut problems);
    collect_item_table(data, "carriedFolders", judge_carried_folder, &mut problems);
    collect_item_table(data, "desktop", judge_consent_pattern, &mut problems);
    collect_item_table(data, "desktopSession", judge_consent_pattern, &mut problems);
    collect_item_table(data, "critical", judge_command_pattern, &mut problems);
    collect_item_table(data, "noOutputs", judge_command_pattern, &mut problems);
    collect_item_table(data, "onlyReports", judge_command_pattern, &mut problems);
    collect_item_table(data, "repoRouting", judge_kind, &mut problems);
    collect_cross_build(data, &mut problems);
    problems
}

/// Collects every problem of the `key` table in `data`, whose repo lists are judged item by item by `judge`: a value
/// that is not a table, a repo whose value is not an array, and each item `judge` refuses.
fn collect_item_table<T>(data: &Map<String, Value>, key: &str, judge: fn(&Value) -> Result<T, &'static str>, problems: &mut Vec<SoftProblem>) {
    let Some(value) = property(data, key) else {
        return;
    };
    let Value::Object(table) = value else {
        problems.push(SoftProblem::table(key, value, "must be a JSON object"));
        return;
    };
    for (repo, list) in table {
        let Value::Array(items) = list else {
            problems.push(SoftProblem::repo(key, repo, list, "is not an array of strings"));
            continue;
        };
        for (index, item) in items.iter().enumerate() {
            if let Err(reason) = judge(item) {
                problems.push(SoftProblem::item(key, repo, item, reason, index));
            }
        }
    }
}

/// Collects every problem of each `builders` entry's `crossBuild` table in `data`.
fn collect_cross_build(data: &Map<String, Value>, problems: &mut Vec<SoftProblem>) {
    let Some(entries) = property(data, "builders").and_then(Value::as_array) else {
        return;
    };
    for (index, entry) in entries.iter().enumerate() {
        if let Some(object) = entry.as_object() {
            collect_entry_cross_build(object, &format!("builders[{index}]."), problems);
        }
    }
}

/// Collects the problems of one `builders` entry's `crossBuild` table, its reasons starting with `prefix`
/// (`builders[0].`).
fn collect_entry_cross_build(object: &Map<String, Value>, prefix: &str, problems: &mut Vec<SoftProblem>) {
    let table = format!("{prefix}crossBuild");
    let Some(cross_build) = usable_cross_build(object, &table, prefix, problems) else {
        return;
    };
    let Ok(outputs) = read_table(object, "outputs", false, prefix) else {
        return;
    };
    for (repo, rid) in cross_build {
        if let Err(reason) = judge_cross_build(repo, rid, &outputs) {
            problems.push(SoftProblem::repo(&table, repo, rid, reason));
        }
    }
}

/// The `crossBuild` object of a `builders` entry, or `None` when the key is missing or its table cannot be used; a
/// table that cannot be used pushes its problem to `problems`.
fn usable_cross_build<'a>(
    object: &'a Map<String, Value>,
    table: &str,
    prefix: &str,
    problems: &mut Vec<SoftProblem>,
) -> Option<&'a Map<String, Value>> {
    let value = property(object, "crossBuild")?;
    let Value::Object(cross_build) = value else {
        problems.push(SoftProblem::table(table, value, "must be a JSON object"));
        return None;
    };
    if read_builder_os(object, prefix).ok()? != BuilderOs::Macos {
        problems.push(SoftProblem::table(table, value, "is a macos builder's key"));
        return None;
    }
    Some(cross_build)
}

/// The pattern list of the repo `name` in the table `key`, a reason starting with `prefix` ([`read_table`]).
fn read_list(prefix: &str, key: &str, name: &str, list: &Value) -> Result<Vec<Pattern>, String> {
    let Value::Array(items) = list else {
        return Err(format!("{prefix}{key}.{name} is not an array of strings"));
    };
    let mut patterns = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        patterns.push(read_pattern(key, item).map_err(|problem| format!("{prefix}{key}.{name}[{index}] {problem}"))?);
    }
    Ok(patterns)
}

/// One item of a pattern list, or what is wrong with it: not a non-empty string, not a valid wildcard pattern, or, as
/// an output or input glob, holding `[` or `]`, which `-like` reads as a set and the glob matcher as the character
/// itself.
fn read_pattern(key: &str, item: &Value) -> Result<Pattern, &'static str> {
    let Some(text) = item.as_str().filter(|text| !text.is_empty()) else {
        return Err("is not a non-empty string");
    };
    judge_glob(key, text)
}

/// The pattern of the non-empty text `text` of the list `key`, or what is wrong with it, as [`read_pattern`] says it.
pub(crate) fn judge_glob(key: &str, text: &str) -> Result<Pattern, &'static str> {
    let pattern = Pattern::parse(text).map_err(|_| "is not a valid wildcard pattern")?;
    if text.contains(['[', ']']) {
        match key {
            "outputs" | "failureOutputs" => return Err("is not a valid output glob: '[' and ']' are not allowed"),
            "inputs" => return Err("is not a valid input glob: '[' and ']' are not allowed"),
            _ => {}
        }
    }
    Ok(pattern)
}
