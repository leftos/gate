//! `gate remote add|remove`: edits one repo's pattern list in one section of `remote.json` through
//! [`gate_router::edit_remote_json`], which refuses a result the gate would not read or that changes anything else. Before
//! the write the file is read again and a change since the first read refuses the edit; then the original bytes are
//! copied to a backup made new beside it, and the new text replaces the file in one move, so a reader sees the old
//! file or the new one. No line names a `host` the file holds. An edit of a top-level list run inside a worktree of the
//! repo whose own routing declaration governs that list says that it has no effect there ([`shadowing_file`]), and so does one
//! of a `repos` list, a `builders` entry's among them, in place of which the declaration gives patterns ([`shadowing_patterns`]).
//!
//! `gate remote match` reads the file as routing does and prints the pattern a command would match and the list that
//! holds it ([`gate_router::pattern_and_list_for`]), so nothing outside the gate needs a matcher of its own. A repo whose own
//! routing declaration may give its patterns is asked about inside a worktree of it, whose declaration is read as a run there
//! reads it ([`gate_router::config_at`]). Asked inside a
//! worktree of that repo whose `.gate/local.toml` keeps the command here, it says so on a line after those two
//! ([`gate_router::kept_here`]).

use std::borrow::Cow;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use gate_args::{RemoteMatchRequest, RemoteRequest, RemoteVerb, TestSeams};
use gate_router::routing_file::{ListKind, shadowing_file, shadowing_patterns};
use gate_router::{
    BuilderOs, Config, Edit, EditRefusal, EditVerb, Edited, Facts, LocalReason, Place, config_at, edit_remote_json, escaped, kept_here,
    pattern_and_list_for, repo_name,
};
use jiff::Timestamp;

use crate::answer::FAILED_STATUS;
use crate::console::Console;
use crate::resolve::Environment;
use crate::route::{self, Machine};

/// The last number a backup's name takes when the names before it are taken.
const LAST_BACKUP_NUMBER: u32 = 99;

/// What `gate remote match` answers when it cannot tell whether a pattern matches, as `grep` answers a file it cannot
/// read: 2, with a match staying 0 and no match staying 1.
const CANNOT_ANSWER_STATUS: u32 = 2;

/// What `gate remote match` answers outside a worktree of a repo whose patterns are in its own routing declaration.
const NOT_IN_REPO_STATUS: u32 = 3;

/// Runs `gate remote` and returns its exit status: 0 changed or nothing to do, 1 refused or failed, the file untouched.
pub(crate) fn remote(request: &RemoteRequest, environment: &Environment, console: &mut Console) -> u32 {
    let Some(path) = route::remote_json_path(environment.local_app_data.as_deref()) else {
        console.err("remote: no remote.json: LOCALAPPDATA is not an absolute folder");
        return u32::from(FAILED_STATUS);
    };
    match edit_file(request, &path, |path| fs::read(path), Timestamp::now()) {
        Ok(lines) => {
            for line in lines {
                console.out(&line);
            }
            say_shadowed(request, &path, environment, console);
            0
        }
        Err(line) => {
            console.err(&line);
            u32::from(FAILED_STATUS)
        }
    }
}

/// Runs `gate remote match` and returns its exit status: 0 with the first pattern of the repo that matches the text on
/// stdout and the list holding it on the line after, 1 with nothing on it when none matches, or
/// [`CANNOT_ANSWER_STATUS`] saying why on stderr when `remote.json` cannot be read; for a repo whose own routing declaration
/// may give its patterns also what [`declared_view`] answers. The status answers for the routing
/// pattern alone: what the worktree's `.gate/local.toml` says of a match ([`say_kept_here`]) leaves it 0.
pub(crate) fn remote_match(request: &RemoteMatchRequest, environment: &Environment, console: &mut Console) -> u32 {
    let Some(path) = route::remote_json_path(environment.local_app_data.as_deref()) else {
        console.err("remote: no remote.json: LOCALAPPDATA is not an absolute folder");
        return CANNOT_ANSWER_STATUS;
    };
    let config = match route::read_remote_json(&path) {
        Ok(Some(config)) => config,
        Ok(None) => {
            console.err(&format!("remote: no remote.json at {}", path.display()));
            return CANNOT_ANSWER_STATUS;
        }
        Err(problem) => {
            console.err(&format!("remote: ignored {}: {}", problem.path.display(), problem.reason));
            return CANNOT_ANSWER_STATUS;
        }
    };
    let machine = Machine::new(environment, &TestSeams::default());
    machine.hold_config(&config);
    let view = match declared_view(&request.repo, &config, &machine) {
        Ok(view) => view,
        Err((line, status)) => {
            console.err(&line);
            return status;
        }
    };
    match pattern_and_list_for(&view, &request.repo, &request.text) {
        Some((pattern, list)) => {
            console.out(&pattern);
            console.out(&format!("in {list}"));
            say_kept_here(request, &machine, console);
            0
        }
        None => u32::from(FAILED_STATUS),
    }
}

