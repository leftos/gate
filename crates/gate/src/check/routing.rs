//! What `gate check` says of the repo's own routing declaration, `.gate/routing.toml`, on this PC: for each kind of setting
//! it may hold, whether a run uses it in place of the one `remote.json` has for the repo, by routing's rule
//! ([`gate_router::routing_file`]).

use std::fmt;
use std::path::Path;

use gate_router::escaped;
use gate_router::routing_file::{Kinds, ListKind, PerKind, ROUTING_NAME, read_lists, reads_whole};

use crate::check::local::Declarations;
use crate::check::report::{Checked, Item, Kind, Problem, ROUTING};

/// The routing declaration as the check found it, with what this PC's routing file says of the repo's lists.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Routing {
    /// The kinds `repoRouting` lets the repo's file declare, or why it cannot be used, which consents to nothing.
    consent: Result<Kinds, String>,
    /// How many entries the routing file lists for the repo in each of its top-level lists; for `sendBuild`, a list of
    /// repos, how many of it name the repo, one at most.
    listed: PerKind<usize>,
    file: File,
}

/// The routing declaration's file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum File {
    Absent,
    /// It reads, and declares this of each kind; `None` for a key it does not have.
    Declares(PerKind<Option<Amount>>),
    /// It has a problem; `unreadable` when it cannot be read whole.
    Problem {
        unreadable: bool,
    },
}

/// What a routing declaration declares under one key, as the items say it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Amount {
    /// A list of this many entries.
    Entries(usize),
    /// A yes or no.
    Answer(bool),
}

impl fmt::Display for Amount {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Amount::Entries(count) => count.fmt(formatter),
            Amount::Answer(answer) => answer.fmt(formatter),
        }
    }
}

impl Routing {
    /// Whether the file is there but cannot be read whole.
    pub(super) fn unreadable(&self) -> bool {
        self.file == File::Problem { unreadable: true }
    }
}

/// The routing declaration of the worktree `root`, read through `declarations` ([`Declarations::read`]), consent or not;
/// its problem is added to `problems`.
pub(super) fn read(root: &Path, declarations: &mut Declarations, problems: &mut Vec<Problem>) -> Routing {
    let file = read_file(root, declarations).unwrap_or_else(|(text, unreadable)| {
        problems.push(Problem { file: ROUTING, text });
        File::Problem { unreadable }
    });
    let (repo, config) = (&declarations.repo, declarations.config.as_ref());
    Routing {
        consent: config.map_or(Ok(Kinds::default()), |config| config.repo_kinds(repo).map_err(str::to_owned)),
        listed: config.map_or_else(PerKind::default, |config| PerKind {
            inputs: config.inputs(repo).len(),
            outputs: config.own_outputs(repo).map_or(0, |globs| globs.len()),
            failure_outputs: config.failure_outputs(repo).len(),
            no_outputs: config.no_outputs(repo).map_or(0, <[_]>::len),
            carried_folders: config.carried_folders(repo).map_or(0, <[_]>::len),
            send_build: usize::from(config.send_build_allowed(repo) == Ok(true)),
        }),
        file,
    }
}

/// The file, there or not; else its problem and whether it cannot be read whole.
fn read_file(root: &Path, declarations: &mut Declarations) -> Result<File, (String, bool)> {
    let Some(bytes) = declarations.read(root, ROUTING_NAME, ROUTING).map_err(|why| (why, true))? else {
        return Ok(File::Absent);
    };
    match read_lists(&bytes) {
        Ok(lists) => Ok(File::Declares(PerKind {
            inputs: lists.inputs.map(|globs| Amount::Entries(globs.len())),
            outputs: lists.outputs.map(|globs| Amount::Entries(globs.len())),
            failure_outputs: lists.failure_outputs.map(|globs| Amount::Entries(globs.len())),
            no_outputs: lists.rules.no_outputs.map(|patterns| Amount::Entries(patterns.len())),
            carried_folders: lists.rules.carried_folders.map(|folders| Amount::Entries(folders.len())),
            send_build: lists.rules.send_build.map(Amount::Answer),
        })),
        Err(problem) => Err((problem, !reads_whole(&bytes))),
    }
}

