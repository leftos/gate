//! `gate remote move`: writes a repo's own routing declaration from what `remote.json` has for the repo
//! ([`gate_router::move_lists`]), in the worktree it is run in or in the repo's declarations folder, then lets the file
//! declare those kinds by adding them to `repoRouting`. It takes nothing out of `remote.json`, so a worktree without the
//! file routes as before. The edit of `remote.json` is tried dry before the file is written, and made after it: a file
//! without the consent changes no run, and the command run again finishes the job. Both, and the write of the file,
//! hold only while `remote.json` is the bytes the lists were read from: another session's edit in between refuses them.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use gate_args::{RemoteMoveRequest, RemoteRequest, RemoteVerb, TestSeams};
use gate_router::routing_file::ROUTING_NAME;
use gate_router::{Config, Facts, Moved, escaped, move_lists, repo_name};
use jiff::Timestamp;

use crate::answer::FAILED_STATUS;
use crate::console::Console;
use crate::remote_cmd::{edit_read, unchanged};
use crate::remote_finish::{Finishing, finish};
use crate::resolve::Environment;
use crate::route::{self, Machine, RepoRead, Source};

/// The line of a dry run that would change something.
const DRY_RUN: &str = "remote: dry run; nothing written";

/// The lines a move that is refused or fails says on stderr, in order.
#[derive(Debug)]
struct Refusal(Vec<String>);

impl From<String> for Refusal {
    fn from(line: String) -> Refusal {
        Refusal(vec![line])
    }
}

/// Runs `gate remote move` and returns its exit status: 0 moved or nothing to do, 1 refused or failed, said on stderr.
pub(crate) fn remote_move(request: &RemoteMoveRequest, environment: &Environment, console: &mut Console) -> u32 {
    match run(request, environment, console) {
        Ok(()) => 0,
        Err(Refusal(lines)) => {
            for line in lines {
                console.err(&line);
            }
            u32::from(FAILED_STATUS)
        }
    }
}

/// Moves the lists, its lines said on stdout.
fn run(request: &RemoteMoveRequest, environment: &Environment, console: &mut Console) -> Result<(), Refusal> {
    let path = route::remote_json_path(environment.local_app_data.as_deref())
        .ok_or_else(|| "remote: no remote.json: LOCALAPPDATA is not an absolute folder".to_owned())?;
    let (text, config) = read_remote(&path)?;
    let worktree = Worktree::of(&request.repo, environment, &config)?;
    if request.finish {
        let asked = Finishing {
            root: &worktree.root,
            repo: &worktree.repo,
            config: &config,
            path: &path,
            text: &text,
        };
        return finish(&asked, request.dry_run, console).map_err(Refusal);
    }
    let plan = Plan::of(&worktree, &path, &text)?;
    let dry = plan.consent(true, |path| fs::read(path))?;
    if request.dry_run {
        say_dry(&plan.moved, &plan.target, dry, console);
        return Ok(());
    }
    plan.make(|path| fs::read(path), console)
}

/// A move ready to be made.
struct Plan<'p> {
    worktree: &'p Worktree<'p>,
    /// Where `remote.json` is.
    path: &'p Path,
    /// The text of `remote.json` the lists were read from.
    text: &'p str,
    /// The declaration there before the move.
    found: Found,
    target: Target,
    moved: Moved,
}