/// `config` as a run in the worktree the gate is run in sees it, when it lets `repo`'s own routing declaration give its
/// patterns; else `config` itself, git not asked.
///
/// # Errors
///
/// The line and the status: [`NOT_IN_REPO_STATUS`] outside a worktree of `repo`, [`CANNOT_ANSWER_STATUS`] when git cannot
/// give the worktree or the declaration has a problem.
fn declared_view<'c>(repo: &str, config: &'c Config, machine: &Machine<'_>) -> Result<Cow<'c, Config>, (String, u32)> {
    if !config.patterns_consented(repo) {
        return Ok(Cow::Borrowed(config));
    }
    let own = |place: &Place| repo_name(&place.checkout).eq_ignore_ascii_case(repo);
    match machine.place() {
        Ok(Some(place)) if own(&place) => {
            config_at(config, &place, machine).map_err(|problem| (format!("remote: {}", LocalReason::from(problem).reason()), CANNOT_ANSWER_STATUS))
        }
        Ok(_) => {
            let repo = escaped(repo);
            let line = format!("remote: {repo}'s patterns are in its .gate/routing.toml; run this in a worktree of {repo}");
            Err((line, NOT_IN_REPO_STATUS))
        }
        Err(why) => Err((format!("remote: cannot find the git worktree: {}", escaped(&why)), CANNOT_ANSWER_STATUS)),
    }
}

/// Says on stdout that the `.gate/local.toml` of the worktree the gate is run in keeps the matched command here, or has
/// a problem that keeps every command here, when that worktree is one of the repo asked about; nothing otherwise, or
/// outside a git worktree. Says on stderr why it cannot tell, when git cannot give the worktree.
fn say_kept_here(request: &RemoteMatchRequest, machine: &Machine<'_>, console: &mut Console) {
    let place = match machine.place() {
        Ok(Some(place)) => place,
        Ok(None) => return,
        Err(why) => {
            console.err(&format!("remote: cannot tell whether .gate/local.toml keeps it here: {}", escaped(&why)));
            return;
        }
    };
    match kept_here(&request.repo, &place, &request.text, machine) {
        Some(reason @ LocalReason::LocalFile { .. }) => {
            console.out(&format!("{}; every command stays here until it reads", reason.reason()));
        }
        Some(reason) => console.out(&reason.reason()),
        None => {}
    }
}

/// The system whose builders' patterns the `repos` list `request` edits holds, with the prefix its lines carry: Windows for
/// the top-level one, the named `builders` entry's own for `--builder`; `None` for another section, and for a builder
/// `config` has no entry of.
fn edited_patterns(request: &RemoteRequest, config: &Config) -> Option<(BuilderOs, String)> {
    if request.section != "repos" {
        return None;
    }
    let Some(host) = &request.builder else {
        return Some((BuilderOs::Windows, String::new()));
    };
    let mut entries = config.builder_entries().enumerate();
    let (index, entry) = entries.find(|(_, entry)| entry.alias.eq_ignore_ascii_case(host))?;
    Some((entry.os, format!("builders[{index}].")))
}

/// Says on stdout that the edit `request` of a list in the routing file at `path` has no effect in the worktree the gate
/// is run in, whose own routing declaration gives that list ([`shadowing_file`], [`shadowing_patterns`]); nothing for a
/// section no declaration replaces, for a `builders` entry's own list but `repos`, or when the file or git's answer cannot
/// tell.
fn say_shadowed(request: &RemoteRequest, path: &Path, environment: &Environment, console: &mut Console) {
    let Ok(Some(config)) = route::read_remote_json(path) else {
        return;
    };
    let patterns = edited_patterns(request, &config);
    let kind = ListKind::named(&request.section).filter(|_| request.builder.is_none());
    if patterns.is_none() && kind.is_none() {
        return;
    }
    let machine = Machine::new(environment, &TestSeams::default());
    machine.hold_config(&config);
    let Ok(Some(place)) = machine.place() else {
        return;
    };
    let (prefix, file) = match (patterns, kind) {
        (Some((os, prefix)), _) => (prefix, shadowing_patterns(os, &request.repo, &config, &place, &machine)),
        (None, Some(kind)) => (String::new(), shadowing_file(kind, &request.repo, &config, &place, &machine)),
        (None, None) => return,
    };
    if let Some(file) = file {
        console.out(&format!(
            "remote: {prefix}{}.{}: no effect in this worktree, whose {} declares its own list",
            request.section,
            escaped(&request.repo),
            escaped(&file)
        ));
    }
}