/// The items of `checked`'s routing declaration, none for a builder: why the consent cannot be used, then whose value of
/// each kind a run uses.
pub(super) fn items(checked: &Checked) -> Vec<Item> {
    let Some(routing) = &checked.routing else {
        return Vec::new();
    };
    let consent = routing.consent.as_ref().err();
    let consent = consent.map(|problem| Item::new(format!("remote.json: {}", escaped(problem)), Kind::Missing));
    let file = file_items(routing, &checked.named(ROUTING), &escaped(&checked.repo));
    consent.into_iter().chain(file).collect()
}

/// The items of the file the lines name `file`, of the repo they name `repo`: none when there is no file, one for a file
/// with a problem, which is of no one kind, else one for each kind with something to say.
fn file_items(routing: &Routing, file: &str, repo: &str) -> Vec<Item> {
    let consent = routing.consent.as_ref().copied().unwrap_or_default();
    let declared = match routing.file {
        File::Absent => return Vec::new(),
        File::Problem { .. } => return vec![problem_item(consent, file, repo)],
        File::Declares(declared) => declared,
    };
    let said = |kind: ListKind| {
        let (name, amount) = (kind.name(), *declared.get(kind));
        let (text, state) = if *consent.get(kind) {
            consented_text(amount, *routing.listed.get(kind), file)
        } else if consent.any() {
            let why = format!("remote.json's repoRouting does not name {name} for {repo}");
            (format!("{file} declares {}, not used: {why}", amount?), Kind::Unchecked)
        } else {
            // A file nothing consents to is said once at least, whatever it declares.
            if amount.is_none() && kind != ListKind::Inputs {
                return None;
            }
            (unnamed_text(file, repo), Kind::Unchecked)
        };
        Some(Item::new(format!("{name}: {text}"), state))
    };
    ListKind::ALL.into_iter().filter_map(said).collect()
}

/// What is said of a kind `remote.json` lets the file declare, which declares `amount`, `None` without the key, while
/// `remote.json` lists `listed`.
fn consented_text(amount: Option<Amount>, listed: usize, file: &str) -> (String, Kind) {
    match (amount, listed) {
        (None, _) => (format!("{file} declares none, so remote.json's list is used"), Kind::Unchecked),
        (Some(amount), 0) => (format!("{file} declares {amount}"), Kind::Ok),
        (Some(Amount::Answer(answer)), _) => (format!("{file} declares {answer}, so remote.json's list is not used"), Kind::Ok),
        (Some(amount), listed) => (format!("{file} declares {amount}, so remote.json's {listed} are not used"), Kind::Ok),
    }
}

/// The one item of a file with a problem, under the first kind `consent` names: every run of `repo` stays here, or the file
/// is not used when it names none.
fn problem_item(consent: Kinds, file: &str, repo: &str) -> Item {
    match ListKind::ALL.into_iter().find(|kind| *consent.get(*kind)) {
        Some(kind) => Item::new(
            format!("{}: {file} has a problem, so every run of {repo} stays here", kind.name()),
            Kind::Missing,
        ),
        None => Item::new(format!("{}: {}", ListKind::Inputs.name(), unnamed_text(file, repo)), Kind::Unchecked),
    }
}

