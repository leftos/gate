//! What `gate check` says of the repo's own routing declaration, `.gate/routing.toml`, on this PC: whether its input globs
//! are sent in place of the ones `remote.json` lists for the repo, by routing's rule ([`gate_router::routing_file`]).

use std::path::Path;

use gate_router::escaped;
use gate_router::routing_file::{ROUTING_NAME, read_inputs, reads_whole};

use crate::check::local::Declarations;
use crate::check::report::{Checked, Item, Kind, Problem, ROUTING};

/// The routing declaration as the check found it, with what this PC's routing file says of the repo's input globs.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Routing {
    /// Whether `repoRouting` lets the repo's file declare its input globs, or why it cannot be used, which consents to
    /// nothing.
    consent: Result<bool, String>,
    /// How many input globs the routing file lists for the repo.
    listed: usize,
    file: File,
}

/// The routing declaration's file.
#[derive(Debug, PartialEq, Eq)]
enum File {
    Absent,
    /// It reads, and declares this many globs; `None` when it has no `inputs` key.
    Declares(Option<usize>),
    /// It has a problem; `unreadable` when it cannot be read whole.
    Problem {
        unreadable: bool,
    },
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
        consent: config.map_or(Ok(false), |config| config.repo_inputs_allowed(repo).map_err(str::to_owned)),
        listed: config.map_or(0, |config| config.inputs(repo).len()),
        file,
    }
}

/// The file, there or not; else its problem and whether it cannot be read whole.
fn read_file(root: &Path, declarations: &mut Declarations) -> Result<File, (String, bool)> {
    let Some(bytes) = declarations.read(root, ROUTING_NAME, ROUTING).map_err(|why| (why, true))? else {
        return Ok(File::Absent);
    };
    match read_inputs(&bytes) {
        Ok(globs) => Ok(File::Declares(globs.map(|globs| globs.len()))),
        Err(problem) => Err((problem, !reads_whole(&bytes))),
    }
}

/// The items of `checked`'s routing declaration, none for a builder: why the consent cannot be used, then whose list of
/// input globs a run uses.
pub(super) fn items(checked: &Checked) -> Vec<Item> {
    let Some(routing) = &checked.routing else {
        return Vec::new();
    };
    let consent = routing.consent.as_ref().err();
    let consent = consent.map(|problem| Item::new(format!("remote.json: {}", escaped(problem)), Kind::Missing));
    let file = file_item(routing, &checked.named(ROUTING), &escaped(&checked.repo));
    consent.into_iter().chain(file).collect()
}