/// Makes `request`'s edit on the file at `path`, read a second time through `reread` just before the write, a backup
/// named for `now`: the stdout lines; else the one refusal line, nothing written.
fn edit_file(request: &RemoteRequest, path: &Path, reread: impl FnOnce(&Path) -> io::Result<Vec<u8>>, now: Timestamp) -> Result<Vec<String>, String> {
    let shown = path.display();
    let original = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(format!("remote: no remote.json at {shown}")),
        Err(error) => return Err(format!("remote: cannot read {shown}: {error}")),
    };
    edit_read(request, path, &original, reread, now)
}

/// Makes `request`'s edit on `original`, the bytes read from the file at `path`, as [`edit_file`] does: a file that is
/// not those bytes any more when it is read again through `reread` refuses the edit.
pub(crate) fn edit_read(
    request: &RemoteRequest,
    path: &Path,
    original: &[u8],
    reread: impl FnOnce(&Path) -> io::Result<Vec<u8>>,
    now: Timestamp,
) -> Result<Vec<String>, String> {
    let shown = path.display();
    let text = std::str::from_utf8(original).map_err(|_| format!("remote: refused: {shown} is not UTF-8 text; nothing written"))?;
    let edited = edit_remote_json(text, &edit_of(request)).map_err(|refusal| refusal_line(&refusal, path))?;
    let Edited {
        text: new_text,
        mut lines,
        changed,
    } = edited;
    if !changed {
        return Ok(lines);
    }
    if request.dry_run {
        lines.push("remote: dry run; nothing written".to_owned());
        return Ok(lines);
    }
    lines.extend(replace_read(path, (original, &new_text), request.tag.as_deref(), reread, now)?);
    Ok(lines)
}

/// Replaces the file at `path`, read as `original`, with `new_text` once a second read through `reread` finds it the
/// same, a backup of it made first, named for `tag` and `now`: the lines naming both; else the one refusal line.
pub(crate) fn replace_read(
    path: &Path,
    (original, new_text): (&[u8], &str),
    tag: Option<&str>,
    reread: impl FnOnce(&Path) -> io::Result<Vec<u8>>,
    now: Timestamp,
) -> Result<Vec<String>, String> {
    let shown = path.display();
    unchanged(path, original, reread)?;
    let first = backup_path(path, tag, now);
    let backup = back_up(&first, original, write_backup)?;
    gate_state::write_text_replacing_synced(path, new_text).map_err(|error| {
        format!(
            "remote: cannot write {shown}: {error}; it is left as it was, and {} holds it",
            backup.display()
        )
    })?;
    Ok(vec![format!("remote: backup {}", backup.display()), format!("remote: wrote {shown}")])
}

/// Refuses when the file at `path`, read again through `reread`, is not the bytes `original` any more.
pub(crate) fn unchanged(path: &Path, original: &[u8], reread: impl FnOnce(&Path) -> io::Result<Vec<u8>>) -> Result<(), String> {
    match reread(path) {
        Ok(again) if again == original => Ok(()),
        Ok(_) => Err("remote: changed while editing; nothing written".to_owned()),
        Err(error) => Err(format!("remote: cannot read {} again: {error}; nothing written", path.display())),
    }
}

/// The router's edit of `request`.
fn edit_of(request: &RemoteRequest) -> Edit<'_> {
    Edit {
        verb: match request.verb {
            RemoteVerb::Add => EditVerb::Add,
            RemoteVerb::Remove => EditVerb::Remove,
        },
        section: &request.section,
        builder: request.builder.as_deref(),
        repo: &request.repo,
        patterns: &request.patterns,
    }
}

/// The line of an edit of the file at `path` that `refusal` refused.
pub(crate) fn refusal_line(refusal: &EditRefusal, path: &Path) -> String {
    match refusal {
        EditRefusal::Unusable(reason) => format!("remote: ignored {}: {reason}", path.display()),
        EditRefusal::UnknownBuilder(_) => format!("remote: {refusal}"),
        _ => format!("remote: refused: {refusal}; nothing written"),
    }
}