/// What is said of a file whose repo `remote.json` lets declare nothing.
fn unnamed_text(file: &str, repo: &str) -> String {
    format!("{file} is not used: remote.json's repoRouting does not name {repo}")
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot write its files must fail loudly")]
mod tests {
    use std::fs;
    use std::path::Path;

    use gate_router::Config;
    use gate_router::routing_file::{Kinds, ListKind, PerKind};

    use super::{Amount, File, Routing, file_items, read};
    use crate::check::local::Declarations;
    use crate::check::report::{Kind, Problem};

    const FILE: &str = ".gate/routing.toml";

    /// The consent to the kinds `named`.
    fn to(named: &[ListKind]) -> Kinds {
        let mut kinds = Kinds::default();
        for kind in named {
            *kinds.get_mut(*kind) = true;
        }
        kinds
    }

    /// The consent to the input globs alone.
    fn to_inputs() -> Kinds {
        to(&[ListKind::Inputs])
    }

    /// A file that declares `inputs` globs, and no other list.
    fn declares(inputs: Option<usize>) -> File {
        File::Declares(PerKind {
            inputs: inputs.map(Amount::Entries),
            ..PerKind::default()
        })
    }

    /// The items' texts and kinds of a `file` under `consent`, `remote.json` listing `listed` entries of every kind.
    fn said(file: File, consent: Result<Kinds, String>, listed: usize) -> Vec<(String, Kind)> {
        let listed = PerKind {
            inputs: listed,
            outputs: listed,
            failure_outputs: listed,
            no_outputs: listed,
            carried_folders: listed,
            send_build: listed,
        };
        let items = file_items(&Routing { consent, listed, file }, FILE, "app");
        items.into_iter().map(|item| (item.text, item.kind)).collect()
    }

    /// One item of `text` and `kind`.
    fn one(text: &str, kind: Kind) -> Vec<(String, Kind)> {
        vec![(text.to_owned(), kind)]
    }

    /// The consents that let no file act: none given, and one that cannot be used.
    fn no_consents() -> [Result<Kinds, String>; 2] {
        [Ok(to(&[])), Err("repoRouting must be a JSON object".to_owned())]
    }

    fn not_used() -> Vec<(String, Kind)> {
        one(
            "inputs: .gate/routing.toml is not used: remote.json's repoRouting does not name app",
            Kind::Unchecked,
        )
    }

    #[test]
    fn no_file_has_no_item() {
        for consent in [Ok(to(&ListKind::ALL)), Ok(to_inputs()), Ok(to(&[]))] {
            assert_eq!(said(File::Absent, consent, 2), []);
        }
    }

    #[test]
    fn a_consented_list_is_said_alone_when_remote_json_has_none() {
        let expected = |count: usize| one(&format!("inputs: .gate/routing.toml declares {count}"), Kind::Ok);
        assert_eq!(said(declares(Some(3)), Ok(to_inputs()), 0), expected(3));
        assert_eq!(said(declares(Some(0)), Ok(to_inputs()), 0), expected(0));
    }

    #[test]
    fn a_consented_list_says_the_remote_json_globs_it_replaces() {
        let text = "inputs: .gate/routing.toml declares 3, so remote.json's 2 are not used";
        assert_eq!(said(declares(Some(3)), Ok(to_inputs()), 2), one(text, Kind::Ok));
    }

    #[test]
    fn a_consented_file_without_the_key_leaves_remote_json_s_list() {
        let text = "inputs: .gate/routing.toml declares none, so remote.json's list is used";
        for listed in [0, 2] {
            assert_eq!(said(declares(None), Ok(to_inputs()), listed), one(text, Kind::Unchecked));
        }
    }

    #[test]
    fn a_file_that_reads_is_not_used_without_the_consent() {
        for consent in no_consents() {
            assert_eq!(said(declares(Some(3)), consent.clone(), 2), not_used());
            assert_eq!(said(declares(None), consent, 2), not_used());
        }
    }

    #[test]
    fn a_consented_file_with_a_problem_keeps_every_run_here() {
        let text = "inputs: .gate/routing.toml has a problem, so every run of app stays here";
        for unreadable in [false, true] {
            assert_eq!(said(File::Problem { unreadable }, Ok(to_inputs()), 2), one(text, Kind::Missing));
            assert_eq!(said(File::Problem { unreadable }, Ok(to(&ListKind::ALL)), 2), one(text, Kind::Missing));
        }
        let outputs = said(
            File::Problem { unreadable: false },
            Ok(to(&[ListKind::FailureOutputs, ListKind::Outputs])),
            2,
        );
        let text = "outputs: .gate/routing.toml has a problem, so every run of app stays here";
        assert_eq!(outputs, one(text, Kind::Missing), "one item, of the first kind consented");
    }

    #[test]
    fn a_file_with_a_problem_is_not_used_without_the_consent() {
        for consent in no_consents() {
            for unreadable in [false, true] {
                assert_eq!(said(File::Problem { unreadable }, consent.clone(), 2), not_used());
            }
        }
    }

    #[test]
    fn each_kind_declared_or_consented_has_an_item_of_its_own() {
        let declared = || {
            File::Declares(PerKind {
                inputs: Some(Amount::Entries(1)),
                outputs: Some(Amount::Entries(0)),
                ..PerKind::default()
            })
        };
        let lists = [ListKind::Inputs, ListKind::Outputs, ListKind::FailureOutputs];
        assert_eq!(
            said(declared(), Ok(to(&lists)), 2),
            [
                (
                    "inputs: .gate/routing.toml declares 1, so remote.json's 2 are not used".to_owned(),
                    Kind::Ok
                ),
                (
                    "outputs: .gate/routing.toml declares 0, so remote.json's 2 are not used".to_owned(),
                    Kind::Ok
                ),
                (
                    "failureOutputs: .gate/routing.toml declares none, so remote.json's list is used".to_owned(),
                    Kind::Unchecked
                ),
            ]
        );
        for consent in no_consents() {
            let outputs = "outputs: .gate/routing.toml is not used: remote.json's repoRouting does not name app";
            assert_eq!(said(declared(), consent, 2), [not_used(), one(outputs, Kind::Unchecked)].concat());
        }
    }

    #[test]
    fn a_declared_kind_the_entry_does_not_name_is_said_not_used() {
        let all = File::Declares(PerKind {
            inputs: Some(Amount::Entries(3)),
            outputs: Some(Amount::Entries(2)),
            failure_outputs: Some(Amount::Entries(0)),
            ..PerKind::default()
        });
        let text = |kind: &str, count: usize| {
            let text = format!("{kind}: .gate/routing.toml declares {count}, not used: remote.json's repoRouting does not name {kind} for app");
            (text, Kind::Unchecked)
        };
        let used = ("outputs: .gate/routing.toml declares 2".to_owned(), Kind::Ok);
        assert_eq!(
            said(all, Ok(to(&[ListKind::Outputs])), 0),
            [text("inputs", 3), used.clone(), text("failureOutputs", 0)]
        );
        let outputs_alone = File::Declares(PerKind {
            outputs: Some(Amount::Entries(2)),
            ..PerKind::default()
        });
        assert_eq!(
            said(outputs_alone, Ok(to(&[ListKind::Outputs])), 0),
            [used],
            "a kind neither names has no item"
        );
    }

    #[test]
    fn each_rule_has_an_item_by_what_is_declared_consented_and_listed() {
        let rules = [ListKind::NoOutputs, ListKind::CarriedFolders, ListKind::SendBuild];
        let declared = File::Declares(PerKind {
            no_outputs: Some(Amount::Entries(3)),
            carried_folders: Some(Amount::Entries(0)),
            send_build: Some(Amount::Answer(false)),
            ..PerKind::default()
        });
        let item = |text: &str, kind: Kind| (text.to_owned(), kind);
        assert_eq!(
            said(declared, Ok(to(&rules)), 1),
            [
                item("noOutputs: .gate/routing.toml declares 3, so remote.json's 1 are not used", Kind::Ok),
                item("carriedFolders: .gate/routing.toml declares 0, so remote.json's 1 are not used", Kind::Ok),
                item(
                    "sendBuild: .gate/routing.toml declares false, so remote.json's list is not used",
                    Kind::Ok
                ),
            ]
        );
        assert_eq!(
            said(declared, Ok(to(&[ListKind::SendBuild])), 0),
            [
                item(
                    "noOutputs: .gate/routing.toml declares 3, not used: remote.json's repoRouting does not name noOutputs for app",
                    Kind::Unchecked
                ),
                item(
                    "carriedFolders: .gate/routing.toml declares 0, not used: remote.json's repoRouting does not name carriedFolders for app",
                    Kind::Unchecked
                ),
                item("sendBuild: .gate/routing.toml declares false", Kind::Ok),
            ]
        );
        assert_eq!(
            said(declares(None), Ok(to(&[ListKind::SendBuild])), 1),
            one(
                "sendBuild: .gate/routing.toml declares none, so remote.json's list is used",
                Kind::Unchecked
            )
        );
        let problem = said(File::Problem { unreadable: false }, Ok(to(&rules)), 1);
        let text = "noOutputs: .gate/routing.toml has a problem, so every run of app stays here";
        assert_eq!(problem, one(text, Kind::Missing));
    }

    /// What the file `text` in `root` is read as under a routing file listing two input globs, one output glob and three
    /// failure output globs of `app`, and for it one pattern in `noOutputs`, two folders and `sendBuild`, with the
    /// `repoRouting` value `consent`, and its problems.
    fn read_as(root: &Path, text: &str, consent: &str) -> (Routing, Vec<Problem>) {
        fs::write(root.join(".gate").join("routing.toml"), text).expect("the routing declaration can be written");
        let config = format!(
            r#"{{"host": "builder-1", "repos": {{"app": ["*"]}}, "inputs": {{"app": ["a/**", "b"]}}, "outputs": {{"app": ["o/**"]}},
                "failureOutputs": {{"app": ["f", "g", "h"]}}, "noOutputs": {{"app": ["x"]}}, "carriedFolders": {{"app": ["a", "b"]}},
                "sendBuild": ["app"], "repoRouting": {consent}}}"#
        );
        let config = Config::parse(&config).expect("the routing file is usable");
        let mut problems = Vec::new();
        let routing = read(root, &mut Declarations::new("app", Some(config)), &mut problems);
        (routing, problems)
    }

    #[test]
    fn the_file_is_read_whole_with_a_bad_key_and_not_when_it_is_no_toml() {
        let root = crate::test_support::temp_dir().join(format!("gate-check-routing-{}", std::process::id()));
        fs::create_dir_all(root.join(".gate")).expect("the .gate folder can be made");
        let rules = "noOutputs = ['y', 'z']\ncarriedFolders = []\nsendBuild = true\n";
        let (good, none) = read_as(&root, &format!("inputs = ['c/**']\noutputs = []\n{rules}"), r#"{"app": ["inputs"]}"#);
        let (bad_key, one) = read_as(&root, "patterns = []\n", "3");
        let (broken, another) = read_as(&root, "inputs = [\n", "{}");
        fs::remove_dir_all(&root).expect("the test folder can be removed");

        let listed = PerKind {
            inputs: 2,
            outputs: 1,
            failure_outputs: 3,
            no_outputs: 1,
            carried_folders: 2,
            send_build: 1,
        };
        let expected = |consent: Result<Kinds, String>, file: File| Routing { consent, listed, file };
        let declared = File::Declares(PerKind {
            inputs: Some(Amount::Entries(1)),
            outputs: Some(Amount::Entries(0)),
            failure_outputs: None,
            no_outputs: Some(Amount::Entries(2)),
            carried_folders: Some(Amount::Entries(0)),
            send_build: Some(Amount::Answer(true)),
        });
        assert_eq!(good, expected(Ok(to_inputs()), declared));
        assert!(!good.unreadable() && none.is_empty());
        let refused = Err("repoRouting must be a JSON object".to_owned());
        assert_eq!(bad_key, expected(refused, File::Problem { unreadable: false }));
        assert_eq!(broken, expected(Ok(to(&[])), File::Problem { unreadable: true }));
        assert!(broken.unreadable() && !bad_key.unreadable());
        let texts = [one, another].map(|problems| problems.into_iter().map(|problem| (problem.file, problem.text)).collect::<Vec<_>>());
        assert_eq!(
            texts[0],
            [(
                FILE,
                "patterns is not a key (inputs, outputs, failureOutputs, noOutputs, carriedFolders, sendBuild)".to_owned()
            )]
        );
        assert!(matches!(texts[1].as_slice(), [(FILE, text)] if text.starts_with("line ")), "{texts:?}");
    }
}