impl<'p> Plan<'p> {
    /// The move of the lists that `text`, read from the routing file at `path`, has for the repo of `worktree`; else the
    /// line to refuse with.
    fn of(worktree: &'p Worktree<'p>, path: &'p Path, text: &'p str) -> Result<Plan<'p>, String> {
        if matches!(route::read_repo_file(&worktree.root, ROUTING_NAME), RepoRead::GateNotFolder) {
            let gate = worktree.root.join(".gate");
            return Err(format!("remote: {} is not a folder; nothing written", gate.display()));
        }
        let found = worktree.read();
        let own = found.0.as_ref();
        let own = own.map_err(|why| format!("remote: {}: {}", escaped(&found.1.said(ROUTING_NAME)), escaped(why)))?;
        let target = worktree.target(own.is_some(), &found.1)?;
        let moved = move_lists(text, &worktree.repo, own.as_deref()).map_err(|why| format!("remote: refused: {why}; nothing written"))?;
        Ok(Plan {
            worktree,
            path,
            text,
            found,
            target,
            moved,
        })
    }

    /// Writes the file, then the consent, `remote.json` read again through `reread` before each; says what was done on
    /// stdout.
    fn make(&self, mut reread: impl FnMut(&Path) -> io::Result<Vec<u8>>, console: &mut Console) -> Result<(), Refusal> {
        let target = &self.target;
        if let Some(text) = &self.moved.text {
            if self.worktree.read() != self.found {
                return Err("remote: changed while editing; nothing written".to_owned().into());
            }
            unchanged(self.path, self.text.as_bytes(), &mut reread)?;
            target.write(text)?;
        }
        say_keys(&self.moved, target, console);
        let wrote = self.moved.text.is_some();
        if wrote {
            console.out(&format!("remote: wrote {}", target.path.display()));
        }
        for line in self.consent(false, reread).map_err(|line| self.without_consent(line))? {
            console.out(&line);
        }
        if wrote && target.in_worktree {
            console.out(&format!(
                "remote: commit {}; another worktree of {} keeps remote.json's lists until it has the file",
                target.said, self.worktree.repo
            ));
        }
        Ok(())
    }

    /// Lets the repo's own file declare the kinds moved, only tried when `dry_run`: the edit's lines, or its refusal line.
    fn consent(&self, dry_run: bool, reread: impl FnOnce(&Path) -> io::Result<Vec<u8>>) -> Result<Vec<String>, String> {
        let request = RemoteRequest {
            verb: RemoteVerb::Add,
            section: "repoRouting".to_owned(),
            repo: self.worktree.repo.clone(),
            patterns: self.moved.kinds.iter().map(|kind| kind.name().to_owned()).collect(),
            builder: None,
            tag: None,
            dry_run,
        };
        edit_read(&request, self.path, self.text.as_bytes(), reread, Timestamp::now())
    }

    /// The refusal of a consent refused with `line`, and after it, once the file is written, what that leaves.
    fn without_consent(&self, line: String) -> Refusal {
        let mut lines = vec![line];
        if self.moved.text.is_some() {
            lines.push(format!(
                "remote: {} is written but not read until remote.json lets it; run this again",
                self.target.said
            ));
        }
        Refusal(lines)
    }
}

/// The text of the routing file at `path` and what it says; else the refusal line, worded as `gate remote add` words it.
fn read_remote(path: &Path) -> Result<(String, Config), String> {
    let shown = path.display();
    let bytes = fs::read(path).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => format!("remote: no remote.json at {shown}"),
        _ => format!("remote: cannot read {shown}: {error}"),
    })?;
    let text = String::from_utf8(bytes).map_err(|_| format!("remote: refused: {shown} is not UTF-8 text; nothing written"))?;
    let config = Config::parse(&text).map_err(|reason| format!("remote: ignored {shown}: {reason}"))?;
    Ok((text, config))
}

/// Says what each key comes to in the file.
fn say_keys(moved: &Moved, target: &Target, console: &mut Console) {
    for key in &moved.keys {
        let line = if key.present {
            format!("unchanged (already declares {})", key.name)
        } else {
            format!("+ {} ({})", key.name, key.value)
        };
        console.out(&format!("remote: {}: {line}", target.said));
    }
}

/// Says what the move would change, `consent` the lines of the consent's dry run; that nothing is written once, last.
fn say_dry(moved: &Moved, target: &Target, mut consent: Vec<String>, console: &mut Console) {
    say_keys(moved, target, console);
    let lines = consent.len();
    consent.retain(|line| line != DRY_RUN);
    let changes = moved.text.is_some() || consent.len() < lines;
    for line in consent {
        console.out(&line);
    }
    if changes {
        console.out(DRY_RUN);
    }
}

/// What a read of the declaration gave: its bytes, or its problem, and where it was read from.
type Found = (Result<Option<Vec<u8>>, String>, Source);

/// Where the declaration is written.
struct Target {
    path: PathBuf,
    /// As the lines name it, escaped.
    said: String,
    /// Whether it is the worktree's own file, which is committed.
    in_worktree: bool,
}

impl Target {
    /// Writes `text` there, `.gate` made when missing; else the line to refuse with.
    fn write(&self, text: &str) -> Result<(), String> {
        if let Some(folder) = self.path.parent().filter(|_| self.in_worktree) {
            fs::create_dir_all(folder).map_err(|error| format!("remote: cannot make {}: {error}; nothing written", folder.display()))?;
        }
        gate_state::write_text_replacing_synced(&self.path, text)
            .map_err(|error| format!("remote: cannot write {}: {error}; nothing written", self.path.display()))
    }
}

/// The worktree the gate is run in, one of the repo asked about.
struct Worktree<'c> {
    root: PathBuf,
    /// The repo's name as its checkout gives it.
    repo: String,
    config: &'c Config,
}