/// The backup of the file at `path` made at `now`: `remote.json.bak-[<tag>-]<yyyyMMddTHHmmssZ>` beside it.
fn backup_path(path: &Path, tag: Option<&str>, now: Timestamp) -> PathBuf {
    let name = path.file_name().map_or_else(|| "remote.json".into(), |name| name.to_string_lossy());
    let tag = tag.map_or_else(String::new, |tag| format!("{tag}-"));
    path.with_file_name(format!("{name}.bak-{tag}{}", now.strftime("%Y%m%dT%H%M%SZ")))
}

/// Writes `bytes` to a file made new at `first`, else at `<first>-2`, `-3` and so on up to `-<LAST_BACKUP_NUMBER>` when
/// the names before are taken, as two edits in one second find them, through `stage`, which is handed the file made
/// open: the path made. A file already at a name is left. Else the refusal line, naming the file made when `stage`
/// failed on it.
fn back_up(first: &Path, bytes: &[u8], stage: impl FnOnce(&mut fs::File, &[u8]) -> io::Result<()>) -> Result<PathBuf, String> {
    let refused = |path: &Path, why: &str| format!("remote: cannot make the backup {}: {why}; nothing written", path.display());
    let name = first.file_name().map_or_default(|name| name.to_string_lossy().into_owned());
    for number in 1..=LAST_BACKUP_NUMBER {
        let path = if number == 1 {
            first.to_path_buf()
        } else {
            first.with_file_name(format!("{name}-{number}"))
        };
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                let staged = stage(&mut file, bytes);
                drop(file);
                return match staged {
                    Ok(()) => Ok(path),
                    Err(error) => Err(refused(&path, &removed_after(&path, &error))),
                };
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(refused(&path, &error.to_string())),
        }
    }
    Err(refused(
        first,
        &format!("it and every numbered name up to -{LAST_BACKUP_NUMBER} are taken"),
    ))
}

/// Why the backup made at `path` could not be written, `error`, once the file is removed; with `; <path> may be left
/// partly written` when the removal fails too.
fn removed_after(path: &Path, error: &io::Error) -> String {
    match fs::remove_file(path) {
        Ok(()) => error.to_string(),
        Err(_) => format!("{error}; {} may be left partly written", path.display()),
    }
}