/// The item of the file the lines name `file`, of the repo they name `repo`; `None` when there is no file.
fn file_item(routing: &Routing, file: &str, repo: &str) -> Option<Item> {
    let consents = routing.consent == Ok(true);
    let (text, kind) = match (&routing.file, routing.listed) {
        (File::Absent, _) => return None,
        _ if !consents => (
            format!("{file} is not used: remote.json's repoRouting does not name {repo}"),
            Kind::Unchecked,
        ),
        (File::Problem { .. }, _) => (format!("{file} has a problem, so every run of {repo} stays here"), Kind::Missing),
        (File::Declares(None), _) => (format!("{file} declares none, so remote.json's list is used"), Kind::Unchecked),
        (File::Declares(Some(count)), 0) => (format!("{file} declares {count}"), Kind::Ok),
        (File::Declares(Some(count)), listed) => (format!("{file} declares {count}, so remote.json's {listed} are not used"), Kind::Ok),
    };
    Some(Item::new(format!("inputs: {text}"), kind))
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot write its files must fail loudly")]
mod tests {
    use std::fs;
    use std::path::Path;

    use gate_router::Config;

    use super::{File, Routing, file_item, read};
    use crate::check::local::Declarations;
    use crate::check::report::{Kind, Problem};

    const FILE: &str = ".gate/routing.toml";

    /// The item's text and kind of a `file` under `consent`, `remote.json` listing `listed` globs.
    fn said(file: File, consent: Result<bool, String>, listed: usize) -> Option<(String, Kind)> {
        file_item(&Routing { consent, listed, file }, FILE, "app").map(|item| (item.text, item.kind))
    }

    /// The consents that let no file act: none given, and one that cannot be used.
    fn no_consents() -> [Result<bool, String>; 2] {
        [Ok(false), Err("repoRouting must be a JSON object".to_owned())]
    }

    fn not_used() -> (String, Kind) {
        let text = "inputs: .gate/routing.toml is not used: remote.json's repoRouting does not name app";
        (text.to_owned(), Kind::Unchecked)
    }

    #[test]
    fn no_file_has_no_item() {
        for consent in [Ok(true), Ok(false)] {
            assert_eq!(said(File::Absent, consent, 2), None);
        }
    }

    #[test]
    fn a_consented_list_is_said_alone_when_remote_json_has_none() {
        let expected = |count: usize| Some((format!("inputs: .gate/routing.toml declares {count}"), Kind::Ok));
        assert_eq!(said(File::Declares(Some(3)), Ok(true), 0), expected(3));
        assert_eq!(said(File::Declares(Some(0)), Ok(true), 0), expected(0));
    }

    #[test]
    fn a_consented_list_says_the_remote_json_globs_it_replaces() {
        let text = "inputs: .gate/routing.toml declares 3, so remote.json's 2 are not used";
        assert_eq!(said(File::Declares(Some(3)), Ok(true), 2), Some((text.to_owned(), Kind::Ok)));
    }

    #[test]
    fn a_consented_file_without_the_key_leaves_remote_json_s_list() {
        let text = "inputs: .gate/routing.toml declares none, so remote.json's list is used";
        for listed in [0, 2] {
            assert_eq!(said(File::Declares(None), Ok(true), listed), Some((text.to_owned(), Kind::Unchecked)));
        }
    }

    #[test]
    fn a_file_that_reads_is_not_used_without_the_consent() {
        for consent in no_consents() {
            assert_eq!(said(File::Declares(Some(3)), consent.clone(), 2), Some(not_used()));
            assert_eq!(said(File::Declares(None), consent, 2), Some(not_used()));
        }
    }

    #[test]
    fn a_consented_file_with_a_problem_keeps_every_run_here() {
        let text = "inputs: .gate/routing.toml has a problem, so every run of app stays here";
        for unreadable in [false, true] {
            assert_eq!(said(File::Problem { unreadable }, Ok(true), 2), Some((text.to_owned(), Kind::Missing)));
        }
    }

    #[test]
    fn a_file_with_a_problem_is_not_used_without_the_consent() {
        for consent in no_consents() {
            for unreadable in [false, true] {
                assert_eq!(said(File::Problem { unreadable }, consent.clone(), 2), Some(not_used()));
            }
        }
    }

    /// What the file `text` in `root` is read as under a routing file listing two globs of `app` with the `repoRouting`
    /// value `consent`, and its problems.
    fn read_as(root: &Path, text: &str, consent: &str) -> (Routing, Vec<Problem>) {
        fs::write(root.join(".gate").join("routing.toml"), text).expect("the routing declaration can be written");
        let config = format!(r#"{{"host": "builder-1", "repos": {{"app": ["*"]}}, "inputs": {{"app": ["a/**", "b"]}}, "repoRouting": {consent}}}"#);
        let config = Config::parse(&config).expect("the routing file is usable");
        let mut problems = Vec::new();
        let routing = read(root, &mut Declarations::new("app", Some(config)), &mut problems);
        (routing, problems)
    }

    #[test]
    fn the_file_is_read_whole_with_a_bad_key_and_not_when_it_is_no_toml() {
        let root = crate::test_support::temp_dir().join(format!("gate-check-routing-{}", std::process::id()));
        fs::create_dir_all(root.join(".gate")).expect("the .gate folder can be made");
        let (good, none) = read_as(&root, "inputs = ['c/**']\n", r#"{"app": ["inputs"]}"#);
        let (bad_key, one) = read_as(&root, "outputs = []\n", "3");
        let (broken, another) = read_as(&root, "inputs = [\n", "{}");
        fs::remove_dir_all(&root).expect("the test folder can be removed");

        let expected = |consent: Result<bool, String>, file: File| Routing { consent, listed: 2, file };
        assert_eq!(good, expected(Ok(true), File::Declares(Some(1))));
        assert!(!good.unreadable() && none.is_empty());
        let refused = Err("repoRouting must be a JSON object".to_owned());
        assert_eq!(bad_key, expected(refused, File::Problem { unreadable: false }));
        assert_eq!(broken, expected(Ok(false), File::Problem { unreadable: true }));
        assert!(broken.unreadable() && !bad_key.unreadable());
        let texts = [one, another].map(|problems| problems.into_iter().map(|problem| (problem.file, problem.text)).collect::<Vec<_>>());
        assert_eq!(texts[0], [(FILE, "outputs is not a key (inputs)".to_owned())]);
        assert!(matches!(texts[1].as_slice(), [(FILE, text)] if text.starts_with("line ")), "{texts:?}");
    }
}