impl<'c> Worktree<'c> {
    /// The worktree of `asked` the gate is run in; else the line to refuse with.
    fn of(asked: &str, environment: &Environment, config: &'c Config) -> Result<Worktree<'c>, String> {
        let place = Machine::new(environment, &TestSeams::default())
            .place()
            .map_err(|why| format!("remote: cannot find the git worktree: {}", escaped(&why)))?;
        place
            .map(|place| (repo_name(&place.checkout), place.root))
            .filter(|(repo, _)| repo.eq_ignore_ascii_case(asked))
            .map(|(repo, root)| Worktree {
                root: PathBuf::from(root.replace('/', r"\")),
                repo,
                config,
            })
            .ok_or_else(|| format!("remote: run this in a worktree of {}", escaped(asked)))
    }

    /// The declaration a run here reads now.
    fn read(&self) -> Found {
        route::read_declaration(&self.root, &self.repo, Some(self.config), ROUTING_NAME)
    }

    /// Where the declaration goes: over the one `source` names when one was `found`, else into the repo's declarations
    /// folder when it has one, else into the worktree. The line to refuse with when that folder cannot be used.
    fn target(&self, found: bool, source: &Source) -> Result<Target, String> {
        let unusable = |why: &str| format!("remote: declarations for {} not usable: {}; nothing written", self.repo, escaped(why));
        let outside = match &source.origin {
            route::Origin::Declarations(path) => Some(path.clone()),
            route::Origin::Repo if found => None,
            route::Origin::Repo => {
                if let Some(why) = route::judge_declarations(&self.repo, Some(self.config)) {
                    return Err(unusable(&why));
                }
                let folder = self.config.declarations_folder(&self.repo).map_err(unusable)?;
                folder.map(|folder| Path::new(folder).join(ROUTING_NAME))
            }
        };
        Ok(match outside {
            Some(path) => Target {
                said: escaped(&path.to_string_lossy()),
                path,
                in_worktree: false,
            },
            None => Target {
                path: self.root.join(".gate").join(ROUTING_NAME),
                said: format!(".gate/{ROUTING_NAME}"),
                in_worktree: true,
            },
        })
    }
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot write or read its files must fail loudly")]
mod tests {
    use std::cell::Cell;
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::{Plan, Refusal, Worktree, read_remote};
    use crate::console::Console;
    use crate::test_support::temp_dir;

    const REMOTE: &str =
        "{\n    \"host\": \"builder@example\",\n    \"repos\": {\n        \"gate\": [\n            \"cargo test*\"\n        ]\n    }\n}\n";

    /// Moves the lists of `gate` from a `remote.json` of [`REMOTE`] into a new folder `name`, standing for its worktree,
    /// where every read of `remote.json` after the first `same` ones finds another session's edit: the lines it is
    /// refused with, and the folder.
    fn refused_after(name: &str, same: usize) -> (Vec<String>, PathBuf) {
        let root = temp_dir().join(format!("remote-move-{name}"));
        if root.exists() {
            fs::remove_dir_all(&root).expect("an earlier run's folder can be removed");
        }
        fs::create_dir_all(&root).expect("the folder can be made");
        let path = root.join("remote.json");
        fs::write(&path, REMOTE).expect("the file can be written");
        let (text, config) = read_remote(&path).expect("the file reads");
        let worktree = Worktree {
            root: root.clone(),
            repo: "gate".to_owned(),
            config: &config,
        };
        let plan = Plan::of(&worktree, &path, &text).expect("the lists can be moved");
        let reads = Cell::new(0);
        let reread = |path: &Path| {
            reads.set(reads.get() + 1);
            if reads.get() > same {
                fs::write(path, edited())?;
            }
            fs::read(path)
        };
        let Refusal(lines) = plan.make(reread, &mut Console::new()).expect_err("the move is refused");
        assert_eq!(
            fs::read_to_string(&path).expect("the file reads"),
            edited(),
            "the other session's edit stays"
        );
        (lines, root)
    }

    /// [`REMOTE`] as another session's edit leaves it.
    fn edited() -> String {
        REMOTE.replace("cargo test*", "cargo nextest*")
    }

    #[test]
    fn a_remote_json_changed_before_the_file_is_written_refuses_the_move() {
        let (lines, root) = refused_after("before-the-file", 0);

        assert_eq!(lines, ["remote: changed while editing; nothing written"]);
        assert!(!root.join(".gate").exists(), "no routing.toml is made");
    }

    #[test]
    fn a_consent_refused_after_the_file_is_written_says_what_that_leaves() {
        let (lines, root) = refused_after("before-the-consent", 1);

        assert_eq!(
            lines,
            [
                "remote: changed while editing; nothing written",
                "remote: .gate/routing.toml is written but not read until remote.json lets it; run this again",
            ]
        );
        assert!(root.join(".gate").join("routing.toml").exists(), "the file is written");
    }
}