/// Writes `bytes` to the backup `file` and flushes it to the disk.
fn write_backup(file: &mut fs::File, bytes: &[u8]) -> io::Result<()> {
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot write or read its files must fail loudly")]
mod tests {
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};

    use gate_args::{RemoteRequest, RemoteVerb};
    use jiff::Timestamp;

    use super::{back_up, backup_path, edit_file, edit_read};
    use crate::test_support::temp_dir;

    const FILE: &str =
        "{\n    \"host\": \"builder@example\",\n    \"repos\": {\n        \"gate\": [\n            \"cargo test*\"\n        ]\n    }\n}\n";

    fn add(pattern: &str) -> RemoteRequest {
        RemoteRequest {
            verb: RemoteVerb::Add,
            section: "repos".to_owned(),
            repo: "gate".to_owned(),
            patterns: vec![pattern.to_owned()],
            builder: None,
            tag: None,
            dry_run: false,
        }
    }

    /// A folder of the test's own holding `remote.json` with [`FILE`]: the file's path.
    fn routing_file(name: &str) -> PathBuf {
        let folder = temp_dir().join(format!("remote-cmd-{name}"));
        if folder.exists() {
            fs::remove_dir_all(&folder).expect("an earlier run's folder can be removed");
        }
        fs::create_dir_all(&folder).expect("the folder can be made");
        let path = folder.join("remote.json");
        fs::write(&path, FILE).expect("the file can be written");
        path
    }

    fn entries(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(folder)
            .expect("the folder can be listed")
            .map(|entry| entry.expect("an entry can be read").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn now() -> Timestamp {
        "2026-11-02T03:04:05Z".parse().expect("a timestamp")
    }

    #[test]
    fn a_file_changed_between_the_reads_is_left_and_no_backup_made() {
        let path = routing_file("changed");
        let changed = |_: &Path| -> io::Result<Vec<u8>> { Ok(FILE.replace("cargo test*", "cargo nextest*").into_bytes()) };
        assert_eq!(
            edit_file(&add("cargo build*"), &path, changed, now()),
            Err("remote: changed while editing; nothing written".to_owned())
        );
        assert_eq!(fs::read_to_string(&path).expect("the file reads"), FILE);
        assert_eq!(entries(path.parent().expect("a folder")), ["remote.json"]);
    }

    #[test]
    fn an_edit_of_bytes_the_file_no_longer_holds_is_refused() {
        let path = routing_file("given");
        let given = FILE.replace("cargo test*", "cargo nextest*");
        assert_eq!(
            edit_read(&add("cargo build*"), &path, given.as_bytes(), |path| fs::read(path), now()),
            Err("remote: changed while editing; nothing written".to_owned())
        );
        assert_eq!(fs::read_to_string(&path).expect("the file reads"), FILE);
        assert_eq!(entries(path.parent().expect("a folder")), ["remote.json"]);
    }

    #[test]
    fn an_unchanged_second_read_lets_the_edit_write_after_its_backup() {
        let path = routing_file("unchanged");
        let lines = edit_file(&add("cargo build*"), &path, |path| fs::read(path), now()).expect("the edit is made");
        let backup = path.with_file_name("remote.json.bak-20261102T030405Z");
        assert_eq!(
            lines,
            [
                "remote: repos.gate: + cargo build*".to_owned(),
                format!("remote: backup {}", backup.display()),
                format!("remote: wrote {}", path.display()),
            ]
        );
        assert_eq!(fs::read_to_string(&backup).expect("the backup reads"), FILE);
    }

    /// `name` with `-<n>` after it, beside `path`.
    fn numbered(path: &Path, n: u32) -> PathBuf {
        let name = path.file_name().expect("a name").to_string_lossy().into_owned();
        path.with_file_name(format!("{name}-{n}"))
    }

    #[test]
    fn a_backup_name_already_taken_moves_the_backup_to_the_next_number() {
        let path = routing_file("taken-once");
        let first = backup_path(&path, Some("t"), now());
        fs::write(&first, "earlier").expect("the backup's name can be taken");
        let request = RemoteRequest {
            tag: Some("t".to_owned()),
            ..add("cargo build*")
        };
        let lines = edit_file(&request, &path, |path| fs::read(path), now()).expect("the edit is made");
        let second = numbered(&first, 2);
        assert_eq!(lines[1], format!("remote: backup {}", second.display()));
        assert_eq!(fs::read_to_string(&second).expect("the backup reads"), FILE);
        assert_eq!(fs::read_to_string(&first).expect("the earlier backup reads"), "earlier");
    }

    #[test]
    fn every_backup_name_up_to_99_taken_refuses_the_write() {
        let path = routing_file("taken-all");
        let first = backup_path(&path, None, now());
        fs::write(&first, "earlier").expect("the backup's name can be taken");
        for n in 2..=99 {
            fs::write(numbered(&first, n), "earlier").expect("the backup's name can be taken");
        }
        let refusal = edit_file(&add("cargo build*"), &path, |path| fs::read(path), now()).expect_err("refused");
        assert!(refusal.starts_with("remote: cannot make the backup "), "{refusal}");
        assert_eq!(fs::read_to_string(&path).expect("the file reads"), FILE);
        assert!(!numbered(&first, 100).exists(), "no name past -99 is tried");
    }

    #[test]
    fn a_backup_whose_write_fails_is_removed_and_named_in_the_refusal() {
        let path = routing_file("write-fails");
        let first = backup_path(&path, None, now());
        fs::write(&first, "earlier").expect("the backup's name can be taken");
        let failing = |_: &mut fs::File, _: &[u8]| -> io::Result<()> { Err(io::Error::other("the disk is full")) };
        let refusal = back_up(&first, FILE.as_bytes(), failing).expect_err("refused");
        let made = numbered(&first, 2);
        assert_eq!(
            refusal,
            format!("remote: cannot make the backup {}: the disk is full; nothing written", made.display())
        );
        assert!(!made.exists(), "the backup made is removed");
        assert_eq!(fs::read_to_string(&first).expect("the earlier backup reads"), "earlier");
    }

    #[test]
    fn the_parser_and_the_router_name_the_same_sections() {
        assert_eq!(gate_args::REMOTE_SECTIONS, gate_router::EDIT_SECTIONS);
        assert_eq!(gate_args::REMOTE_BUILDER_SECTIONS, gate_router::BUILDER_SECTIONS);
    }
}
