//! `gate-box box run` end to end: the built binary, given the heartbeat and sample seams, a payload on stdin as the PC's
//! client sends it and a local bare repository, run to its end. Every wait is on the program or on a line it says,
//! never on the clock.

#[cfg(unix)]
#[expect(
    clippy::expect_used,
    reason = "a case whose folder, repository or process cannot be made must fail loudly"
)]
#[expect(
    clippy::disallowed_methods,
    reason = "the spawn lock is the Windows gate's; this starts the Unix box and sets a case's repository up"
)]
mod unix {
    use std::fs::{self, OpenOptions};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, ChildStderr, Command, Stdio};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::Duration;

    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use gate_inputs::archive::{UnpackError, read_members};
    use gate_inputs::hash::sha256_of;
    use gate_inputs::lfs::{NO_STORAGE_ADD, NO_STORAGE_CHECKOUT};
    use gate_inputs::manifest::{Held, Manifest, Stamp, Wrote, read_sent};
    use gate_inputs::pack::Packer;
    use gate_wire::LFS_NO_SCRATCH;
    use gate_wire::stamp::{Tag, unstamped};
    use gate_wire::{
        BoxKill, Refusal, adjusted_prefix, back_none_line, busy_line, escaped, killed_line, refused_line, started_line, work_folder_waiting_line,
    };
    #[cfg(target_os = "macos")]
    use gate_wire::{CpuUsed, cpu_prefix, cpu_used};
    use serde_json::{Value, json};

    const KEY: &str = "repo-0123abcd";
    const NONCE: &str = "0123456789abcdef0123456789abcdef";
    /// The seam that makes a box try the work folder's lock once.
    const ONE_TRY: [&str; 2] = ["--test-box-lock-wait-ms", "0"];
    const SAMPLER_FAILED: &str = "gate: sampler failed: ";
    /// The program of a Godot install, inside its version's folder, where the box runs it from.
    const GODOT_PROGRAM: &str = "Godot.app/Contents/MacOS/Godot";
    /// The program of a Blender install, inside its version's folder.
    const BLENDER_PROGRAM: &str = "Blender.app/Contents/MacOS/Blender";

    mod pre_restore;

    /// Runs git with `args`; its standard output, trimmed, and whether it exited 0.
    fn git_said(args: &[&str]) -> (String, bool) {
        let ran = Command::new("git")
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .expect("git starts");
        (String::from_utf8_lossy(&ran.stdout).trim().to_owned(), ran.status.success())
    }

    /// Runs git with `args`; its standard output, trimmed. Fails the case unless git exits 0.
    fn git(args: &[&str]) -> String {
        let (said, passed) = git_said(args);
        assert!(passed, "git {args:?}");
        said
    }

    /// A work root `<base>/gate-remote` private to this process, with its `<root>/work` and an empty bare repository,
    /// removed when the case ends.
    struct Case {
        base: PathBuf,
    }

    impl Case {
        fn new(name: &str) -> Case {
            let base = std::env::temp_dir().join(format!("gate-box-unix-bb-{}-{name}", std::process::id()));
            if base.exists() {
                fs::remove_dir_all(&base).expect("a stale case folder is removed");
            }
            let case = Case { base };
            // Mode 0700 as the box's preflight and prune demand of a root, whatever the umask.
            std::os::unix::fs::DirBuilderExt::mode(fs::DirBuilder::new().recursive(true), 0o700)
                .create(format!("{}/work", case.root()))
                .expect("the work folders' parent is made");
            git(&["init", "--bare", "-q", &case.bare()]);
            case
        }

        fn root(&self) -> String {
            self.base.join("gate-remote").to_str().expect("the temp folder is UTF-8").to_owned()
        }

        fn work(&self) -> String {
            format!("{}/work/{KEY}", self.root())
        }

        fn bare(&self) -> String {
            format!("{}/repo.git", self.root())
        }

        fn lock(&self) -> String {
            format!("{}.lock", self.work())
        }

        /// A commit holding `a.txt`, pushed to the bare repository as `refs/gate/<key>`, the back ref pointed at it as
        /// an earlier run's; its sha.
        fn snapshot(&self) -> String {
            self.snapshot_holding(&[])
        }

        /// [`Case::snapshot`], the commit also holding `files`, each a path and its text.
        fn snapshot_holding(&self, files: &[(&str, &str)]) -> String {
            let source = self.base.join("source");
            let source = source.to_str().expect("the temp folder is UTF-8");
            git(&["init", "-q", source]);
            fs::write(Path::new(source).join("a.txt"), "a\n").expect("the file is written");
            written_raw(source, files);
            git(&[
                "-C",
                source,
                "-c",
                "user.name=gate",
                "-c",
                "user.email=gate@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "snapshot",
            ]);
            git(&["-C", source, "push", "-q", &self.bare(), &format!("HEAD:refs/gate/{KEY}")]);
            let commit = git(&["-C", source, "rev-parse", "HEAD"]);
            git(&[&self.bare_dir(), "update-ref", &format!("refs/gate-back/{KEY}"), &commit]);
            commit
        }

        fn bare_dir(&self) -> String {
            format!("--git-dir={}", self.bare())
        }

        /// The back ref's commit, `None` when there is none.
        fn back(&self) -> Option<String> {
            let (said, found) = git_said(&[&self.bare_dir(), "rev-parse", "--verify", "-q", &format!("refs/gate-back/{KEY}")]);
            found.then_some(said)
        }

        /// The request word of a run checking out `snapshot`, with `extra` keys set over it, as the PC's client sends
        /// it: base64 of the JSON payload.
        fn request(&self, snapshot: &str, extra: &Value) -> String {
            let (root, work) = (self.root(), self.work());
            let mut payload = json!({
                "Key": KEY,
                "Bare": self.bare(),
                "Work": work,
                "Lock": format!("{work}.lock"),
                "Index": format!("{work}.index"),
                "OutputFolder": format!("{root}/outputs"),
                "Job": format!("gate-remote-{KEY}-0123456789ab"),
                "Nonce": NONCE,
                "Host": "mac-test",
                "Snapshot": snapshot,
                "Identity": {
                    "GIT_AUTHOR_NAME": "Box Author",
                    "GIT_AUTHOR_EMAIL": "author@example.com",
                    "GIT_COMMITTER_NAME": "Box Committer",
                    "GIT_COMMITTER_EMAIL": "committer@example.com",
                },
                "Command": ["true"],
            });
            if let (Some(object), Some(extra)) = (payload.as_object_mut(), extra.as_object()) {
                object.extend(extra.clone());
            }
            STANDARD.encode(payload.to_string())
        }

        /// Whether the work lock can be taken now, so no run holds it.
        fn lock_free(&self) -> bool {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(self.lock())
                .expect("the lock file opens");
            // SAFETY: `file` is open for the call; a lock taken is let go when it closes.
            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
        }

        /// The keys of a pair of the leaf `repo` and the sibling `lib`, whose bare repository `<root>/lib.git` is made
        /// holding a commit of `b.txt`, pushed as `refs/gate/<key>`.
        fn pair_with_lib(&self) -> Value {
            self.pair_with_lib_holding(&[])
        }

        /// [`Case::pair_with_lib`], the sibling's commit also holding `files`, each a path and its text.
        fn pair_with_lib_holding(&self, files: &[(&str, &str)]) -> Value {
            let lib_bare = format!("{}/lib.git", self.root());
            git(&["init", "--bare", "-q", &lib_bare]);
            let lib_source = self.base.join("lib-source");
            let lib_source = lib_source.to_str().expect("the temp folder is UTF-8");
            git(&["init", "-q", lib_source]);
            fs::write(Path::new(lib_source).join("b.txt"), "b\n").expect("the sibling's file is written");
            written_raw(lib_source, files);
            git(&[
                "-C",
                lib_source,
                "-c",
                "user.name=gate",
                "-c",
                "user.email=gate@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "sibling",
            ]);
            git(&["-C", lib_source, "push", "-q", &lib_bare, &format!("HEAD:refs/gate/{KEY}")]);
            let lib = git(&["-C", lib_source, "rev-parse", "HEAD"]);
            json!({ "Pair": { "Leaf": "repo", "Siblings": ["lib"] }, "SiblingSnapshots": { "lib": lib } })
        }

        /// The `box inputs` request word of `step` for this case's work folder, with `extra` keys set over it: base64 of
        /// the JSON payload.
        fn inputs_request_with(&self, step: &str, extra: &Value) -> String {
            let (root, work) = (self.root(), self.work());
            let mut payload = json!({
                "Key": KEY,
                "Bare": self.bare(),
                "Work": work,
                "Lock": format!("{work}.lock"),
                "Index": format!("{work}.index"),
                "OutputFolder": format!("{root}/outputs"),
                "Job": format!("gate-remote-{KEY}-0123456789ab"),
                "Nonce": NONCE,
                "Step": step,
            });
            if let (Some(object), Some(extra)) = (payload.as_object_mut(), extra.as_object()) {
                object.extend(extra.clone());
            }
            STANDARD.encode(payload.to_string())
        }

        /// The inputs record, `<work>.inputs`.
        fn inputs_record(&self) -> String {
            format!("{}.inputs", self.work())
        }

        /// The run left no interrupted-command record nor group record, and let its work lock go.
        fn ended_clean(&self) {
            assert!(!Path::new(&format!("{}.command", self.work())).exists(), "no .command left");
            assert!(!Path::new(&format!("{}.pgid", self.work())).exists(), "no .pgid left");
            assert!(self.lock_free(), "the work lock is free");
        }
    }

    impl Drop for Case {
        fn drop(&mut self) {
            // Best effort: a folder left behind is in the temp folder and named for this process.
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    /// Writes `files`, each a path and its text, into the repository `source` and adds every file, each as its own
    /// bytes: the repository's own attributes, which outrank every `.gitattributes`, unset every filter, so an LFS
    /// pointer is committed as its text whatever filter the builder's config names.
    fn written_raw(source: &str, files: &[(&str, &str)]) {
        for (name, text) in files {
            let path = Path::new(source).join(name);
            fs::create_dir_all(path.parent().expect("a file has a folder")).expect("the file's folder is made");
            fs::write(path, text).expect("the file is written");
        }
        let info = Path::new(source).join(".git/info");
        fs::create_dir_all(&info).expect("the repository's info folder is made");
        fs::write(info.join("attributes"), "* -filter\n").expect("the repository's attributes are written");
        git(&["-C", source, "add", "-A"]);
    }

    /// The attributes of a repo whose `.bin` files are LFS content.
    const LFS_ATTRIBUTES: &str = "*.bin filter=lfs diff=lfs merge=lfs -text\n";
    /// The content of the main repo's LFS file.
    const LFS_CONTENT: &[u8] = b"the real LFS content\n";
    /// The content of the sibling's LFS file.
    const LIB_CONTENT: &[u8] = b"the sibling's LFS content\n";

    /// The spec-v1 pointer text of the LFS object `content`, and its oid.
    fn pointer_of(content: &[u8]) -> (String, String) {
        let (oid, _) = sha256_of(content).expect("the content is hashed");
        let text = format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize {}\n", content.len());
        (text, oid)
    }

    /// The `LfsDigest` of a snapshot whose pointers name `contents`, in order: the SHA-256 of its manifest line.
    fn lfs_digest_of(contents: &[&[u8]]) -> String {
        let entries: Vec<String> = contents
            .iter()
            .map(|content| format!("{} {}", pointer_of(content).1, content.len()))
            .collect();
        sha256_of(entries.join(" ").as_bytes()).expect("the manifest is hashed").0
    }

    /// The object `content` put into the LFS store of the bare repository `bare` as a put leaves it:
    /// `lfs/objects/<aa>/<bb>/<oid>`, folders 0700 and the object 0600.
    fn stored(bare: &str, content: &[u8]) {
        let (_, oid) = pointer_of(content);
        let folder = format!("{bare}/lfs/objects/{}/{}", &oid[..2], &oid[2..4]);
        std::os::unix::fs::DirBuilderExt::mode(fs::DirBuilder::new().recursive(true), 0o700)
            .create(&folder)
            .expect("the store's folders are made");
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(format!("{folder}/{oid}"))
            .and_then(|mut file| file.write_all(content))
            .expect("the object is stored");
    }

    /// A case's snapshot holding `big.bin` as the LFS pointer of [`LFS_CONTENT`] under [`LFS_ATTRIBUTES`].
    fn lfs_snapshot(case: &Case) -> String {
        let (pointer, _) = pointer_of(LFS_CONTENT);
        case.snapshot_holding(&[(".gitattributes", LFS_ATTRIBUTES), ("big.bin", &pointer)])
    }

    /// The names left in the work root's `lfs-run`, where each run makes its scratch folder; none when no run made it.
    fn scratch_left(case: &Case) -> Vec<String> {
        match fs::read_dir(format!("{}/lfs-run", case.root())) {
            Ok(entries) => entries
                .map(|entry| entry.expect("an lfs-run entry is read").file_name().to_string_lossy().into_owned())
                .collect(),
            Err(error) => {
                assert_eq!(error.kind(), std::io::ErrorKind::NotFound, "lfs-run cannot be read: {error}");
                Vec::new()
            }
        }
    }

    /// The mode bits and link count of the object `content` in the store of the bare repository `bare`.
    fn stored_mode(bare: &str, content: &[u8]) -> (u32, u64) {
        use std::os::unix::fs::MetadataExt;
        let (_, oid) = pointer_of(content);
        let meta = fs::symlink_metadata(format!("{bare}/lfs/objects/{}/{}/{oid}", &oid[..2], &oid[2..4])).expect("the object is there");
        (meta.mode() & 0o7777, meta.nlink())
    }

    /// A run of `case` checking out `commit` with `extra` keys, read to its end.
    fn lfs_ran(case: &Case, commit: &str, extra: &Value) -> Ended {
        ran(&[], &case.request(commit, extra), Reading::All, &case.base.join("beaten"))
    }

    /// The case's run was refused `lfs` before its command, saying `why` of the work folder's LFS content.
    fn refused_lfs(case: &Case, ended: &Ended, why: &str) {
        assert_eq!(ended.status, Some(75), "{:?}", ended.err);
        assert!(ended.err_has(&refused_line(NONCE, Refusal::Lfs)), "the lfs tag: {:?}", ended.err);
        let line = format!("gate: remote lfs of work folder {KEY} is not the snapshot's: {why}");
        assert!(ended.err_texts().contains(&line.as_str()), "{line}: {:?}", ended.err);
        assert!(!ended.err_has(&started_line(NONCE)), "no command started: {:?}", ended.err);
        assert!(scratch_left(case).is_empty(), "no scratch folder is left: {:?}", scratch_left(case));
        case.ended_clean();
    }

    #[test]
    fn a_run_whose_digest_the_store_covers_checks_out_its_lfs_content() {
        let case = Case::new("lfs-covered");
        let commit = lfs_snapshot(&case);
        stored(&case.bare(), LFS_CONTENT);
        let command = json!(["/bin/sh", "-c", "cat big.bin; shasum -a 256 big.bin | cut -d ' ' -f 1"]);
        let extra = json!({ "Command": command, "LfsDigest": lfs_digest_of(&[LFS_CONTENT]) });
        let ended = lfs_ran(&case, &commit, &extra);
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        let (_, oid) = pointer_of(LFS_CONTENT);
        assert_eq!(
            texts(&ended.out),
            ["the real LFS content", oid.as_str()],
            "the command read the object's bytes"
        );
        assert_eq!(scratch_left(&case), Vec::<String>::new(), "the scratch folder is gone after the run");
        assert_eq!(case.back(), None, "the checked-out content is the snapshot's: no back commit");
        // git-lfs links the store's object into the scratch folder; the store keeps it as a put left it.
        assert_eq!(stored_mode(&case.bare(), LFS_CONTENT), (0o600, 1), "the store's object is untouched");
        case.ended_clean();
    }

    #[test]
    fn a_run_whose_digest_is_not_the_snapshot_s_is_refused_lfs() {
        let case = Case::new("lfs-other-digest");
        let commit = lfs_snapshot(&case);
        stored(&case.bare(), LFS_CONTENT);
        let sent = lfs_digest_of(&[b"other content\n"]);
        let ended = lfs_ran(&case, &commit, &json!({ "LfsDigest": sent }));
        let digest = lfs_digest_of(&[LFS_CONTENT]);
        refused_lfs(
            &case,
            &ended,
            &format!("the snapshot's LFS manifest has the digest {digest}, not the run's {sent}"),
        );
    }

    #[test]
    fn a_run_with_a_digest_and_no_pointer_in_its_snapshot_is_refused_lfs() {
        let case = Case::new("lfs-no-pointer");
        let commit = case.snapshot();
        let ended = lfs_ran(&case, &commit, &json!({ "LfsDigest": lfs_digest_of(&[LFS_CONTENT]) }));
        refused_lfs(&case, &ended, "the run sent an LfsDigest, and its snapshot holds no LFS pointer");
    }

    #[test]
    fn a_run_whose_store_lacks_an_object_is_refused_lfs() {
        let case = Case::new("lfs-lacking");
        let commit = lfs_snapshot(&case);
        let ended = lfs_ran(&case, &commit, &json!({ "LfsDigest": lfs_digest_of(&[LFS_CONTENT]) }));
        let (_, oid) = pointer_of(LFS_CONTENT);
        refused_lfs(&case, &ended, &format!("the LFS store holds no object {oid} for big.bin"));
    }

    /// A case's snapshot whose tracked attributes name the filter over `raw.bin`, committed as its own bytes: no
    /// pointer, so the PC sends no digest.
    fn raw_snapshot(case: &Case) -> String {
        case.snapshot_holding(&[(".gitattributes", LFS_ATTRIBUTES), ("raw.bin", "raw bytes\n")])
    }

    /// As the Windows box's `lfs_scratch`: a repo with no digest whose snapshot names the filter gets a scratch folder
    /// of its own, so a file committed as its own bytes under the filter checks out as those bytes.
    #[test]
    fn a_run_with_no_digest_over_a_snapshot_naming_the_filter_checks_out_its_raw_bytes() {
        let case = Case::new("lfs-raw");
        let commit = raw_snapshot(&case);
        let script = format!("cat raw.bin; ls {}/lfs-run", case.root());
        let ended = lfs_ran(&case, &commit, &json!({ "Command": ["/bin/sh", "-c", script] }));
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        let out = texts(&ended.out);
        assert_eq!(out.first(), Some(&"raw bytes"), "the file's own bytes: {out:?}");
        // The repo's own scratch folder, there while the command runs, and its lock.
        assert_eq!(out.len(), 3, "one scratch folder and its lock: {out:?}");
        let (folder, lock) = (out[1], out[2]);
        let suffix = folder.strip_prefix(&format!("{KEY}-{NONCE}-")).unwrap_or_default();
        assert!(
            suffix.len() == 16 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "{folder} ends in 16 hex digits"
        );
        assert_eq!(lock, format!("{folder}.lock"), "the folder's lock");
        assert_eq!(scratch_left(&case), Vec::<String>::new(), "the scratch folder is gone after the run");
        case.ended_clean();
    }

    /// The second run of `case`, its snapshot holding a pointer at each of `paths` under a tracked `sub/.GitAttributes`
    /// the first run left on disk, no content sent: its checkout failed saying `line`, with git's status for a failed
    /// checkout, before its command and with git-lfs never asked to fetch, the pointers removed.
    fn unsent_fails(case: &Case, paths: &[&str], line: &str) {
        let first = case.snapshot_holding(&[("sub/.GitAttributes", LFS_ATTRIBUTES)]);
        let ended = lfs_ran(case, &first, &json!({}));
        assert_eq!(ended.status, Some(0), "sub/.GitAttributes is left on disk: {:?}", ended.err);
        let (pointer, _) = pointer_of(LFS_CONTENT);
        let files: Vec<(&str, &str)> = paths.iter().map(|path| (*path, pointer.as_str())).collect();
        let second = case.snapshot_holding(&files);
        let ended = lfs_ran(case, &second, &json!({}));
        assert_eq!(ended.status, Some(128), "{:?}", ended.err);
        assert!(ended.err_texts().contains(&line), "{line}: {:?}", ended.err);
        assert!(
            !ended.err_texts().iter().any(|said| said.contains("Downloading ")),
            "git-lfs is never asked to fetch: {:?}",
            ended.err
        );
        assert!(!ended.err_has(&started_line(NONCE)), "no command started: {:?}", ended.err);
        for path in paths {
            assert!(!Path::new(&format!("{}/{path}", case.work())).exists(), "{path} is removed");
        }
        assert_eq!(scratch_left(case), Vec::<String>::new(), "no scratch folder is left");
        case.ended_clean();
    }

    /// A pointer whose content the run did not send never has git-lfs's transfer queue look for it, as on the Windows
    /// box: that queue can end before git-lfs registers its own watcher, and the checkout then waits for ever.
    #[test]
    fn a_pointer_the_run_sent_no_content_for_never_reaches_git_lfs_s_transfer_queue() {
        let case = Case::new("lfs-unsent");
        let line = "gate: remote checkout failed: sub/a.bin is an LFS pointer whose content this run did not send";
        unsent_fails(&case, &["sub/a.bin"], line);
    }

    /// Several pointers whose content the run did not send are counted, the first in git's order named, and all removed.
    #[test]
    fn two_pointers_the_run_sent_no_content_for_are_counted_and_both_removed() {
        let case = Case::new("lfs-two-unsent");
        let line = "gate: remote checkout failed: 2 files are LFS pointers whose content this run did not send, sub/a.bin among them";
        unsent_fails(&case, &["sub/b.bin", "sub/a.bin"], line);
    }

    /// Pointer text of an object no store holds.
    fn stray_pointer() -> String {
        format!("version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize 7\n", "ab".repeat(32))
    }

    /// A pointer with an extension line, which the PC's listing takes for no pointer, is one to git-lfs: with no
    /// content sent, it fails the checkout and is removed as any other.
    #[test]
    fn a_pointer_with_an_extension_line_and_no_content_sent_fails_the_checkout() {
        let case = Case::new("lfs-unsent-ext");
        let pointer = stray_pointer().replace("oid ", &format!("ext-0-case sha256:{}\noid ", "cd".repeat(32)));
        let commit = case.snapshot_holding(&[(".gitattributes", LFS_ATTRIBUTES), ("big.bin", &pointer)]);
        let ended = lfs_ran(&case, &commit, &json!({}));
        assert_eq!(ended.status, Some(128), "{:?}", ended.err);
        let line = "gate: remote checkout failed: big.bin is an LFS pointer whose content this run did not send";
        assert!(ended.err_texts().contains(&line), "{line}: {:?}", ended.err);
        assert!(!ended.err_has(&started_line(NONCE)), "no command started: {:?}", ended.err);
        assert!(!Path::new(&format!("{}/big.bin", case.work())).exists(), "the pointer is removed");
        case.ended_clean();
    }

    /// An untracked attributes file a failed command left, naming the filter over a tracked file of pointer text the
    /// snapshot gives no filter, is removed before the pointers are listed: the next run passes, the file its bytes.
    #[test]
    fn a_leftover_nested_attributes_file_over_tracked_pointer_text_does_not_fail_the_next_run() {
        let case = Case::new("lfs-leftover-nested");
        let pointer = stray_pointer();
        let commit = case.snapshot_holding(&[(".gitattributes", "*.psd filter=lfs -text\n"), ("sub/t.bin", &pointer)]);
        let first = lfs_ran(&case, &commit, &json!({}));
        assert_eq!(first.status, Some(0), "{:?}", first.err);
        let leftover = format!("{}/sub/.gitattributes", case.work());
        fs::write(&leftover, LFS_ATTRIBUTES).expect("a leftover attributes file is planted");
        let ended = lfs_ran(&case, &commit, &json!({}));
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert!(!Path::new(&leftover).exists(), "the leftover is removed");
        let kept = fs::read_to_string(format!("{}/sub/t.bin", case.work())).expect("the file is kept");
        assert_eq!(kept, pointer, "its own bytes");
        case.ended_clean();
    }

    /// Pointer text a cut-off skip checkout left, which the index holds as unchanged so no later checkout writes it
    /// again, fails a run covered for another pointer and is removed. `git update-index` of the planted text stands in
    /// for that checkout: it records the file's stat for the entry the index already holds.
    #[test]
    fn pointer_text_an_earlier_checkout_left_fails_a_run_covered_for_another_pointer() {
        let case = Case::new("lfs-left-covered");
        let ((big, _), left) = (pointer_of(LFS_CONTENT), stray_pointer());
        // The PC reads no attributes file of another letter case, so it covers big.bin alone.
        let commit = case.snapshot_holding(&[
            (".gitattributes", "/big.bin filter=lfs -text\n"),
            ("sub/.GitAttributes", LFS_ATTRIBUTES),
            ("big.bin", &big),
            ("sub/left.bin", &left),
        ]);
        stored(&case.bare(), LFS_CONTENT);
        let first = lfs_ran(&case, &commit, &json!({}));
        assert_eq!(first.status, Some(128), "nothing sent, so big.bin is removed: {:?}", first.err);
        let path = format!("{}/sub/left.bin", case.work());
        fs::write(&path, &left).expect("the pointer text is planted");
        let no_lfs = ["-c", "filter.lfs.process=", "-c", "filter.lfs.required=false"];
        git(&[&["-C", &case.work()][..], &no_lfs, &["update-index", "--", "sub/left.bin"]].concat());
        let ended = lfs_ran(&case, &commit, &json!({ "LfsDigest": lfs_digest_of(&[LFS_CONTENT]) }));
        assert_eq!(ended.status, Some(128), "{:?}", ended.err);
        let line = "gate: remote checkout failed: sub/left.bin is an LFS pointer whose content this run did not send";
        assert!(ended.err_texts().contains(&line), "{line}: {:?}", ended.err);
        assert!(!ended.err_has(&started_line(NONCE)), "no command started: {:?}", ended.err);
        assert!(!Path::new(&path).exists(), "the pointer text is removed");
        case.ended_clean();
    }

    /// A covered object whose own content is pointer text naming another object is its content, not a pointer left in
    /// place: its checkout passes.
    #[test]
    fn an_object_whose_content_is_another_object_s_pointer_text_is_checked_out() {
        let case = Case::new("lfs-pointer-content");
        let content = stray_pointer();
        let (pointer, _) = pointer_of(content.as_bytes());
        let commit = case.snapshot_holding(&[(".gitattributes", LFS_ATTRIBUTES), ("big.bin", &pointer)]);
        stored(&case.bare(), content.as_bytes());
        let ended = lfs_ran(&case, &commit, &json!({ "LfsDigest": lfs_digest_of(&[content.as_bytes()]) }));
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        let held = fs::read_to_string(format!("{}/big.bin", case.work())).expect("the file is checked out");
        assert_eq!(held, content, "the object's bytes");
        case.ended_clean();
    }

    /// A no-digest sibling whose snapshot names the filter is judged by its own snapshot: it gets a scratch folder of
    /// its own, and a file the command adds under its filter comes back in its back commit as a pointer.
    #[test]
    fn a_no_digest_sibling_naming_the_filter_brings_a_new_file_back_as_a_pointer() {
        let case = Case::new("lfs-pair-declared");
        let commit = lfs_snapshot(&case);
        stored(&case.bare(), LFS_CONTENT);
        let mut extra = case.pair_with_lib_holding(&[(".gitattributes", LFS_ATTRIBUTES), ("raw.bin", "raw bytes\n")]);
        extra["LfsDigest"] = json!(lfs_digest_of(&[LFS_CONTENT]));
        extra["Command"] = json!(["/bin/sh", "-c", "printf 'new content\\n' > ../lib/new.bin"]);
        let ended = lfs_ran(&case, &commit, &extra);
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        let lib = format!("--git-dir={}/lib.git", case.root());
        let (pointer, _) = pointer_of(b"new content\n");
        assert_eq!(
            git(&[&lib, "show", &format!("refs/gate-back/{KEY}:new.bin")]),
            pointer.trim_end(),
            "the sibling's back commit holds its pointer"
        );
        assert_eq!(scratch_left(&case), Vec::<String>::new(), "each scratch folder is gone after the run");
        case.ended_clean();
    }

    /// A file the command adds under the snapshot's filter is cleaned into the repo's scratch folder and comes back
    /// in the back commit as its pointer, as on the Windows box.
    #[test]
    fn a_run_with_no_digest_over_a_snapshot_naming_the_filter_brings_a_new_file_back_as_a_pointer() {
        let case = Case::new("lfs-raw-new");
        let commit = raw_snapshot(&case);
        let command = json!(["/bin/sh", "-c", "printf 'new content\\n' > new.bin"]);
        let ended = lfs_ran(&case, &commit, &json!({ "Command": command }));
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        let back = case.back().expect("a back commit is pushed");
        let (pointer, _) = pointer_of(b"new content\n");
        assert_eq!(
            git(&[&case.bare_dir(), "show", &format!("{back}:new.bin")]),
            pointer.trim_end(),
            "its pointer"
        );
        assert_eq!(scratch_left(&case), Vec::<String>::new(), "the scratch folder is gone after the run");
        case.ended_clean();
    }

    /// A file under attributes the snapshot does not hold, an untracked `.gitattributes` left in the work folder, finds
    /// no storage it can make: the checkout fails closed with the Windows box's line, though the store holds the object.
    #[test]
    fn a_run_with_no_digest_over_untracked_attributes_naming_the_filter_fails_closed() {
        let case = Case::new("lfs-untracked");
        let first = case.snapshot();
        let ended = lfs_ran(&case, &first, &json!({}));
        assert_eq!(ended.status, Some(0), "the work folder is made: {:?}", ended.err);
        let (pointer, _) = pointer_of(LFS_CONTENT);
        let commit = case.snapshot_holding(&[("big.bin", &pointer)]);
        // Stored, so only the storage the run pins can fail the smudge.
        stored(&case.bare(), LFS_CONTENT);
        fs::write(format!("{}/.gitattributes", case.work()), LFS_ATTRIBUTES).expect("the untracked attributes are planted");
        let ended = lfs_ran(&case, &commit, &json!({}));
        assert_eq!(ended.status, Some(128), "{:?}", ended.err);
        let line = format!("gate: remote checkout failed: {NO_STORAGE_CHECKOUT}");
        assert!(ended.err_texts().contains(&line.as_str()), "{line}: {:?}", ended.err);
        assert!(!ended.err_has(&started_line(NONCE)), "no command started: {:?}", ended.err);
        assert!(
            !Path::new(&format!("{}/.git/lfs/objects", case.work())).exists(),
            "no LFS storage made in the work folder"
        );
        assert_eq!(
            scratch_left(&case),
            Vec::<String>::new(),
            "the snapshot names no filter: no scratch folder"
        );
        case.ended_clean();
    }

    /// A scratch folder that cannot be made, `lfs-run` being a plain file, refuses the run `lfs` with the Windows box's
    /// line.
    #[test]
    fn a_run_whose_scratch_folder_cannot_be_made_is_refused_lfs() {
        let case = Case::new("lfs-no-scratch");
        let commit = lfs_snapshot(&case);
        stored(&case.bare(), LFS_CONTENT);
        fs::write(format!("{}/lfs-run", case.root()), "").expect("a file is planted at lfs-run");
        let ended = lfs_ran(&case, &commit, &json!({ "LfsDigest": lfs_digest_of(&[LFS_CONTENT]) }));
        refused_no_scratch(&case, &ended);
    }

    /// A repo with no digest whose snapshot names the filter is refused as a covered one when its scratch folder cannot
    /// be made.
    #[test]
    fn a_no_digest_run_whose_scratch_folder_cannot_be_made_is_refused_lfs() {
        let case = Case::new("lfs-raw-no-scratch");
        let commit = raw_snapshot(&case);
        fs::write(format!("{}/lfs-run", case.root()), "").expect("a file is planted at lfs-run");
        let ended = lfs_ran(&case, &commit, &json!({}));
        refused_no_scratch(&case, &ended);
    }

    /// The case's run was refused `lfs` before its command, its scratch folder not made over the plain file `lfs-run`.
    fn refused_no_scratch(case: &Case, ended: &Ended) {
        assert_eq!(ended.status, Some(75), "{:?}", ended.err);
        assert!(ended.err_has(&refused_line(NONCE, Refusal::Lfs)), "the lfs tag: {:?}", ended.err);
        let line = format!("{LFS_NO_SCRATCH}{}/lfs-run is a link or not a folder", case.root());
        assert!(ended.err_texts().contains(&line.as_str()), "{line}: {:?}", ended.err);
        assert!(!ended.err_has(&started_line(NONCE)), "no command started: {:?}", ended.err);
        case.ended_clean();
    }

    /// The pair's main repo covered; its sibling's case with `files` in its snapshot and `digest` sent for it.
    fn sibling_ran(case: &Case, files: &[(&str, &str)], digest: &str) -> Ended {
        let commit = lfs_snapshot(case);
        stored(&case.bare(), LFS_CONTENT);
        let mut extra = case.pair_with_lib_holding(files);
        extra["LfsDigest"] = json!(lfs_digest_of(&[LFS_CONTENT]));
        extra["SiblingLfsDigests"] = json!({ "lib": digest });
        lfs_ran(case, &commit, &extra)
    }

    /// A sibling whose digest is not its snapshot's is refused, its name before the reason.
    #[test]
    fn a_sibling_whose_digest_is_not_its_snapshot_s_is_refused_lfs_by_name() {
        let case = Case::new("lfs-sibling-digest");
        let (lib_pointer, _) = pointer_of(LIB_CONTENT);
        let sent = lfs_digest_of(&[b"other content\n"]);
        let ended = sibling_ran(&case, &[(".gitattributes", LFS_ATTRIBUTES), ("lib.bin", &lib_pointer)], &sent);
        let digest = lfs_digest_of(&[LIB_CONTENT]);
        refused_lfs(
            &case,
            &ended,
            &format!("lib: the snapshot's LFS manifest has the digest {digest}, not the run's {sent}"),
        );
    }

    /// A sibling sent a digest over a snapshot with no pointer is refused naming the key it came in.
    #[test]
    fn a_sibling_digest_over_a_snapshot_with_no_pointer_is_refused_lfs() {
        let case = Case::new("lfs-sibling-none");
        let ended = sibling_ran(&case, &[], &lfs_digest_of(&[LIB_CONTENT]));
        refused_lfs(
            &case,
            &ended,
            "lib: the run sent a SiblingLfsDigests entry, and its snapshot holds no LFS pointer",
        );
    }

    /// A command that adds a file under attributes of its own, with no scratch folder, fails its sync-back with the
    /// Windows box's line.
    #[test]
    fn a_file_added_under_untracked_attributes_with_no_scratch_fails_the_sync_back() {
        let case = Case::new("lfs-no-storage-add");
        let commit = case.snapshot();
        let script = format!("printf '{}' > .gitattributes; printf 'new\\n' > new.bin", LFS_ATTRIBUTES.trim_end());
        let ended = lfs_ran(&case, &commit, &json!({ "Command": ["/bin/sh", "-c", script] }));
        // A command that exited 0 whose sync-back failed ends 1, as on the Windows box.
        assert_eq!(ended.status, Some(1), "{:?}", ended.err);
        let line = format!("gate: remote sync-back failed: {NO_STORAGE_ADD}");
        assert!(ended.err_texts().contains(&line.as_str()), "{line}: {:?}", ended.err);
        assert_eq!(case.back(), None, "nothing is brought back");
        case.ended_clean();
    }

    /// A store folder above the object open to others is refused, not followed, though the object is there.
    #[test]
    fn a_run_whose_store_folder_is_open_to_others_is_refused_lfs() {
        use std::os::unix::fs::PermissionsExt;
        let case = Case::new("lfs-open-folder");
        let commit = lfs_snapshot(&case);
        stored(&case.bare(), LFS_CONTENT);
        let (_, oid) = pointer_of(LFS_CONTENT);
        let folder = format!("{}/lfs/objects/{}", case.bare(), &oid[..2]);
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o770)).expect("the folder is opened to the group");
        let ended = lfs_ran(&case, &commit, &json!({ "LfsDigest": lfs_digest_of(&[LFS_CONTENT]) }));
        refused_lfs(&case, &ended, &format!("{folder} is open to others"));
    }

    /// An object held wrongly, open to others, is not the object: the run is refused as for a missing one.
    #[test]
    fn a_run_whose_store_object_is_held_wrongly_is_refused_lfs() {
        use std::os::unix::fs::PermissionsExt;
        let case = Case::new("lfs-wrong-mode");
        let commit = lfs_snapshot(&case);
        stored(&case.bare(), LFS_CONTENT);
        let (_, oid) = pointer_of(LFS_CONTENT);
        let object = format!("{}/lfs/objects/{}/{}/{oid}", case.bare(), &oid[..2], &oid[2..4]);
        fs::set_permissions(&object, fs::Permissions::from_mode(0o644)).expect("the object's mode is changed");
        let ended = lfs_ran(&case, &commit, &json!({ "LfsDigest": lfs_digest_of(&[LFS_CONTENT]) }));
        refused_lfs(&case, &ended, &format!("the LFS store holds no object {oid} for big.bin"));
    }

    /// A snapshot whose tree names a path that is not UTF-8, made with git's plumbing, so no file system has to hold it:
    /// the listing cannot read it and fails the run with the Windows box's line.
    #[test]
    fn a_run_whose_snapshot_cannot_be_listed_fails_the_lfs_listing() {
        let case = Case::new("lfs-listing-failed");
        // The listing reads blobs only where a `.gitattributes` is in the tree.
        let script = "id=$(printf 'x\\n' | git hash-object -w --stdin) && \
             attrs=$(printf '*.bin filter=lfs\\n' | git hash-object -w --stdin) && \
             tree=$(printf '100644 blob %s\\t\\377.bin\\n100644 blob %s\\t.gitattributes\\n' \"$id\" \"$attrs\" | git mktree) && \
             commit=$(git -c user.name=gate -c user.email=gate@example.com commit-tree -m snapshot \"$tree\") && \
             git update-ref refs/gate/\"$1\" \"$commit\" && echo \"$commit\"";
        let made = Command::new("/bin/sh")
            .args(["-c", script, "sh", KEY])
            .env("GIT_DIR", case.bare())
            .stdin(Stdio::null())
            .output()
            .expect("sh starts");
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        let commit = String::from_utf8_lossy(&made.stdout).trim().to_owned();
        let ended = lfs_ran(&case, &commit, &json!({ "LfsDigest": lfs_digest_of(&[LFS_CONTENT]) }));
        assert_eq!(ended.status, Some(1), "{:?}", ended.err);
        let prefix = "gate: remote lfs listing failed: the tree holds a path that is not UTF-8: ";
        assert!(ended.err_texts().iter().any(|line| line.starts_with(prefix)), "{prefix}: {:?}", ended.err);
        assert!(!ended.err_has(&started_line(NONCE)), "no command started: {:?}", ended.err);
        assert!(scratch_left(&case).is_empty(), "no scratch folder is left");
        case.ended_clean();
    }

    /// A `GIT_LFS_*` variable in the box's own environment reaches no git step: the checkout still smudges.
    #[test]
    fn a_covered_run_ignores_a_git_lfs_variable_in_the_box_s_environment() {
        let case = Case::new("lfs-scrubbed");
        let commit = lfs_snapshot(&case);
        stored(&case.bare(), LFS_CONTENT);
        let extra = json!({ "Command": ["/bin/cat", "big.bin"], "LfsDigest": lfs_digest_of(&[LFS_CONTENT]) });
        let request = case.request(&commit, &extra);
        let env = [("GIT_LFS_SKIP_SMUDGE", "1")];
        let ended = ran_in_env(&[], &request, Reading::All, &case.base.join("beaten"), None, &env);
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(texts(&ended.out), ["the real LFS content"], "the content, not its pointer");
        case.ended_clean();
    }

    /// The command of a covered run, `perl` trying the store's lock exclusively, without waiting.
    fn store_lock_tried(case: &Case) -> Value {
        let perl = concat!(
            "use Fcntl \":flock\"; open my $f, \"<\", shift or die; ",
            "print flock($f, LOCK_EX|LOCK_NB) ? \"got\\n\" : \"held\\n\""
        );
        let script = format!("perl -e '{perl}' {}/lfs.lock", case.bare());
        json!(["/bin/sh", "-c", script])
    }

    /// The run holds its store's lock through its command, so a deleter taking it exclusively waits, and lets it go
    /// once the run ends.
    #[test]
    fn a_covered_run_holds_its_store_lock_through_its_command_and_lets_it_go_after() {
        let case = Case::new("lfs-store-lock");
        let commit = lfs_snapshot(&case);
        stored(&case.bare(), LFS_CONTENT);
        let extra = json!({ "Command": store_lock_tried(&case), "LfsDigest": lfs_digest_of(&[LFS_CONTENT]) });
        let ended = lfs_ran(&case, &commit, &extra);
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(texts(&ended.out), ["held"], "the run holds the store's lock while its command runs");
        let file = fs::File::open(format!("{}/lfs.lock", case.bare())).expect("the store lock opens");
        // SAFETY: `file` is open for the call; a lock taken is let go when it closes.
        let free = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 };
        assert!(free, "the run let the store's lock go");
        case.ended_clean();
    }

    /// A covered file the command rewrites is cleaned into the run's scratch folder and comes back as the pointer of
    /// its new content, which is in neither the store nor a scratch folder left behind.
    #[test]
    fn a_covered_file_the_command_rewrites_comes_back_as_its_new_pointer() {
        let case = Case::new("lfs-rewritten");
        let commit = lfs_snapshot(&case);
        stored(&case.bare(), LFS_CONTENT);
        let command = json!(["/bin/sh", "-c", "printf 'rewritten content\\n' > big.bin"]);
        let ended = lfs_ran(&case, &commit, &json!({ "Command": command, "LfsDigest": lfs_digest_of(&[LFS_CONTENT]) }));
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        let back = case.back().expect("a back commit is pushed");
        let (pointer, oid) = pointer_of(b"rewritten content\n");
        assert_eq!(
            git(&[&case.bare_dir(), "show", &format!("{back}:big.bin")]),
            pointer.trim_end(),
            "its new pointer"
        );
        assert_eq!(scratch_left(&case), Vec::<String>::new(), "the scratch folder is gone after the run");
        let object = format!("{}/lfs/objects/{}/{}/{oid}", case.bare(), &oid[..2], &oid[2..4]);
        assert!(!Path::new(&object).exists(), "the new object is not put into the store");
        case.ended_clean();
    }

    #[test]
    fn a_sibling_pair_s_run_checks_out_both_repos_lfs_content() {
        let case = Case::new("lfs-pair");
        let commit = lfs_snapshot(&case);
        stored(&case.bare(), LFS_CONTENT);
        let (lib_pointer, _) = pointer_of(LIB_CONTENT);
        let mut extra = case.pair_with_lib_holding(&[(".gitattributes", LFS_ATTRIBUTES), ("lib.bin", &lib_pointer)]);
        stored(&format!("{}/lib.git", case.root()), LIB_CONTENT);
        extra["Command"] = json!(["/bin/sh", "-c", "cat big.bin ../lib/lib.bin"]);
        extra["LfsDigest"] = json!(lfs_digest_of(&[LFS_CONTENT]));
        extra["SiblingLfsDigests"] = json!({ "lib": lfs_digest_of(&[LIB_CONTENT]) });
        let ended = lfs_ran(&case, &commit, &extra);
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(
            texts(&ended.out),
            ["the real LFS content", "the sibling's LFS content"],
            "both repos' content checked out"
        );
        assert_eq!(scratch_left(&case), Vec::<String>::new(), "each scratch folder is gone after the run");
        case.ended_clean();
    }

    /// How a case reads the box's output.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Reading {
        /// Every line, to the end.
        All,
        /// Until the start marker and then the spawn line of the command's leader, then both streams closed: a client
        /// gone while its command runs.
        CloseAfterStart,
    }

    /// What a run said and how it ended.
    struct Ended {
        status: Option<i32>,
        out: Vec<String>,
        err: Vec<String>,
    }

    impl Ended {
        fn err_has(&self, wanted: &str) -> bool {
            self.err.iter().any(|line| line == wanted)
        }

        fn adjusted(&self) -> bool {
            let prefix = adjusted_prefix(NONCE);
            self.err.iter().any(|line| line.starts_with(&prefix))
        }

        /// Each line said on stderr, unstamped.
        fn err_texts(&self) -> Vec<&str> {
            texts(&self.err)
        }

        /// Checks every protocol line the run said, on either stream, is bare, written as it is with no stamp, but the
        /// checkout's lines, which are stamped on the box's clock and tagged `gat`.
        fn protocol_bare(&self) {
            for line in self.out.iter().chain(&self.err) {
                let read = unstamped(line);
                if read.text.starts_with("gate-remote-checkout: ") {
                    assert_eq!(read.tag, Some(Tag::Gat), "a checkout line is stamped on the box's clock: {line}");
                } else if read.text.starts_with("gate-remote-") {
                    assert_eq!(read.stamp, None, "a protocol line is never stamped: {line}");
                }
            }
        }

        /// The index and the text of each process line said on stderr, in order, unstamped.
        fn process_lines(&self) -> Vec<(usize, &str)> {
            self.err
                .iter()
                .enumerate()
                .filter_map(|(at, line)| {
                    let read = unstamped(line);
                    (read.tag == Some(Tag::Gat) && gate_wire::stamp::is_process_line(read.text)).then_some((at, read.text))
                })
                .collect()
        }
    }

    /// The text of each of `lines`, unstamped.
    fn texts(lines: &[String]) -> Vec<&str> {
        lines.iter().map(|line| unstamped(line).text).collect()
    }

    /// The value of the word `key=<value>` in `text`.
    fn word<'a>(text: &'a str, key: &str) -> Option<&'a str> {
        text.split(' ').find_map(|word| word.strip_prefix(key)?.strip_prefix('='))
    }

    /// Whether `line` is the spawn line of a leader the box `box_pid` started, `spawn pid=<leader> ppid=<box_pid> …`,
    /// which the box says as soon as the command has started.
    fn leader_spawned(line: &str, box_pid: u32) -> bool {
        let read = unstamped(line);
        read.tag == Some(Tag::Gat) && read.text.starts_with("spawn pid=") && word(read.text, "ppid") == Some(box_pid.to_string().as_str())
    }

    /// Starts `gate-box box --test-heartbeat-ms 50 --test-box-sample-ms 50 <seams> run --stdin`, the sample period the
    /// one `seams` gives when they give one, writes `request` on
    /// its stdin, and reads it as `reading` says until it ends ([`Reading::CloseAfterStart`] closes once the leader's
    /// spawn line follows the start marker). Once the start marker and then a heartbeat were read, `beaten` is made,
    /// and once the spawn line of a process other than the leader was, `beaten` with the extension `joined`: a command can
    /// wait on either.
    fn ran(seams: &[&str], request: &str, reading: Reading, beaten: &Path) -> Ended {
        ran_in(seams, request, reading, beaten, None)
    }

    /// [`ran`], the box's `SHELL`, which its login `PATH` is read from, set to `shell` when one is given.
    fn ran_in(seams: &[&str], request: &str, reading: Reading, beaten: &Path, shell: Option<&Path>) -> Ended {
        ran_in_env(seams, request, reading, beaten, shell, &[])
    }

    /// [`ran_in`], the variables `env` set in the box's own environment.
    fn ran_in_env(seams: &[&str], request: &str, reading: Reading, beaten: &Path, shell: Option<&Path>, env: &[(&str, &str)]) -> Ended {
        let mut command = Command::new(env!("CARGO_BIN_EXE_gate-box"));
        if let Some(shell) = shell {
            command.env("SHELL", shell);
        }
        command.envs(env.iter().copied());
        ran_as(command, seams, request, reading, beaten)
    }

    /// [`ran`], the box started as `command`, which names its program and what it inherits.
    fn ran_as(mut command: Command, seams: &[&str], request: &str, reading: Reading, beaten: &Path) -> Ended {
        let mut words = vec!["box", "--test-heartbeat-ms", "50"];
        // A case that gives its own sample period has it in place of the 50 ms one, as the box refuses a seam twice.
        if !seams.contains(&"--test-box-sample-ms") {
            words.extend(["--test-box-sample-ms", "50"]);
        }
        words.extend(seams);
        words.extend(["run", "--stdin"]);
        let mut child: Child = command
            .args(&words)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("gate-box starts");
        let box_pid = child.id();
        let mut stdin = child.stdin.take().expect("stdin is piped");
        stdin.write_all(format!("{request}\n").as_bytes()).expect("the request is written");
        drop(stdin);
        let stdout = child.stdout.take().expect("stdout is piped");
        let stderr = child.stderr.take().expect("stderr is piped");
        let stop = Arc::new(AtomicBool::new(false));
        let out_stop = Arc::clone(&stop);
        let out = thread::spawn(move || lines_of(stdout, reading, &out_stop));
        let beaten = beaten.to_owned();
        let err = thread::spawn(move || {
            let mut said = Vec::new();
            let marker = started_line(NONCE);
            let mut started = false;
            let mut reader = BufReader::new(stderr);
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|read| read > 0) {
                let text = line.trim_end_matches('\n').to_owned();
                line.clear();
                started |= text == marker;
                let beat = text.starts_with("gate-remote-heartbeat:") && started;
                let spawned = started && leader_spawned(&text, box_pid);
                let joined = started && !spawned && unstamped(&text).text.starts_with("spawn pid=") && word(&text, "ppid").is_some();
                said.push(text);
                if beat && !beaten.exists() {
                    fs::write(&beaten, "").expect("the beaten marker is made");
                }
                if joined {
                    fs::write(beaten.with_extension("joined"), "").expect("the joined marker is made");
                }
                // No beat is waited for: once the heartbeat watches the command, an idle one earns none.
                if spawned && reading == Reading::CloseAfterStart {
                    stop.store(true, Ordering::SeqCst);
                    break;
                }
            }
            said
        });
        let out = out.join().expect("the stdout reader ends");
        let err = err.join().expect("the stderr reader ends");
        let status = child.wait().expect("gate-box is waited for").code();
        Ended { status, out, err }
    }

    /// How long a reader watching for a stop waits for bytes before it looks at the stop again.
    const READ_SLICE_MS: i32 = 20;

    /// The lines of `pipe`, read to its end; in [`Reading::CloseAfterStart`], until `stop` is set, when the reader
    /// stops and drops the pipe as a client that hung up drops both.
    fn lines_of(pipe: impl Read + AsRawFd, reading: Reading, stop: &AtomicBool) -> Vec<String> {
        let mut reader = BufReader::new(pipe);
        let mut said = Vec::new();
        let mut line = String::new();
        loop {
            if reading == Reading::CloseAfterStart {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                if !readable(reader.get_ref()) {
                    continue;
                }
            }
            match reader.read_line(&mut line) {
                Ok(read) if read > 0 => {
                    said.push(line.trim_end_matches('\n').to_owned());
                    line.clear();
                }
                _ => break,
            }
        }
        said
    }

    /// Whether `pipe` has bytes to read within a slice of the clock, so a reader watching for a stop never waits on a
    /// pipe that stays quiet; a broken pipe reads as ready, its read being what fails.
    fn readable(pipe: &impl AsRawFd) -> bool {
        let mut polled = libc::pollfd {
            fd: pipe.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `polled` is one `pollfd` that lives across the call, and its count is passed with it.
        unsafe { libc::poll(&raw mut polled, 1, READ_SLICE_MS) != 0 }
    }

    /// A command that runs `script`, then waits until `beaten` is made, so a heartbeat is read while it runs.
    fn waits_for_a_beat(script: &str, beaten: &Path) -> Value {
        json!(["/bin/sh", "-c", format!("{script}; {}", waits_for_file(beaten))])
    }

    /// A shell loop that waits until `file` is made. It also ends, with exit 1, once `file`'s folder is gone or past
    /// 6000 looks 50 ms apart (300 s, a hang guard below the suite's, not a timing), so a case dropped or killed while
    /// its command waits leaves no shell polling behind it.
    fn waits_for_file(file: &Path) -> String {
        let folder = file.parent().expect("a case file lies in a folder");
        format!(
            "i=0; while [ ! -e '{}' ]; do [ -d '{}' ] || exit 1; i=$((i+1)); \
             if [ $i -gt 6000 ]; then echo 'never saw {}' >&2; exit 1; fi; sleep 0.05; done",
            file.display(),
            folder.display(),
            file.display()
        )
    }

    #[test]
    fn a_run_says_its_start_before_the_commands_output_and_beats_while_it_runs() {
        let case = Case::new("beats");
        let commit = case.snapshot();
        let beaten = case.base.join("beaten");
        let command = waits_for_a_beat("echo hi; echo there >&2", &beaten);
        let ended = ran(
            &[],
            &case.request(&commit, &json!({"Command": command, "Timeout": 3600})),
            Reading::All,
            &beaten,
        );
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(texts(&ended.out), ["hi"], "the command's output");
        let marker = started_line(NONCE);
        let none = back_none_line(NONCE);
        let err = ended.err_texts();
        let started = err.iter().position(|line| *line == marker).expect("the start marker on standard error");
        let there = err
            .iter()
            .position(|line| *line == "there")
            .expect("the command's line on standard error");
        assert!(
            started < there,
            "the start marker before the command's line on the one pipe that says both: {:?}",
            ended.err
        );
        ended.protocol_bare();
        assert!(beaten.exists(), "a heartbeat was read after the start marker: {:?}", ended.err);
        assert!(ended.adjusted(), "the adjusted line: {:?}", ended.err);
        // The login shell's PATH has a wall-clock bound a busy Mac can cross, which only notes it.
        let unread_path = "gate: remote path: could not read the login shell's PATH";
        assert!(
            !ended
                .err_texts()
                .iter()
                .any(|line| line.starts_with("gate: ") && !line.starts_with(unread_path) && *line != none.as_str()),
            "no gate line but the one saying nothing changed: {:?}",
            ended.err
        );
        assert_eq!(
            ended.err_texts().iter().filter(|line| **line == none.as_str()).count(),
            1,
            "the box says the command changed nothing: {:?}",
            ended.err
        );
        assert_eq!(case.back(), None, "nothing changed, so the earlier back ref is gone and none is pushed");
        case.ended_clean();
    }

    #[test]
    fn a_run_that_changes_the_tree_pushes_a_back_commit_parented_on_the_snapshot() {
        let case = Case::new("changes");
        let commit = case.snapshot();
        let request = case.request(&commit, &json!({"Command": ["/bin/sh", "-c", "echo new > new.txt"]}));
        let ended = ran(&[], &request, Reading::All, &case.base.join("beaten"));
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        let back = case.back().expect("a back commit is pushed");
        assert_ne!(back, commit);
        let shown = git(&[&case.bare_dir(), "show", "-s", "--format=%P|%an|%cn|%s", &back]);
        assert_eq!(shown, format!("{commit}|Box Author|Box Committer|gate-remote back"));
        assert_eq!(git(&[&case.bare_dir(), "show", &format!("{back}:new.txt")]), "new");
        case.ended_clean();
    }

    #[test]
    fn the_command_makes_files_under_a_022_umask_while_the_box_s_git_makes_its_own_private() {
        let case = Case::new("umask");
        let commit = case.snapshot();
        let request = case.request(&commit, &json!({"Command": ["/bin/sh", "-c", "echo x > made.txt"]}));
        let ended = ran(&[], &request, Reading::All, &case.base.join("beaten"));
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        let mode = |path: String| std::os::unix::fs::MetadataExt::mode(&fs::symlink_metadata(&path).expect("it is looked at")) & 0o777;
        assert_eq!(mode(format!("{}/made.txt", case.work())), 0o644, "the command's file");
        assert_eq!(
            mode(format!("{}/.git/config", case.work())),
            0o600,
            "the fresh tree's config, made by the box's git"
        );
    }

    #[test]
    fn a_tracked_file_the_checkout_writes_is_readable_as_on_the_pc() {
        let case = Case::new("checkout-umask");
        let commit = case.snapshot();
        let ended = ran(&[], &case.request(&commit, &json!({})), Reading::All, &case.base.join("beaten"));
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        let looked = fs::symlink_metadata(format!("{}/a.txt", case.work())).expect("the tracked file is looked at");
        assert_eq!(std::os::unix::fs::MetadataExt::mode(&looked) & 0o777, 0o644, "the checkout's file");
    }

    #[test]
    fn a_run_that_changes_nothing_pushes_no_back_ref() {
        let case = Case::new("unchanged");
        let commit = case.snapshot();
        let ended = ran(&[], &case.request(&commit, &json!({})), Reading::All, &case.base.join("beaten"));
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(case.back(), None, "the earlier back ref is deleted and none pushed");
        case.ended_clean();
    }

    /// This box's clear deletes no file, so it takes `SpareFolders` and does nothing with it: a run that carries it
    /// ends as one without.
    #[test]
    fn a_request_with_spare_folders_runs_normally() {
        let case = Case::new("spare-folders");
        let commit = case.snapshot();
        let run = |extra: &Value| ran(&[], &case.request(&commit, extra), Reading::All, &case.base.join("beaten"));
        let command = json!(["/bin/sh", "-c", "echo ran"]);

        let without = run(&json!({ "Command": command }));
        let with = run(&json!({ "Command": command, "SpareFolders": [".tmp/sweep-logs", "logs"] }));

        assert_eq!(without.status, Some(0), "{:?}", without.err);
        assert_eq!(with.status, Some(0), "{:?}", with.err);
        assert_eq!(texts(&with.out), texts(&without.out), "the same output");
        assert!(with.err_has(&started_line(NONCE)), "the start marker on standard error: {:?}", with.err);
        case.ended_clean();
    }

    #[test]
    fn a_pair_run_runs_in_the_main_tree_and_reads_its_sibling_beside_it() {
        let case = Case::new("pair");
        let commit = case.snapshot();
        let lib_bare = format!("{}/lib.git", case.root());
        let mut extra = case.pair_with_lib();
        extra["Command"] = json!(["/bin/sh", "-c", "cat a.txt ../lib/b.txt; echo c > c.txt; echo d > ../lib/d.txt"]);
        let ended = ran(&[], &case.request(&commit, &extra), Reading::All, &case.base.join("beaten"));
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(texts(&ended.out), ["a", "b"], "the command ran in the main tree, its sibling beside it");
        assert!(ended.err_has(&started_line(NONCE)), "the start marker on standard error: {:?}", ended.err);
        let main_back = case.back().expect("the main repo's back ref is pushed");
        let (lib_back, found) = git_said(&[
            &format!("--git-dir={lib_bare}"),
            "rev-parse",
            "--verify",
            "-q",
            &format!("refs/gate-back/{KEY}"),
        ]);
        assert!(found, "the sibling's back ref is pushed: {:?}", ended.err);
        let line = format!("gate: remote back commits: repo {main_back}, lib {lib_back}");
        assert_eq!(
            ended
                .err_texts()
                .into_iter()
                .filter(|said| said.starts_with("gate: remote back commits:"))
                .collect::<Vec<_>>(),
            [line.as_str()],
            "one line names both back commits: {:?}",
            ended.err
        );
        case.ended_clean();
    }

    #[test]
    fn a_command_that_exits_nonzero_still_syncs_back() {
        let case = Case::new("nonzero");
        let commit = case.snapshot();
        let request = case.request(&commit, &json!({"Command": ["/bin/sh", "-c", "echo y > y.txt; exit 3"]}));
        let ended = ran(&[], &request, Reading::All, &case.base.join("beaten"));
        assert_eq!(ended.status, Some(3), "{:?}", ended.err);
        let back = case.back().expect("a back commit is pushed");
        assert_eq!(git(&[&case.bare_dir(), "show", &format!("{back}:y.txt")]), "y");
        case.ended_clean();
    }

    #[test]
    fn a_run_s_command_has_a_short_tmpdir_of_its_own_which_is_gone_after_the_run() {
        let case = Case::new("tmpdir");
        let commit = case.snapshot();
        let script = "printf '%s\\n' \"$TMPDIR\"; test -d \"$TMPDIR\" || exit 9; touch \"$TMPDIR/left\"";
        let request = case.request(&commit, &json!({"Command": ["/bin/sh", "-c", script]}));
        let ended = ran(&[], &request, Reading::All, &case.base.join("beaten"));
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(ended.out.len(), 1, "the TMPDIR: {:?}", ended.out);
        assert!(ended.err_has(&started_line(NONCE)), "the start marker on standard error: {:?}", ended.err);
        let tmpdir = ended.out.last().map(|line| unstamped(line).text).expect("the command said its TMPDIR");
        assert!(tmpdir.starts_with("/tmp/gate.") && tmpdir.ends_with('/') && tmpdir.len() < 38, "{tmpdir}");
        assert!(!Path::new(tmpdir).exists(), "the run's temp folder is gone: {tmpdir}");
        case.ended_clean();
    }

    #[test]
    fn two_runs_of_one_root_share_a_nuget_scratch_folder_that_outlives_them() {
        let case = Case::new("nuget-scratch");
        let commit = case.snapshot();
        let script = "printf '%s\\n' \"$NUGET_SCRATCH\" \"$TMPDIR\"";
        let request = case.request(&commit, &json!({"Command": ["/bin/sh", "-c", script]}));
        let shared = format!("{}/nuget-scratch", case.root());
        let mut tmpdirs = Vec::new();
        for _ in 0..2 {
            let ended = ran(&[], &request, Reading::All, &case.base.join("beaten"));
            assert_eq!(ended.status, Some(0), "{:?}", ended.err);
            let said = texts(&ended.out);
            assert_eq!(said.len(), 2, "the NUGET_SCRATCH and the TMPDIR: {:?}", ended.out);
            assert_eq!(said[0], shared, "the builder-wide folder: {:?}", ended.err);
            assert!(!Path::new(said[0]).starts_with(said[1]), "outside the run's TMPDIR: {said:?}");
            tmpdirs.push(said[1].to_owned());
            case.ended_clean();
        }
        assert_ne!(tmpdirs[0], tmpdirs[1], "each run has a TMPDIR of its own");
        let folder = fs::symlink_metadata(&shared).expect("the folder outlives both runs");
        let root = fs::symlink_metadata(case.root()).expect("the root is there");
        assert!(folder.is_dir(), "a folder, not a link");
        assert_eq!(folder.uid(), root.uid(), "the box user's own");
        assert_eq!(folder.mode() & 0o7777, 0o700, "private to its owner");
    }

    /// A run of `case`, of a pair when `pair`, whose `<root>/nuget-scratch` `plant` made is refused `layout` before its
    /// command, saying it is not the box user's own folder.
    fn refused_nuget_scratch(case: &Case, pair: bool, plant: fn(&str)) {
        let commit = case.snapshot();
        let shared = format!("{}/nuget-scratch", case.root());
        plant(&shared);
        let ran_mark = case.base.join("command-ran");
        let mut keys = if pair { case.pair_with_lib() } else { json!({}) };
        keys["Command"] = json!(["/usr/bin/touch", ran_mark]);
        let ended = ran(&[], &case.request(&commit, &keys), Reading::All, &case.base.join("beaten"));
        assert_eq!(ended.status, Some(75), "{:?}", ended.err);
        let tag = ended.err.iter().position(|line| *line == refused_line(NONCE, Refusal::Layout));
        let line = format!("gate: remote could not make the NuGet scratch folder: {shared} is not the box user's own folder at mode 0700");
        assert!(
            tag.is_some_and(|tag| ended.err_texts().get(tag + 1) == Some(&line.as_str())),
            "the layout tag, then {line}: {:?}",
            ended.err
        );
        assert!(
            !ended.err_texts().contains(&gate_wire::BACK_COMMITS_FAILED),
            "a refusal says nothing of back commits: {:?}",
            ended.err
        );
        assert!(!ended.err_has(&started_line(NONCE)), "no start marker: {:?}", ended.err);
        assert!(!ran_mark.exists(), "the command never ran: {:?}", ended.err);
        case.ended_clean();
    }

    /// The mode of what is at `path`, looked at as itself.
    fn mode_at(path: &str) -> u32 {
        fs::symlink_metadata(path).expect("the path is looked at").mode() & 0o7777
    }

    /// Makes the folder `path` at mode 0755, as `NuGet` makes its scratch folder again after a clear, a lock file in it.
    fn cleared_nuget_scratch(path: &str) {
        fs::create_dir_all(format!("{path}/lock")).expect("the folder is made");
        fs::write(format!("{path}/lock/held"), "kept").expect("the lock file is written");
        fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).expect("it is opened to others");
    }

    #[test]
    fn a_nuget_scratch_that_is_not_the_box_user_s_folder_refuses_the_run() {
        let file: fn(&str) = |path| fs::write(path, "").expect("a file is put at the folder's name");
        let link: fn(&str) = |path| {
            let target = format!("{path}-target");
            cleared_nuget_scratch(&target);
            std::os::unix::fs::symlink(target, path).expect("the link is made");
        };
        for pair in [false, true] {
            refused_nuget_scratch(&Case::new(&format!("nuget-scratch-file-{pair}")), pair, file);
            let case = Case::new(&format!("nuget-scratch-link-{pair}"));
            refused_nuget_scratch(&case, pair, link);
            let target = format!("{}/nuget-scratch-target", case.root());
            assert_eq!(mode_at(&target), 0o755, "the link's target keeps its mode");
        }
    }

    #[test]
    fn a_nuget_scratch_of_the_box_user_s_at_another_mode_is_set_back_to_0700_and_the_run_goes_on() {
        let case = Case::new("nuget-scratch-loose");
        let commit = case.snapshot();
        let shared = format!("{}/nuget-scratch", case.root());
        cleared_nuget_scratch(&shared);
        let ended = ran(&[], &case.request(&commit, &json!({})), Reading::All, &case.base.join("beaten"));
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(mode_at(&shared), 0o700, "private to its owner again");
        let kept = fs::read_to_string(format!("{shared}/lock/held")).expect("the lock file is kept");
        assert_eq!(kept, "kept", "the lock file is as it was");
        case.ended_clean();
    }

    /// A command that says its ceiling reading: the variable's value and then the file's text, or `unset` when the
    /// variable is empty.
    const SAYS_ITS_CEILING: &str = concat!(
        "if [ -z \"$GATE_CEILING_FILE\" ]; then echo unset; exit 0; fi; ",
        "printf '%s\\n' \"$GATE_CEILING_FILE\"; cat \"$GATE_CEILING_FILE\" || exit 9; echo"
    );

    /// The reading a run of [`SAYS_ITS_CEILING`] said: the variable's value and the file's text, read as JSON.
    fn said_reading(ended: &Ended) -> (String, Value) {
        let said = texts(&ended.out);
        assert_eq!(said.len(), 2, "the path and the reading: {:?} {:?}", ended.out, ended.err);
        let reading = serde_json::from_str(said[1]).expect("the reading is JSON");
        (said[0].to_owned(), reading)
    }

    #[test]
    fn a_run_with_a_timeout_tells_its_command_its_ceiling_file() {
        let case = Case::new("ceiling-file");
        let commit = case.snapshot();
        let request = case.request(&commit, &json!({"Command": ["/bin/sh", "-c", SAYS_ITS_CEILING], "Timeout": 3600}));
        let ended = ran(&[], &request, Reading::All, &case.base.join("beaten"));
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        let (path, reading) = said_reading(&ended);
        assert_eq!(path, format!("{}.ceiling", case.work()), "beside the work folder");
        assert_eq!(reading["v"], json!(1), "{reading}");
        assert_eq!(reading["ceiling_s"], json!(3600), "{reading}");
        assert!(reading["adjusted_s"].is_number(), "seconds counted while the sampler reads: {reading}");
        case.ended_clean();
    }

    #[test]
    fn a_run_s_ceiling_file_is_gone_when_the_command_ends() {
        let case = Case::new("ceiling-gone");
        let commit = case.snapshot();
        let request = case.request(&commit, &json!({"Command": ["/bin/sh", "-c", SAYS_ITS_CEILING], "Timeout": 3600}));
        let ended = ran(&[], &request, Reading::All, &case.base.join("beaten"));
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        let (path, _) = said_reading(&ended);
        assert!(!Path::new(&path).exists(), "the reading is removed once the command ended: {path}");
        case.ended_clean();
    }

    #[test]
    fn a_run_without_a_timeout_gives_its_command_no_ceiling_file() {
        let case = Case::new("ceiling-none");
        let commit = case.snapshot();
        let request = case.request(&commit, &json!({"Command": ["/bin/sh", "-c", SAYS_ITS_CEILING]}));
        let ended = ran(&[], &request, Reading::All, &case.base.join("beaten"));
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(texts(&ended.out), ["unset"], "{:?}", ended.err);
        assert!(!Path::new(&format!("{}.ceiling", case.work())).exists(), "no reading written");
        case.ended_clean();
    }

    /// A command that waits for its ceiling reading to say `null` and then says it as [`SAYS_ITS_CEILING`] does; past
    /// 6000 looks 50 ms apart (300 s, a hang guard below the suite's, not a timing) it says `never read null` on
    /// standard error and exits 1.
    const SAYS_ITS_NULL_CEILING: &str = concat!(
        "i=0; until grep -q null \"$GATE_CEILING_FILE\" 2>/dev/null; do ",
        "i=$((i+1)); if [ $i -gt 6000 ]; then echo 'never read null' >&2; exit 1; fi; sleep 0.05; done; ",
        "printf '%s\\n' \"$GATE_CEILING_FILE\"; cat \"$GATE_CEILING_FILE\" || exit 9; echo"
    );

    #[test]
    fn a_run_whose_sampler_fails_writes_null_adjusted_seconds() {
        let case = Case::new("ceiling-null");
        let commit = case.snapshot();
        let request = case.request(&commit, &json!({"Command": ["/bin/sh", "-c", SAYS_ITS_NULL_CEILING], "Timeout": 3600}));
        let ended = ran(&["--test-box-sampler-fail", "true"], &request, Reading::All, &case.base.join("beaten"));
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        let (_, reading) = said_reading(&ended);
        assert_eq!(reading["ceiling_s"], json!(3600), "{reading}");
        assert_eq!(reading["adjusted_s"], Value::Null, "{reading}");
        case.ended_clean();
    }

    #[test]
    fn a_run_whose_first_sample_fails_writes_null_adjusted_seconds_at_once() {
        let case = Case::new("ceiling-null-first");
        let commit = case.snapshot();
        let request = case.request(&commit, &json!({"Command": ["/bin/sh", "-c", SAYS_ITS_NULL_CEILING], "Timeout": 3600}));
        // No periodic sample comes within the case, so only the failed first read can write the null.
        let seams = ["--test-box-sample-ms", "600000", "--test-box-sampler-fail", "true"];
        let ended = ran(&seams, &request, Reading::All, &case.base.join("beaten"));
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        let (_, reading) = said_reading(&ended);
        assert_eq!(reading["ceiling_s"], json!(3600), "{reading}");
        assert_eq!(reading["adjusted_s"], Value::Null, "{reading}");
        case.ended_clean();
    }

    #[test]
    fn a_failing_sampler_says_no_adjusted_line() {
        let case = Case::new("sampler-fail");
        let commit = case.snapshot();
        let request = case.request(&commit, &json!({"Timeout": 3600}));
        let ended = ran(&["--test-box-sampler-fail", "true"], &request, Reading::All, &case.base.join("beaten"));
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert!(ended.err_texts().iter().any(|line| line.starts_with(SAMPLER_FAILED)), "{:?}", ended.err);
        assert!(!ended.adjusted(), "no adjusted line: {:?}", ended.err);
        case.ended_clean();
    }

    #[test]
    fn a_command_past_its_ceiling_ends_124_with_the_tag_and_no_back_ref() {
        let case = Case::new("ceiling");
        let commit = case.snapshot();
        let request = case.request(&commit, &json!({"Command": ["/bin/sh", "-c", "echo x > x.txt; sleep 600"], "Timeout": 1}));
        // The whole machine free, so the ceiling's clock runs with wall time however loaded the machine is.
        let ended = ran(&["--test-box-free-percent", "100"], &request, Reading::All, &case.base.join("beaten"));
        assert_eq!(ended.status, Some(124), "{:?}", ended.err);
        assert!(ended.err_has(&killed_line(NONCE, BoxKill::TimedOut)), "{:?}", ended.err);
        ended.protocol_bare();
        assert_eq!(case.back(), None, "no back commit, and the earlier back ref is deleted");
        assert!(!Path::new(&format!("{}.pgid", case.work())).exists(), "no .pgid left");
        assert!(case.lock_free(), "the work lock is free");
    }

    /// How long a kill case runs its command again while each run is killed before its command marked, as the gate
    /// suite's own guard of that name allows.
    const MARKED_BEFORE_THE_KILL_GUARD: std::time::Duration = std::time::Duration::from_secs(300);

    /// The run, under the box seams `seams`, of a command that writes `bin/x.txt` and the dump `.tmp/dumps/a.dmp`,
    /// then marks `marked.txt` and sleeps past its 1 s ceiling: its case and how it ended, from the first run whose
    /// command marked before the box killed it. A command starved past its ceiling before it marked wrote nothing to
    /// pack, which proves nothing of the pack, so such a run is followed by a fresh one, up to the guard. A run that did
    /// not end 124 is returned at once, so the caller's asserts fail with its own output.
    fn killed_after_its_mark(name: &str, seams: &[&str]) -> (Case, Ended) {
        let guard = std::time::Instant::now() + MARKED_BEFORE_THE_KILL_GUARD;
        let mut attempts = 0;
        loop {
            attempts += 1;
            let case = Case::new(name);
            let commit = case.snapshot_holding(&[(".gitignore", "bin/\n.tmp/\n")]);
            let script = "mkdir -p bin .tmp/dumps && echo x > bin/x.txt && echo d > .tmp/dumps/a.dmp && touch marked.txt; sleep 600";
            let keys = json!({
                "Command": ["/bin/sh", "-c", script],
                "Timeout": 1,
                "Outputs": ["bin/**"],
                "FailureOutputs": [".tmp/dumps/**"],
            });
            let request = case.outputs_request(&commit, &keys, &Manifest::default());
            let ended = ran(seams, &request, Reading::All, &case.base.join("beaten"));
            let marked = Path::new(&case.work()).join("marked.txt").exists();
            if ended.status != Some(124) || marked {
                return (case, ended);
            }
            assert!(
                std::time::Instant::now() < guard,
                "every one of {attempts} commands was killed before it marked, until the guard; last: {:?}",
                ended.err
            );
        }
    }

    #[test]
    fn a_command_past_its_ceiling_packs_its_failure_outputs_after_the_tag() {
        // The whole machine free, so the ceiling's clock runs with wall time however loaded the machine is.
        // Its start shifted 10 minutes later, so no load can bring the kill too near the PC's backstop to pack.
        let seams = ["--test-box-free-percent", "100", "--test-box-start-shift-ms", "-600000"];
        let (case, ended) = killed_after_its_mark("ceiling-dump", &seams);

        assert_eq!(ended.status, Some(124), "the kill's status: {:?}", ended.err);
        let tag = killed_line(NONCE, BoxKill::TimedOut);
        let packed = packed_line(1);
        let tag_at = ended.err.iter().position(|line| *line == tag);
        let packed_at = ended.err.iter().position(|line| *line == packed);
        assert!(
            tag_at.is_some() && packed_at.is_some(),
            "the kill tag and the outputs line: {:?}",
            ended.err
        );
        assert!(tag_at < packed_at, "the outputs line comes after the kill tag: {:?}", ended.err);
        let archive = fs::read(case.archive()).expect("the archive is read");
        assert_eq!(members_of(&archive), [".tmp/dumps/a.dmp"], "the dump comes back, the build does not");
        assert!(case.lock_free(), "the work lock is free");
    }

    #[test]
    fn a_ceiling_kill_too_near_the_backstop_packs_nothing() {
        // The run verb takes itself to have started 10 s ago: under 60 s remains of the PC's backstop, 5 x 1 s + 60 s.
        let seams = ["--test-box-free-percent", "100", "--test-box-start-shift-ms", "10000"];
        let (case, ended) = killed_after_its_mark("ceiling-near-backstop", &seams);

        assert_eq!(ended.status, Some(124), "the kill's status: {:?}", ended.err);
        assert!(ended.err_has(&killed_line(NONCE, BoxKill::TimedOut)), "{:?}", ended.err);
        assert!(outputs_said(&ended).is_empty(), "no outputs line: {:?}", ended.err);
        assert!(!case.archive().exists(), "nothing is packed");
        assert!(case.lock_free(), "the work lock is free");
    }

    #[test]
    fn a_command_past_its_backstop_packs_nothing() {
        // A sampler that fails leaves only the backstop, five ceilings of wall time, to fire.
        let (case, ended) = killed_after_its_mark("backstop-dump", &["--test-box-sampler-fail", "true"]);

        assert_eq!(ended.status, Some(124), "the kill's status: {:?}", ended.err);
        assert!(ended.err_has(&killed_line(NONCE, BoxKill::Backstop)), "{:?}", ended.err);
        assert!(outputs_said(&ended).is_empty(), "no outputs line: {:?}", ended.err);
        assert!(!case.archive().exists(), "nothing is packed");
        assert!(case.lock_free(), "the work lock is free");
    }

    #[test]
    fn a_held_work_lock_refuses_busy_75() {
        let case = Case::new("busy");
        let commit = case.snapshot();
        let held = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(case.lock())
            .expect("the lock file opens");
        // SAFETY: `held` stays open, and its lock held, until the case ends.
        let locked = unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        assert_eq!(locked, 0, "the case holds the work lock");
        let request = case.request(&commit, &json!({}));
        let ended = ran(&ONE_TRY, &request, Reading::All, &case.base.join("beaten"));
        assert_eq!(ended.status, Some(75), "{:?}", ended.err);
        assert!(ended.out.is_empty(), "nothing ran: {:?}", ended.out);
        assert!(!ended.err_has(&started_line(NONCE)), "no start marker: {:?}", ended.err);
        let tag = ended.err.iter().position(|line| *line == refused_line(NONCE, Refusal::Busy));
        assert!(
            tag.is_some_and(|tag| ended.err_texts().get(tag + 1) == Some(&busy_line(KEY).as_str())),
            "the busy tag, then the busy line: {:?}",
            ended.err
        );
        ended.protocol_bare();
        drop(held);
        assert!(case.lock_free(), "the box let go of nothing it did not hold");
    }

    #[test]
    fn a_client_that_closes_its_input_early_ends_255() {
        let case = Case::new("gone");
        let commit = case.snapshot();
        let request = case.request(&commit, &json!({"Command": ["/bin/sh", "-c", "echo z > z.txt; sleep 600"]}));
        let ended = ran(&[], &request, Reading::CloseAfterStart, &case.base.join("beaten"));
        assert_eq!(ended.status, Some(255), "{:?}", ended.err);
        // Kept only for a command the box ended because its client went; one that ran to its end has it removed.
        assert!(
            Path::new(&format!("{}.command", case.work())).exists(),
            "the box ended the command for its gone client, not after it ran out"
        );
        assert_eq!(case.back(), None, "no back commit for a client gone");
        assert!(!Path::new(&format!("{}.pgid", case.work())).exists(), "no .pgid left");
        assert!(case.lock_free(), "the work lock is free");
    }

    /// Runs `gate-box box prune <words>` with the variables `env` set; its status and its lines on stdout and stderr.
    fn pruned(words: &[&str], env: &[(&str, &str)]) -> Ended {
        pruned_with(&[], words, env)
    }

    /// [`pruned`] with the box's test seams `seams` given before the verb.
    fn pruned_with(seams: &[&str], words: &[&str], env: &[(&str, &str)]) -> Ended {
        let ran = Command::new(env!("CARGO_BIN_EXE_gate-box"))
            .arg("box")
            .args(seams)
            .arg("prune")
            .args(words)
            .envs(env.iter().copied())
            .stdin(Stdio::null())
            .output()
            .expect("gate-box runs");
        ended_of(&ran)
    }

    /// What a `gate-box` that has ended said, line by line, and its status.
    fn ended_of(ran: &std::process::Output) -> Ended {
        let lines = |bytes: &[u8]| String::from_utf8_lossy(bytes).lines().map(str::to_owned).collect();
        Ended {
            status: ran.status.code(),
            out: lines(&ran.stdout),
            err: lines(&ran.stderr),
        }
    }

    /// Sets the last write of `path`, a file or a folder, to `age` ago.
    fn backdated(path: &Path, age: std::time::Duration) {
        let when = std::time::SystemTime::now() - age;
        fs::File::open(path)
            .and_then(|file| file.set_times(fs::FileTimes::new().set_modified(when)))
            .expect("the last write is set");
    }

    #[test]
    fn an_age_prune_removes_an_idle_work_folder_and_a_leftover_run_folder() {
        let case = Case::new("prune-aged");
        let two_days = std::time::Duration::from_hours(48);
        let work = PathBuf::from(case.work());
        fs::create_dir(&work).expect("the work folder is made");
        fs::write(work.join("file"), "x").expect("a file is written in the work folder");
        backdated(&work.join("file"), two_days);
        backdated(&work, two_days);
        let tmp = case.base.join("tmp");
        let leftover = tmp.join("gate.Ab3dE6g8");
        fs::create_dir_all(&leftover).expect("the leftover run folder is made");
        backdated(&leftover, two_days);
        let tmp_root = tmp.to_str().expect("the temp folder is UTF-8");
        let free = (1000u64 << 30).to_string();

        let ended = pruned(
            &["--root", &case.root()],
            &[
                ("GATE_BOX_TEST_TMP_ROOT", tmp_root),
                ("GATE_BOX_TEST_FREE_BYTES", &free),
                ("GATE_BOX_TEST_TOTAL_BYTES", &free),
            ],
        );

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert!(ended.err.is_empty(), "{:?}", ended.err);
        assert_eq!(
            ended.out,
            [
                format!("gate: remote pruned {KEY}: idle 48 h"),
                format!("gate: remote removed the leftover run folder {}: idle 48 h", leftover.display()),
                "gate: remote prune removed 1 of 1 work folders".to_owned(),
            ]
        );
        assert!(!work.exists() && !leftover.exists());
        assert!(Path::new(&case.lock()).is_file(), "the age prune keeps the lock");
    }

    #[test]
    fn a_keyed_prune_removes_the_key_s_folder_and_refs_and_leaves_no_lock_for_a_key_never_had() {
        let case = Case::new("prune-keyed");
        let commit = case.snapshot();
        git(&[&case.bare_dir(), "update-ref", &format!("refs/gate-bridge/{KEY}"), &commit]);
        let work = PathBuf::from(case.work());
        fs::create_dir(&work).expect("the work folder is made");
        let never = "never-0123abcd";

        let ended = pruned(&["--root", &case.root(), "--keys", KEY, never], &[]);

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert!(ended.err.is_empty(), "{:?}", ended.err);
        assert_eq!(
            ended.out,
            [
                format!("gate: remote pruned {KEY} (worktree gone)"),
                format!("gate: remote pruned {never} (worktree gone)"),
            ]
        );
        assert_eq!(
            git(&[&case.bare_dir(), "for-each-ref", "--format=%(refname)"]),
            "",
            "the key's refs are gone"
        );
        assert!(!work.exists(), "the work folder is gone");
        let locks = [case.lock(), format!("{}/work/{never}.lock", case.root())];
        assert!(locks.iter().all(|lock| !Path::new(lock).exists()), "no lock is left");
    }

    /// Writes `script` at `path`, runnable.
    fn runnable(path: &Path, script: &str) {
        fs::write(path, script).expect("the script is written");
        fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o700)).expect("the script is made runnable");
    }

    #[test]
    fn a_run_with_a_tool_manifest_restores_its_tools_before_the_command() {
        let case = Case::new("tools");
        let shims = case.base.join("shims");
        fs::create_dir_all(&shims).expect("the shim folder is made");
        let log = case.base.join("dotnet.log");
        runnable(&shims.join("dotnet"), &format!("#!/bin/sh\necho \"$*\" >> '{}'\n", log.display()));
        // The login shell the box reads its PATH from puts the shim's folder first, then runs as `sh`.
        let shell = case.base.join("login-shell");
        runnable(
            &shell,
            &format!(
                "#!/bin/sh\nPATH='{}':\"$PATH\"\nexport PATH\nshift\nexec /bin/sh \"$@\"\n",
                shims.display()
            ),
        );
        let commit = case.snapshot_holding(&[(".config/dotnet-tools.json", "{\n  \"version\": 1\n}\n")]);
        // The command fails unless the restore ran before it.
        let command = json!(["/bin/sh", "-c", format!("test -s '{}'", log.display())]);
        let request = case.request(&commit, &json!({ "Command": command }));
        let ended = ran_in(&[], &request, Reading::All, &case.base.join("beaten"), Some(&shell));
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(fs::read_to_string(&log).expect("the shim ran"), "tool restore\n", "one restore");
        assert!(
            ended.err_texts().iter().any(|line| line.starts_with("gate: dotnet tool restore took ")),
            "{:?}",
            ended.err
        );
        assert!(ended.out.is_empty(), "the command says nothing on standard output: {:?}", ended.out);
        assert!(ended.err_has(&started_line(NONCE)), "the start marker on standard error: {:?}", ended.err);
        assert!(Path::new(&format!("{}.tools", case.work())).exists(), "the tools record is written");
        case.ended_clean();
    }

    /// The `PreRestore` the framework override cases send: the words after `dotnet`.
    const PRE_RESTORE: [&str; 3] = ["restore", "p.csproj", "-p:TargetFramework=net8.0"];

    /// The shim `program` that notes its first word and its `NUGET_SCRATCH` in `log`; one asked to install makes
    /// `node_modules`.
    fn says_its_nuget_scratch(program: &str, log: &Path) -> String {
        format!(
            "#!/bin/sh\necho \"{program} $1 ${{NUGET_SCRATCH-unset}}\" >> '{}'\nif [ \"$1\" = ci ]; then mkdir -p node_modules; fi\n",
            log.display()
        )
    }

    /// The `NUGET_SCRATCH` the box of these cases holds itself, which no command or restore may see.
    const HELD_NUGET_SCRATCH: [(&str, &str); 1] = [("NUGET_SCRATCH", "/box/scratch")];

    #[test]
    fn the_tool_restore_sees_the_box_s_nuget_scratch() {
        let case = Case::new("nuget-scratch-tools");
        let log = case.base.join("dotnet.log");
        let shell = shell_with_shim(&case, "dotnet", &says_its_nuget_scratch("dotnet", &log));
        let commit = case.tools_snapshot();
        // The caller's pair is the command's alone: the tool restore is given none.
        let request = case.request(&commit, &json!({ "Env": { "NUGET_SCRATCH": "/theirs/scratch" } }));
        let beaten = case.base.join("beaten");
        let ended = ran_in_env(&[], &request, Reading::All, &beaten, Some(&shell), &HELD_NUGET_SCRATCH);
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(logged(&log), [format!("dotnet tool {}/nuget-scratch", case.root())], "{:?}", ended.err);
        case.ended_clean();
    }

    #[test]
    fn a_pre_restore_sees_the_box_s_nuget_scratch_unless_the_caller_sends_its_own() {
        let case = Case::new("nuget-scratch-pre");
        let log = case.base.join("dotnet.log");
        let shell = shell_with_shim(&case, "dotnet", &says_its_nuget_scratch("dotnet", &log));
        let commit = case.snapshot_holding(&[("p.csproj", "<Project />\n")]);
        for env in [json!({}), json!({ "NUGET_SCRATCH": "/theirs/scratch" })] {
            let request = case.request(&commit, &json!({ "PreRestore": PRE_RESTORE, "Env": env }));
            let beaten = case.base.join("beaten");
            let ended = ran_in_env(&[], &request, Reading::All, &beaten, Some(&shell), &HELD_NUGET_SCRATCH);
            assert_eq!(ended.status, Some(0), "{:?}", ended.err);
            case.ended_clean();
        }
        assert_eq!(
            logged(&log),
            [
                format!("dotnet restore {}/nuget-scratch", case.root()),
                "dotnet restore /theirs/scratch".to_owned()
            ],
            "the box's folder, then the caller's own"
        );
    }

    #[test]
    fn a_package_install_sees_the_box_s_nuget_scratch() {
        let case = Case::new("nuget-scratch-npm");
        let log = case.base.join("npm.log");
        let shell = shell_with_shim(&case, "npm", &says_its_nuget_scratch("npm", &log));
        let commit = case.snapshot_holding(&node_project("package-lock.json"));
        let request = case.request(&commit, &json!({ "Command": ["npm", "test"] }));
        let beaten = case.base.join("beaten");
        let ended = ran_in_env(&[], &request, Reading::All, &beaten, Some(&shell), &HELD_NUGET_SCRATCH);
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        let shared = format!("{}/nuget-scratch", case.root());
        assert_eq!(
            logged(&log),
            [format!("npm ci {shared}"), format!("npm test {shared}")],
            "the install, then the command: {:?}",
            ended.err
        );
        case.ended_clean();
    }

    /// A login shell for `case` whose `PATH` starts with a folder holding only the runnable `program`, `script` its
    /// text; the shell's path.
    fn shell_with_shim(case: &Case, program: &str, script: &str) -> PathBuf {
        let shims = case.base.join("shims");
        fs::create_dir_all(&shims).expect("the shim folder is made");
        runnable(&shims.join(program), script);
        let shell = case.base.join("login-shell");
        runnable(
            &shell,
            &format!(
                "#!/bin/sh\nPATH='{}':\"$PATH\"\nexport PATH\nshift\nexec /bin/sh \"$@\"\n",
                shims.display()
            ),
        );
        shell
    }

    /// The lines of the shim's log at `log`; none when the shim never wrote it.
    fn logged(log: &Path) -> Vec<String> {
        fs::read_to_string(log).map_or_default(|text| text.lines().map(str::to_owned).collect())
    }

    /// The line a run of one repo says once it removed its tree's broken `.venv`.
    const VENV_CLEARED: &str = "gate: remote cleared a broken .venv in .";

    /// Lays the work folder of a run of `case` out with a first run, its `.venv` ignored, then has `plant` make what the
    /// second run finds at the tree's `.venv`; the second run, its command passed, and the `.venv`'s path. The command
    /// says whether it found a `.venv`, so a removal is seen to come before it.
    fn venv_ran(case: &Case, plant: impl FnOnce(&Path)) -> (Ended, PathBuf) {
        venv_ran_of(case, &[(".gitignore", ".venv\n")], plant)
    }

    /// [`venv_ran`] of a snapshot also holding `files`.
    fn venv_ran_of(case: &Case, files: &[(&str, &str)], plant: impl FnOnce(&Path)) -> (Ended, PathBuf) {
        let commit = case.snapshot_holding(files);
        let command = json!(["/bin/sh", "-c", "if [ -e .venv ] || [ -L .venv ]; then echo venv; else echo none; fi"]);
        let request = case.request(&commit, &json!({ "Command": command }));
        let first = ran(&[], &request, Reading::All, &case.base.join("beaten"));
        assert_eq!(first.status, Some(0), "the run that lays the work folder out: {:?}", first.err);
        let venv = Path::new(&case.work()).join(".venv");
        plant(&venv);
        let second = ran(&[], &request, Reading::All, &case.base.join("beaten-again"));
        assert_eq!(second.status, Some(0), "the command runs: {:?}", second.err);
        case.ended_clean();
        (second, venv)
    }

    /// Makes the folder `venv` as a cut-short venv creation leaves it: its `lib` with a package file in it and an
    /// empty `bin`.
    fn half_made_venv(venv: &Path) {
        fs::create_dir_all(venv.join("lib/python3.12/site-packages")).expect("the venv's packages folder is made");
        fs::write(venv.join("lib/python3.12/site-packages/x.py"), "x\n").expect("a package file is written");
        fs::create_dir_all(venv.join("bin")).expect("the venv's bin folder is made");
    }

    #[test]
    fn a_run_clears_a_venv_without_its_pyvenv_cfg_before_the_command() {
        let case = Case::new("venv-no-cfg");

        let (ended, venv) = venv_ran(&case, half_made_venv);

        assert!(!venv.exists(), "the broken .venv is removed: {:?}", ended.err);
        assert!(ended.err_texts().contains(&VENV_CLEARED), "{:?}", ended.err);
        assert_eq!(texts(&ended.out), ["none"], "removed before the command");
    }

    #[test]
    fn a_run_clears_a_venv_whose_pyvenv_cfg_has_no_python() {
        let case = Case::new("venv-no-python");

        let (ended, venv) = venv_ran(&case, |venv| {
            half_made_venv(venv);
            fs::write(venv.join("pyvenv.cfg"), "home = /usr/bin\n").expect("the pyvenv.cfg is written");
        });

        assert!(!venv.exists(), "the venv with no interpreter is removed: {:?}", ended.err);
        assert!(ended.err_texts().contains(&VENV_CLEARED), "{:?}", ended.err);
    }

    #[test]
    fn a_run_keeps_a_venv_with_its_pyvenv_cfg_and_a_python_link() {
        let case = Case::new("venv-healthy");

        let (ended, venv) = venv_ran(&case, |venv| {
            half_made_venv(venv);
            fs::write(venv.join("pyvenv.cfg"), "home = /usr/bin\n").expect("the pyvenv.cfg is written");
            std::os::unix::fs::symlink("/usr/bin/python3", venv.join("bin/python")).expect("the interpreter link is made");
        });

        assert!(
            venv.join("lib/python3.12/site-packages/x.py").exists(),
            "a healthy .venv is untouched: {:?}",
            ended.err
        );
        assert!(
            !ended.err_texts().iter().any(|line| line.contains(".venv")),
            "nothing is said of it: {:?}",
            ended.err
        );
        assert_eq!(texts(&ended.out), ["venv"]);
    }

    #[test]
    fn a_run_keeps_a_broken_venv_under_which_git_tracks_a_file() {
        let case = Case::new("venv-tracked");

        let (ended, venv) = venv_ran_of(&case, &[(".venv/keep.txt", "k\n")], |_| {});

        assert!(venv.join("keep.txt").exists(), "a .venv holding a tracked file stays: {:?}", ended.err);
        assert!(
            !ended.err_texts().iter().any(|line| line.contains(".venv")),
            "nothing is said of it: {:?}",
            ended.err
        );
        assert_eq!(texts(&ended.out), ["venv"]);
    }

    #[test]
    fn a_run_neither_follows_nor_removes_a_symlink_named_venv() {
        let case = Case::new("venv-link");
        let elsewhere = case.base.join("elsewhere");
        half_made_venv(&elsewhere);

        let (ended, venv) = venv_ran(&case, |venv| std::os::unix::fs::symlink(&elsewhere, venv).expect("the link is made"));

        assert!(
            fs::symlink_metadata(&venv).is_ok_and(|metadata| metadata.is_symlink()),
            "the link stays: {:?}",
            ended.err
        );
        assert!(
            elsewhere.join("lib/python3.12/site-packages/x.py").exists(),
            "what it leads to is untouched"
        );
        assert!(
            !ended.err_texts().iter().any(|line| line.contains(".venv")),
            "nothing is said of it: {:?}",
            ended.err
        );
    }

    /// The package files of a node project of `lockfile`, its `node_modules` ignored.
    fn node_project(lockfile: &'static str) -> [(&'static str, &'static str); 3] {
        [(lockfile, "{}\n"), ("package.json", "{}\n"), (".gitignore", "node_modules/\n")]
    }

    #[test]
    fn a_pnpm_run_restores_its_packages_before_the_command_and_skips_them_the_next_time() {
        let case = Case::new("pnpm");
        let log = case.base.join("pnpm.log");
        let shim = format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\nif [ \"$1\" = install ]; then mkdir -p node_modules; fi\n",
            log.display()
        );
        let shell = shell_with_shim(&case, "pnpm", &shim);
        let commit = case.snapshot_holding(&node_project("pnpm-lock.yaml"));
        let request = case.request(&commit, &json!({ "Command": ["pnpm", "test"] }));
        let ended = ran_in(&[], &request, Reading::All, &case.base.join("beaten"), Some(&shell));
        assert_eq!(ended.status, Some(0), "the command's status: {:?}", ended.err);
        assert_eq!(logged(&log), ["install --frozen-lockfile", "test"], "the install, then the command");
        assert!(
            ended.err_texts().iter().any(|line| line.starts_with("gate: pnpm install took ")),
            "{:?}",
            ended.err
        );
        let record = fs::read_to_string(format!("{}.packages", case.work())).expect("the packages record is written");
        assert!(
            record.lines().any(|line| line
                .strip_prefix(".\t")
                .is_some_and(|digest| digest.len() == 64 && digest.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))),
            "the work folder's line, a SHA-256 in hex: {record:?}"
        );
        case.ended_clean();

        let again = ran_in(&[], &request, Reading::All, &case.base.join("beaten-again"), Some(&shell));
        assert_eq!(again.status, Some(0), "the command's status: {:?}", again.err);
        assert_eq!(
            logged(&log),
            ["install --frozen-lockfile", "test", "test"],
            "the command alone, no second install: {:?}",
            again.err
        );
        case.ended_clean();
    }

    #[test]
    fn a_failing_npm_install_refuses_the_run_75_with_the_tools_tag_and_never_runs_the_command() {
        let case = Case::new("npm-fails");
        let log = case.base.join("npm.log");
        let shim = format!("#!/bin/sh\nif [ \"$1\" = ci ]; then exit 1; fi\necho \"$*\" >> '{}'\n", log.display());
        let shell = shell_with_shim(&case, "npm", &shim);
        let commit = case.snapshot_holding(&node_project("package-lock.json"));
        let request = case.request(&commit, &json!({ "Command": ["npm", "test"] }));
        let ended = ran_in(&[], &request, Reading::All, &case.base.join("beaten"), Some(&shell));
        assert_eq!(ended.status, Some(75), "{:?}", ended.err);
        let tag = ended.err.iter().position(|line| *line == refused_line(NONCE, Refusal::Tools));
        let packages = format!("gate: remote work folder {KEY} could not restore its npm packages");
        assert!(
            tag.is_some_and(|tag| ended.err_texts().get(tag + 1) == Some(&packages.as_str())),
            "the tools tag, then the packages line: {:?}",
            ended.err
        );
        assert!(
            !logged(&log).iter().any(|line| line == "test"),
            "the command never ran: {:?}",
            logged(&log)
        );
        case.ended_clean();
    }

    #[test]
    fn a_tool_restore_and_a_package_restore_see_no_blender_name_the_box_holds() {
        let case = Case::new("restore-blender");
        let log = case.base.join("restores.log");
        let says = |what: &str| format!("#!/bin/sh\necho \"{what} MY_BLENDER=${{MY_BLENDER-unset}}\" >> '{}'\n", log.display());
        let npm = format!("{}if [ \"$1\" = ci ]; then mkdir -p node_modules; fi\n", says("npm $1"));
        let shell = shell_with_shim(&case, "npm", &npm);
        runnable(&case.base.join("shims").join("dotnet"), &says("dotnet $1"));
        let mut files = node_project("package-lock.json").to_vec();
        files.push((".config/dotnet-tools.json", "{\n  \"version\": 1\n}\n"));
        let commit = case.snapshot_holding(&files);
        let keys = json!({ "Command": ["npm", "test"], "EngineEnv": { "MY_BLENDER": "blender" } });
        let request = case.request(&commit, &keys);
        let held = [("MY_BLENDER", "/box/blender")];
        let ended = ran_in_env(&[], &request, Reading::All, &case.base.join("beaten"), Some(&shell), &held);
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(
            logged(&log),
            ["dotnet tool MY_BLENDER=unset", "npm ci MY_BLENDER=unset", "npm test MY_BLENDER=unset"],
            "neither restore nor the command sees the box's value: {:?}",
            ended.err
        );
        case.ended_clean();
    }

    #[test]
    fn a_blender_version_that_does_not_resolve_ends_127_before_any_package_restore() {
        let case = Case::new("blender-before-restore");
        let log = case.base.join("npm.log");
        let shell = shell_with_shim(&case, "npm", &format!("#!/bin/sh\necho \"$*\" >> '{}'\n", log.display()));
        let shims = case.base.join("shims");
        let unset = format!(
            "#!/bin/sh\nPATH='{}':\"$PATH\"\nexport PATH\nunset GATE_BLENDER_ROOT\nshift\nexec /bin/sh \"$@\"\n",
            shims.display()
        );
        runnable(&shell, &unset);
        let commit = case.snapshot_holding(&node_project("package-lock.json"));
        let keys = json!({ "Command": ["npm", "test"], "BlenderVersion": "5.2.2", "EngineEnv": { "MY_BLENDER": "blender" } });
        let ended = ran_in(&[], &case.request(&commit, &keys), Reading::All, &case.base.join("beaten"), Some(&shell));
        assert_eq!(ended.status, Some(127), "{:?}", ended.err);
        assert_eq!(logged(&log), Vec::<String>::new(), "no install and no command: {:?}", ended.err);
        assert!(
            !ended.err_texts().iter().any(|line| line.starts_with("gate: npm install took ")),
            "{:?}",
            ended.err
        );
        let why = "gate: could not resolve blender 5.2.2: GATE_BLENDER_ROOT is not set";
        assert!(ended.err_texts().contains(&why), "{:?}", ended.err);
        case.ended_clean();
    }

    /// The inputs of the inputs cases, each a path and its bytes: one in a folder of its own, one at the tree's top.
    const INPUTS: [(&str, &[u8]); 2] = [("cache/x.bin", b"cached\n"), ("in.txt", b"input\n")];
    /// The last write every packed input carries, in seconds since 1970.
    const WRITTEN: u64 = 1_700_000_000;

    /// The PC's inputs manifest of `files`.
    fn manifest_of(files: &[(&str, &[u8])]) -> Manifest {
        let mut manifest = Manifest::default();
        for (path, bytes) in files {
            let stamp = Stamp {
                size: bytes.len() as u64,
                modified: 0,
            };
            let sha256 = sha256_of(*bytes).expect("the input hashes").0;
            manifest.insert((*path).to_owned(), Held { stamp, sha256 });
        }
        manifest
    }

    /// The digest of the manifest of `files`, the run's `InputsDigest`.
    fn digest_of(files: &[(&str, &[u8])]) -> String {
        read_sent(manifest_of(files).line().into_bytes()).expect("the manifest reads").1
    }

    /// The inputs archive of `files`, packed as the PC packs it.
    fn archive_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut sink = Vec::new();
        let mut packer = Packer::new(&mut sink, 20).expect("a packer is made");
        for (path, bytes) in files {
            packer
                .add(path, bytes.len() as u64, WRITTEN, *bytes, Wrote::ThisRun)
                .expect("an input is packed");
        }
        packer.finish().expect("the archive ends");
        sink
    }

    /// Runs `gate-box box inputs --stdin` for `step` of the work folder of `case`, the request, the manifest of `files`
    /// and, for a put, their archive on its stdin; its status and its lines.
    fn inputs_answered(case: &Case, step: &str, files: &[(&str, &[u8])]) -> Ended {
        inputs_answered_with(case, step, files, &json!({}))
    }

    /// [`inputs_answered`], with `extra` keys set over the request.
    fn inputs_answered_with(case: &Case, step: &str, files: &[(&str, &[u8])], extra: &Value) -> Ended {
        inputs_answered_of(case, step, &manifest_of(files), files, extra)
    }

    /// [`inputs_answered_with`], the manifest sent being `manifest`.
    fn inputs_answered_of(case: &Case, step: &str, manifest: &Manifest, files: &[(&str, &[u8])], extra: &Value) -> Ended {
        let mut input = format!("{}\n{}", case.inputs_request_with(step, extra), manifest.line()).into_bytes();
        if step == "put" {
            input.extend(archive_of(files));
        }
        let mut child = Command::new(env!("CARGO_BIN_EXE_gate-box"))
            .args(["box", "inputs", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("gate-box starts");
        let mut stdin = child.stdin.take().expect("stdin is piped");
        // Written from a thread of its own, so the box's output is read however much it says, and a box that ends
        // before reading all its input still has its lines read.
        let writer = thread::spawn(move || stdin.write_all(&input));
        let ended = ended_of(&child.wait_with_output().expect("gate-box is waited for"));
        let written = writer.join().expect("the input's writer ends");
        assert!(
            written.is_ok() || ended.status != Some(0),
            "a box that passed read its whole input: {written:?} {:?}",
            ended.err
        );
        ended
    }

    /// [`INPUTS`] diffed and put into the work folder of `case`, each step checked.
    fn inputs_installed(case: &Case) {
        let diff = inputs_answered(case, "diff", &INPUTS);
        assert_eq!(diff.status, Some(0), "{:?}", diff.err);
        assert_eq!(
            diff.out,
            [
                "gate-remote-inputs: need 2",
                "gate-remote-inputs: path cache/x.bin",
                "gate-remote-inputs: path in.txt"
            ]
        );
        let put = inputs_answered(case, "put", &INPUTS);
        assert_eq!(put.status, Some(0), "{:?}", put.err);
        assert_eq!(put.out, ["gate-remote-inputs: installed 2"]);
    }

    /// The run of `commit` in the work folder of `case` running `script` in `sh`, with the digest of [`INPUTS`].
    fn ran_with_inputs(case: &Case, commit: &str, script: &str) -> Ended {
        let extra = json!({ "Command": ["/bin/sh", "-c", script], "InputsDigest": digest_of(&INPUTS) });
        ran(&[], &case.request(commit, &extra), Reading::All, &case.base.join("beaten"))
    }

    /// Checks `ended` was refused `inputs` 75 for `why`, its tag just before its line, before any start marker.
    fn assert_inputs_refused(ended: &Ended, why: &str) {
        assert_eq!(ended.status, Some(75), "{:?}", ended.err);
        assert!(ended.out.is_empty(), "nothing ran: {:?}", ended.out);
        assert!(!ended.err_has(&started_line(NONCE)), "no start marker: {:?}", ended.err);
        let line = format!("gate: remote inputs of work folder {KEY} are not the ones sent: {}", escaped(why));
        let tag = ended.err.iter().position(|said| *said == refused_line(NONCE, Refusal::Inputs));
        assert!(
            tag.is_some_and(|tag| ended.err_texts().get(tag + 1) == Some(&line.as_str())),
            "the inputs tag, then {line}: {:?}",
            ended.err
        );
    }

    #[test]
    fn inputs_diffed_and_put_let_a_run_with_their_digest_read_them() {
        let case = Case::new("inputs");
        let commit = case.snapshot();
        inputs_installed(&case);

        let ended = ran_with_inputs(&case, &commit, "cat in.txt cache/x.bin");

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(texts(&ended.out), ["input", "cached"]);
        assert!(ended.err_has(&started_line(NONCE)), "the start marker on standard error: {:?}", ended.err);
        case.ended_clean();
    }

    /// A pair's inputs: the sibling's and the leaf's, each path prefixed with its tree.
    const PAIR_INPUTS: [(&str, &[u8]); 2] = [("lib/x.txt", b"sibling input\n"), ("repo/in.txt", b"input\n")];
    /// The layout of the pair of [`Case::pair_with_lib`].
    const PAIR_LAYOUT: &str = "pair repo lib";

    /// The PC's inputs manifest of a pair's `files`, naming the pair's layout.
    fn pair_manifest_of(files: &[(&str, &[u8])]) -> Manifest {
        manifest_of(files).with_layout(PAIR_LAYOUT.to_owned())
    }

    /// [`PAIR_INPUTS`] diffed and put into the work folder of `case` as the pair of `keys`, each step checked.
    fn pair_inputs_installed(case: &Case, keys: &Value) {
        let manifest = pair_manifest_of(&PAIR_INPUTS);
        let diff = inputs_answered_of(case, "diff", &manifest, &PAIR_INPUTS, keys);
        assert_eq!(diff.status, Some(0), "{:?}", diff.err);
        assert_eq!(
            diff.out,
            [
                "gate-remote-inputs: need 2",
                "gate-remote-inputs: path lib/x.txt",
                "gate-remote-inputs: path repo/in.txt"
            ]
        );
        let put = inputs_answered_of(case, "put", &manifest, &PAIR_INPUTS, keys);
        assert_eq!(put.status, Some(0), "{:?}", put.err);
        assert_eq!(put.out, ["gate-remote-inputs: installed 2"]);
    }

    /// The run of `commit` as the pair of `keys` running `script` in `sh`, with the digest of [`PAIR_INPUTS`].
    fn ran_with_pair_inputs(case: &Case, commit: &str, keys: &Value, script: &str) -> Ended {
        let digest = read_sent(pair_manifest_of(&PAIR_INPUTS).line().into_bytes())
            .expect("the manifest reads")
            .1;
        let mut extra = keys.clone();
        extra["Command"] = json!(["/bin/sh", "-c", script]);
        extra["InputsDigest"] = json!(digest);
        ran(&[], &case.request(commit, &extra), Reading::All, &case.base.join("beaten"))
    }

    #[test]
    fn pair_inputs_diffed_and_put_let_a_run_with_their_digest_read_them() {
        let case = Case::new("pair-inputs");
        let commit = case.snapshot();
        let keys = case.pair_with_lib();
        pair_inputs_installed(&case, &keys);

        let ended = ran_with_pair_inputs(&case, &commit, &keys, "cat in.txt ../lib/x.txt");

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(texts(&ended.out), ["input", "sibling input"]);
        assert!(ended.err_has(&started_line(NONCE)), "the start marker on standard error: {:?}", ended.err);
        case.ended_clean();
    }

    #[test]
    fn a_sibling_input_survives_its_tree_s_checkout_clean() {
        let case = Case::new("pair-inputs-clean");
        let commit = case.snapshot();
        let keys = case.pair_with_lib();
        pair_inputs_installed(&case, &keys);

        let ended = ran_with_pair_inputs(&case, &commit, &keys, "echo made > ../lib/made.txt; echo ran");

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(texts(&ended.out), ["ran"]);
        let work = case.work();
        assert_eq!(
            fs::read(format!("{work}/lib/x.txt")).expect("the sibling's input is read"),
            b"sibling input\n",
            "the clean keeps the input"
        );
        assert_eq!(fs::read(format!("{work}/repo/in.txt")).expect("the leaf's input is read"), b"input\n");
        let lib_bare = format!("--git-dir={}/lib.git", case.root());
        let committed = git(&[&lib_bare, "ls-tree", "-r", "--name-only", &format!("refs/gate-back/{KEY}")]);
        assert!(
            committed.lines().any(|path| path == "made.txt"),
            "the sibling's back commit holds the run's change: {committed}"
        );
        assert!(!committed.lines().any(|path| path == "x.txt"), "no input is committed back: {committed}");
    }

    #[test]
    fn a_changed_sibling_input_refuses_the_run_inputs() {
        let case = Case::new("pair-inputs-changed");
        let commit = case.snapshot();
        let keys = case.pair_with_lib();
        pair_inputs_installed(&case, &keys);
        fs::write(format!("{}/lib/x.txt", case.work()), "changed\n").expect("the box changes the sibling's copy");

        let ended = ran_with_pair_inputs(&case, &commit, &keys, "true");

        assert_inputs_refused(&ended, "the input lib/x.txt is not the copy installed");
    }

    /// The inputs verb takes `SpareFolders` too and does nothing with it: a diff and a put carrying it are answered as
    /// ones without.
    #[test]
    fn an_inputs_request_with_spare_folders_is_accepted() {
        let case = Case::new("inputs-spare-folders");
        case.snapshot();
        let spare = json!({ "SpareFolders": [".tmp/sweep-logs"] });

        let diff = inputs_answered_with(&case, "diff", &INPUTS, &spare);
        let put = inputs_answered_with(&case, "put", &INPUTS, &spare);

        assert_eq!(diff.status, Some(0), "{:?}", diff.err);
        assert_eq!(
            diff.out,
            [
                "gate-remote-inputs: need 2",
                "gate-remote-inputs: path cache/x.bin",
                "gate-remote-inputs: path in.txt"
            ]
        );
        assert_eq!(put.status, Some(0), "{:?}", put.err);
        assert_eq!(put.out, ["gate-remote-inputs: installed 2"]);
    }

    #[test]
    fn an_input_the_command_changed_stays_out_of_the_back_commit_and_refuses_the_next_run_inputs() {
        let case = Case::new("inputs-changed");
        let commit = case.snapshot();
        inputs_installed(&case);

        let ended = ran_with_inputs(&case, &commit, "echo b > a.txt; echo changed > in.txt");

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        let back = case.back().expect("a back commit is pushed");
        assert_eq!(
            git(&[&case.bare_dir(), "ls-tree", "-r", "--name-only", &back]),
            "a.txt",
            "no input is committed back"
        );
        let next = ran_with_inputs(&case, &commit, "true");
        assert_inputs_refused(&next, "the input in.txt is not the copy installed");
        assert!(case.lock_free(), "the work lock is free");
    }

    #[test]
    fn an_input_changed_between_runs_refuses_the_next_run_inputs() {
        let case = Case::new("inputs-touched");
        let commit = case.snapshot();
        inputs_installed(&case);
        fs::write(format!("{}/cache/x.bin", case.work()), "other\n").expect("the input changes");

        let ended = ran_with_inputs(&case, &commit, "true");

        assert_inputs_refused(&ended, "the input cache/x.bin is not the copy installed");
    }

    #[test]
    fn a_layout_change_removes_the_inputs_record_and_the_next_run_with_the_digest_is_refused() {
        let case = Case::new("inputs-relaid");
        let commit = case.snapshot();
        inputs_installed(&case);
        let pair = case.request(&commit, &case.pair_with_lib());

        let ended = ran(&[], &pair, Reading::All, &case.base.join("beaten"));

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert!(!Path::new(&case.inputs_record()).exists(), "the record goes with the layout");
        let next = ran_with_inputs(&case, &commit, "true");
        assert_inputs_refused(&next, &format!("{} does not exist", case.inputs_record()));
    }

    #[test]
    fn a_keyed_prune_removes_the_inputs_record_and_a_leftover_temp_of_it() {
        let case = Case::new("prune-inputs");
        inputs_installed(&case);
        let record = case.inputs_record();
        let temp = format!("{record}.gate-new-999999-0");
        fs::write(&temp, "{}").expect("a leftover temp of the record is written");

        let ended = pruned(&["--root", &case.root(), "--keys", KEY], &[]);

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert!(!Path::new(&record).exists(), "the record is removed");
        assert!(!Path::new(&temp).exists(), "its leftover temp is removed");
        assert!(!Path::new(&case.work()).exists(), "the work folder is gone");
    }

    /// yaat's outputs glob: the TRX files its test runs leave below `TestResults`.
    const TRX_GLOB: &str = "tests/*/bin/*/*/TestResults/*.trx";

    /// The name of a case's outputs archive.
    fn archive_name() -> String {
        format!("{KEY}-{NONCE}.tar.zst")
    }

    /// The `gate-remote-outputs:` line of a pack of `members` files.
    fn packed_line(members: usize) -> String {
        format!("gate-remote-outputs: {members} {}", archive_name())
    }

    impl Case {
        /// The case's outputs archive, `<root>/outputs/<key>-<nonce>.tar.zst`.
        fn archive(&self) -> PathBuf {
            PathBuf::from(format!("{}/outputs/{}", self.root(), archive_name()))
        }

        /// The request word of a run of `snapshot` with `keys` set over it, followed by the PC's outputs manifest
        /// `manifest`, as the client sends a run with output globs.
        fn outputs_request(&self, snapshot: &str, keys: &Value, manifest: &Manifest) -> String {
            format!("{}\n{}", self.request(snapshot, keys), manifest.line().trim_end())
        }

        /// Runs `gate-box box outputs --stdin` for the archive `name` of this case's work folder; its status, the bytes
        /// it sent and its lines on stderr.
        fn outputs_sent(&self, name: &str) -> (Option<i32>, Vec<u8>, Vec<String>) {
            self.outputs_sent_as(name, &json!({}), &[])
        }

        /// [`Case::outputs_sent`], with `extra` keys set over the payload and the box given the seams `seams`.
        fn outputs_sent_as(&self, name: &str, extra: &Value, seams: &[&str]) -> (Option<i32>, Vec<u8>, Vec<String>) {
            let (root, work) = (self.root(), self.work());
            let mut payload = json!({ "Key": KEY, "Work": work, "OutputFolder": format!("{root}/outputs"), "Name": name });
            if let (Some(object), Some(extra)) = (payload.as_object_mut(), extra.as_object()) {
                object.extend(extra.clone());
            }
            let mut child = Command::new(env!("CARGO_BIN_EXE_gate-box"))
                .arg("box")
                .args(seams)
                .args(["outputs", "--stdin"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("gate-box starts");
            let mut stdin = child.stdin.take().expect("stdin is piped");
            stdin
                .write_all(format!("{}\n", STANDARD.encode(payload.to_string())).as_bytes())
                .expect("the request is written");
            drop(stdin);
            let ran = child.wait_with_output().expect("gate-box is waited for");
            let err = String::from_utf8_lossy(&ran.stderr).lines().map(str::to_owned).collect();
            (ran.status.code(), ran.stdout, err)
        }
    }

    /// The keys of a run running `script` in `sh` and asking for the outputs `globs`.
    fn outputs_keys(script: &str, globs: &[&str]) -> Value {
        json!({ "Command": ["/bin/sh", "-c", script], "Outputs": globs })
    }

    /// The path of each member of the outputs archive `archive`, read as the PC's reader reads it, in its list's order.
    fn members_of(archive: &[u8]) -> Vec<String> {
        let items = read_members(archive, 1 << 30, 50_000, &Manifest::default().by_hash(&[]), |_, _, data| {
            data.read_to_end(&mut Vec::new()).map(drop).map_err(UnpackError::from)
        })
        .expect("the archive reads back");
        items.into_iter().map(|item| item.entry.path).collect()
    }

    /// The `gate-remote-outputs:` lines `ended` said.
    fn outputs_said(ended: &Ended) -> Vec<&str> {
        ended
            .err
            .iter()
            .filter(|line| line.starts_with("gate-remote-outputs:"))
            .map(String::as_str)
            .collect()
    }

    /// The keys of a run running `script` in `sh`, asking for the outputs `bin/**` and the TRX files below `bin`'s
    /// `TestResults`, and for a cross build for `win-x64` running `cross` in `sh`.
    fn cross_keys(script: &str, cross: &str) -> Value {
        json!({
            "Command": ["/bin/sh", "-c", script],
            "Outputs": ["bin/**", "bin/*/*/TestResults/*.trx"],
            "CrossBuild": { "Rid": "win-x64", "Words": ["/bin/sh", "-c", cross] },
        })
    }

    /// The folder a cross build for `win-x64` of a `Debug` build of `net10.0` writes to, and its native build's.
    const CROSS_FOLDER: &str = "bin/Debug/net10.0/win-x64";
    const NATIVE_FOLDER: &str = "bin/Debug/net10.0";
    /// A Mach-O 64-bit program's first bytes and more, as `printf` writes them.
    const MACH_O: &str = r"\317\372\355\376rest";
    /// A Windows program's first bytes, as `printf` writes them.
    const PE: &str = r"MZ\220\000";

    /// A cross build for `win-x64` that failed with `status`, as the box says it.
    fn cross_failed_line(status: u8) -> String {
        format!("gate: the cross build for win-x64 failed with exit {status}; the Windows outputs were not brought back")
    }

    /// The reasons a cross build's outputs are not brought back: it failed, or it left a program the PC cannot run.
    const CROSS_FAILED: &str = "the cross build failed";
    const CROSS_REFUSED: &str = "the cross build left a non-Windows file";

    /// `ended` said, on stderr, the start line of a cross build for `win-x64` running `cross`, before the first line
    /// `then` holds.
    fn assert_started_cross_build(ended: &Ended, cross: &str, then: impl Fn(&str) -> bool, what: &str) {
        let texts = ended.err_texts();
        let start = format!("gate: cross build for win-x64: /bin/sh -c {cross}");
        let at = texts.iter().position(|said| *said == start.as_str());
        let after = texts.iter().position(|said| then(said));
        assert!(
            matches!((at, after), (Some(at), Some(after)) if at < after),
            "{start} before {what}: {:?}",
            ended.err
        );
    }

    /// `ended` said `line` and, right after it, that the outputs were not brought back for `reason`, and said no
    /// `gate-remote-outputs:` line.
    fn assert_said_then_not_brought_back(ended: &Ended, line: &str, reason: &str) {
        let texts = ended.err_texts();
        let not_brought = format!("gate: remote outputs not brought back: {reason}");
        assert!(
            texts.windows(2).any(|pair| pair[0] == line && pair[1] == not_brought),
            "{line} then {not_brought}: {:?}",
            ended.err
        );
        assert!(outputs_said(ended).is_empty(), "{:?}", ended.err);
    }

    #[test]
    fn cross_build_outputs_come_back_at_their_pc_paths_with_the_trx_and_a_native_program_stays_behind() {
        let case = Case::new("cross-built");
        let commit = case.snapshot_holding(&[(".gitignore", "bin/\n")]);
        let script = format!(
            "mkdir -p {NATIVE_FOLDER}/TestResults && echo '<TestRun/>' > {NATIVE_FOLDER}/TestResults/t.trx \
             && printf '{MACH_O}' > {NATIVE_FOLDER}/A && echo native > {NATIVE_FOLDER}/A.dll"
        );
        let cross = format!("mkdir -p {CROSS_FOLDER} && printf '{PE}' > {CROSS_FOLDER}/A.exe && printf '{PE}' > {CROSS_FOLDER}/A.dll");
        let request = case.outputs_request(&commit, &cross_keys(&script, &cross), &Manifest::default());

        let ended = ran(&[], &request, Reading::All, &case.base.join("beaten"));

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_started_cross_build(
            &ended,
            &cross,
            |said: &str| said.starts_with("gate: the cross build for win-x64 took "),
            "the passed line",
        );
        assert!(
            ended
                .err_texts()
                .iter()
                .any(|line| line.starts_with("gate: the cross build for win-x64 took ") && line.ends_with(" s")),
            "{:?}",
            ended.err
        );
        let archive = fs::read(case.archive()).expect("the archive is read");
        assert_eq!(
            members_of(&archive),
            [
                format!("{NATIVE_FOLDER}/A.dll"),
                format!("{NATIVE_FOLDER}/A.exe"),
                format!("{NATIVE_FOLDER}/TestResults/t.trx")
            ],
            "the cross build's files at their PC paths, one A.dll, and no Mach-O: {:?}",
            ended.err
        );
        assert_eq!(outputs_said(&ended), [packed_line(3)], "{:?}", ended.err);
        assert!(
            Path::new(&format!("{}/{NATIVE_FOLDER}/A", case.work())).exists(),
            "the native program stays on the builder"
        );
        case.ended_clean();
    }

    #[test]
    fn cross_build_that_fails_says_so_and_brings_nothing_back_keeping_the_command_s_status() {
        let case = Case::new("cross-failed");
        let commit = case.snapshot_holding(&[(".gitignore", "bin/\n")]);
        let script = format!("mkdir -p {NATIVE_FOLDER} && echo native > {NATIVE_FOLDER}/A.dll");
        let request = case.outputs_request(&commit, &cross_keys(&script, "echo cross said; exit 3"), &Manifest::default());

        let ended = ran(&[], &request, Reading::All, &case.base.join("beaten"));

        assert_eq!(ended.status, Some(0), "the command's own status: {:?}", ended.err);
        assert_said_then_not_brought_back(&ended, &cross_failed_line(3), CROSS_FAILED);
        assert_started_cross_build(
            &ended,
            "echo cross said; exit 3",
            |said: &str| cross_failed_line(3) == said,
            "the failure line",
        );
        assert!(texts(&ended.out).contains(&"cross said"), "its output is forwarded: {:?}", ended.out);
        assert!(outputs_said(&ended).is_empty(), "{:?}", ended.err);
        assert!(!case.archive().exists(), "nothing is packed");
        case.ended_clean();
    }

    #[test]
    fn cross_build_that_leaves_a_mach_o_among_its_outputs_brings_nothing_back_keeping_the_command_s_status() {
        let case = Case::new("cross-mach-o");
        let commit = case.snapshot_holding(&[(".gitignore", "bin/\n")]);
        let cross = format!("mkdir -p {CROSS_FOLDER} && printf '{PE}' > {CROSS_FOLDER}/A.exe && printf '{MACH_O}' > {CROSS_FOLDER}/A");
        let request = case.outputs_request(&commit, &cross_keys("true", &cross), &Manifest::default());

        let ended = ran(&[], &request, Reading::All, &case.base.join("beaten"));

        assert_eq!(ended.status, Some(0), "the command's own status: {:?}", ended.err);
        let refused =
            format!("gate: the cross build for win-x64 left a non-Windows file {NATIVE_FOLDER}/A; the Windows outputs were not brought back");
        assert_said_then_not_brought_back(&ended, &refused, CROSS_REFUSED);
        assert!(outputs_said(&ended).is_empty(), "{:?}", ended.err);
        assert!(!case.archive().exists(), "nothing is packed");
        case.ended_clean();
    }

    #[test]
    fn cross_build_does_not_run_after_a_failing_command() {
        let case = Case::new("cross-unrun");
        let commit = case.snapshot_holding(&[(".gitignore", "bin/\n")]);
        let marker = case.base.join("cross-ran");
        let cross = format!(": > '{}'", marker.display());
        let request = case.outputs_request(&commit, &cross_keys("exit 4", &cross), &Manifest::default());

        let ended = ran(&[], &request, Reading::All, &case.base.join("beaten"));

        assert_eq!(ended.status, Some(4), "{:?}", ended.err);
        assert!(!marker.exists(), "no cross build ran");
        assert!(
            !ended.err_texts().iter().any(|line| line.starts_with("gate: the cross build")),
            "{:?}",
            ended.err
        );
        assert_eq!(
            outputs_said(&ended),
            ["gate-remote-outputs: 0"],
            "its TestResults glob matched nothing: {:?}",
            ended.err
        );
        assert!(!case.archive().exists(), "nothing is packed");
        case.ended_clean();
    }

    #[test]
    fn cross_build_is_ended_by_a_stop_and_brings_nothing_back() {
        let case = Case::new("cross-stopped");
        let commit = case.snapshot_holding(&[(".gitignore", "bin/\n")]);
        let marker = case.base.join("cross-started");
        let cross = format!(": > '{}'; sleep 600", marker.display());
        let keys = cross_keys("true", &cross);
        let request = case.outputs_request(&commit, &keys, &Manifest::default());
        let beaten = case.base.join("beaten");
        let run = thread::spawn(move || ran(&[], &request, Reading::All, &beaten));
        // A hang guard only: the wait is on the cross build's own marker.
        let guard = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while !marker.exists() && !run.is_finished() && std::time::Instant::now() < guard {
            thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(marker.exists(), "the cross build started");
        // The run adds the cross build's leader's start to its record once it started; only then may a stop signal it.
        let record = format!("{}.pgid", case.work());
        let names_a_start = || {
            fs::read(&record)
                .ok()
                .and_then(|bytes| gate_box_unix::lines::recorded_group(&bytes))
                .is_some_and(|recorded| recorded.started.is_some())
        };
        while !names_a_start() && !run.is_finished() && std::time::Instant::now() < guard {
            thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(names_a_start(), "the cross build's group and its leader's start are recorded");

        let mut stop = Command::new(env!("CARGO_BIN_EXE_gate-box"))
            .args(["box", "stop", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("gate-box starts");
        let mut stdin = stop.stdin.take().expect("stdin is piped");
        stdin
            .write_all(format!("{}\n", case.request(&commit, &keys)).as_bytes())
            .expect("the request is written");
        drop(stdin);
        let stopped = stop.wait_with_output().expect("the stop is waited for");
        let ended = run.join().expect("the run's reader ends");

        assert_eq!(stopped.status.code(), Some(0), "{}", String::from_utf8_lossy(&stopped.stderr));
        assert_eq!(ended.status, Some(1), "{:?}", ended.err);
        assert_said_then_not_brought_back(&ended, &cross_failed_line(143), CROSS_FAILED);
        assert!(outputs_said(&ended).is_empty(), "{:?}", ended.err);
        case.ended_clean();
    }

    #[test]
    fn a_run_with_yaat_s_trx_glob_packs_the_trx_and_box_outputs_sends_it_then_removes_it() {
        let case = Case::new("outputs-trx");
        let commit = case.snapshot_holding(&[(".gitignore", "bin/\n")]);
        let trx = "tests/Sim.Tests/bin/Release/net10.0/TestResults/sim.trx";
        let script = format!("mkdir -p \"$(dirname {trx})\" && echo '<TestRun/>' > {trx}");
        let request = case.outputs_request(&commit, &outputs_keys(&script, &[TRX_GLOB]), &Manifest::default());

        let ended = ran(&[], &request, Reading::All, &case.base.join("beaten"));

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(outputs_said(&ended), [packed_line(1)], "{:?}", ended.err);
        ended.protocol_bare();
        let (status, sent, err) = case.outputs_sent(&archive_name());
        assert_eq!(status, Some(0), "{err:?}");
        assert!(err.is_empty(), "{err:?}");
        assert!(!case.archive().exists(), "the archive sent is removed");
        assert_eq!(members_of(&sent), [trx], "the TRX below TestResults comes back");
        case.ended_clean();
    }

    #[test]
    fn a_file_the_pc_manifest_holds_unchanged_is_left_out_of_the_archive() {
        let case = Case::new("outputs-held");
        let commit = case.snapshot_holding(&[(".gitignore", "bin/\n")]);
        let script = "mkdir -p bin && echo same > bin/same.txt && echo new > bin/new.txt";
        let held = manifest_of(&[("bin/same.txt", b"same\n")]);
        let request = case.outputs_request(&commit, &outputs_keys(script, &["bin/**"]), &held);

        let ended = ran(&[], &request, Reading::All, &case.base.join("beaten"));

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(outputs_said(&ended), [packed_line(1)], "{:?}", ended.err);
        let archive = fs::read(case.archive()).expect("the archive is read");
        assert_eq!(members_of(&archive), ["bin/new.txt"], "the file the PC holds stays out");
        case.ended_clean();
    }

    #[test]
    fn a_failed_run_brings_back_only_the_tmp_dump_it_wrote_beside_an_old_one() {
        let case = Case::new("outputs-old-dump");
        let commit = case.snapshot_holding(&[(".gitignore", "bin/\n.tmp/\n")]);
        let keys = |script: &str| json!({ "Command": ["/bin/sh", "-c", script], "Outputs": ["bin/**"], "FailureOutputs": [".tmp/dumps/**"] });
        let first = keys("mkdir -p .tmp/dumps && echo old > .tmp/dumps/old.dmp");
        let request = case.outputs_request(&commit, &first, &Manifest::default());
        let ended = ran(&[], &request, Reading::All, &case.base.join("beaten-old"));
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(
            outputs_said(&ended),
            ["gate-remote-outputs: 0"],
            "a passing run packs no dump: {:?}",
            ended.err
        );

        let second = keys("mkdir -p .tmp/dumps && echo new > .tmp/dumps/new.dmp; exit 3");
        let request = case.outputs_request(&commit, &second, &Manifest::default());
        let ended = ran(&[], &request, Reading::All, &case.base.join("beaten-new"));

        assert_eq!(ended.status, Some(3), "the command's own status: {:?}", ended.err);
        assert_eq!(outputs_said(&ended), [packed_line(1)], "{:?}", ended.err);
        let archive = fs::read(case.archive()).expect("the archive is read");
        assert_eq!(
            members_of(&archive),
            [".tmp/dumps/new.dmp"],
            "the dump the run wrote comes back; the one an earlier run left stays, though the PC lacks it"
        );
        case.ended_clean();
    }

    #[test]
    fn under_outputs_written_a_passing_run_packs_only_the_files_its_command_wrote() {
        let case = Case::new("outputs-written");
        let commit = case.snapshot_holding(&[(".gitignore", "bin/\n")]);
        let first = outputs_keys(
            "mkdir -p bin && echo old > bin/old.txt && echo old > bin/changed.txt && echo old > bin/held.txt",
            &["bin/**"],
        );
        let request = case.outputs_request(&commit, &first, &Manifest::default());
        let ended = ran(&[], &request, Reading::All, &case.base.join("beaten-old"));
        assert_eq!(outputs_said(&ended), [packed_line(3)], "{:?}", ended.err);
        fs::remove_file(case.archive()).expect("the first archive is removed");

        let mut second = outputs_keys("echo changed > bin/changed.txt && echo new > bin/new.txt", &["bin/**"]);
        second["OutputsWritten"] = json!(true);
        let held = manifest_of(&[("bin/held.txt", b"pc-held\n")]);
        let request = case.outputs_request(&commit, &second, &held);
        let ended = ran(&[], &request, Reading::All, &case.base.join("beaten-new"));

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(outputs_said(&ended), [packed_line(2)], "{:?}", ended.err);
        let archive = fs::read(case.archive()).expect("the archive is read");
        assert_eq!(
            members_of(&archive),
            ["bin/changed.txt", "bin/new.txt"],
            "the file the PC lacks and the one it holds otherwise stay, as an earlier run left both"
        );
        case.ended_clean();
    }

    /// The idle heartbeat a waiting `outputs` call says.
    const IDLE_BEAT: &str = "gate-remote-heartbeat: 0";

    /// The `extra` payload keys of an `outputs` call that waits up to `ms` for the run that packs its archive.
    fn cut_wait(ms: u64) -> Value {
        json!({ "CutWaitMs": ms })
    }

    /// The bytes of a test archive.
    fn some_bytes() -> Vec<u8> {
        (0..=255_u8).cycle().take(70_001).collect()
    }

    /// The lines of `err` that are not idle heartbeats.
    fn beyond_beats(err: &[String]) -> Vec<&str> {
        err.iter().map(String::as_str).filter(|line| *line != IDLE_BEAT).collect()
    }

    /// Applies the `flock` `operation` to `file`; whether it was taken.
    fn flocked(file: &fs::File, operation: libc::c_int) -> bool {
        // SAFETY: `file` is open for the call; `flock` touches no memory.
        unsafe { libc::flock(file.as_raw_fd(), operation) == 0 }
    }

    /// A waiting `outputs` call ([`Case::waiting_outputs`]): the call and its stderr, read up to its first beat.
    struct Waiting {
        child: Child,
        stderr: BufReader<ChildStderr>,
    }

    impl Waiting {
        /// The call run to its end: its status, the bytes it sent and its lines on stderr after the first beat.
        fn ended(self) -> (Option<i32>, Vec<u8>, Vec<String>) {
            let Waiting { child, stderr } = self;
            // Stdout read to its end first: the archive can be more than a pipe holds.
            let ran = child.wait_with_output().expect("gate-box is waited for");
            let err = stderr.lines().map(|line| line.expect("stderr reads")).collect();
            (ran.status.code(), ran.stdout, err)
        }
    }

    impl Case {
        /// The case's output folder made, 0700, and `bytes` written at its archive's name; the archive's path.
        fn archive_made(&self, bytes: &[u8]) -> PathBuf {
            std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700)
                .create(format!("{}/outputs", self.root()))
                .expect("the output folder is made");
            let archive = self.archive();
            fs::write(&archive, bytes).expect("the archive is written");
            archive
        }

        /// `gate-box box --test-heartbeat-ms 50 outputs --stdin` for this case's archive, asking to wait up to `ms`
        /// (`CutWaitMs`), started, its stderr read up to its first idle heartbeat: the call is waiting.
        fn waiting_outputs(&self, ms: u64) -> Waiting {
            let (root, work) = (self.root(), self.work());
            let payload = json!({
                "Key": KEY,
                "Work": work,
                "OutputFolder": format!("{root}/outputs"),
                "Name": archive_name(),
                "CutWaitMs": ms,
            });
            let mut child = Command::new(env!("CARGO_BIN_EXE_gate-box"))
                .args(["box", "--test-heartbeat-ms", "50", "outputs", "--stdin"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("gate-box starts");
            let mut stdin = child.stdin.take().expect("stdin is piped");
            stdin
                .write_all(format!("{}\n", STANDARD.encode(payload.to_string())).as_bytes())
                .expect("the request is written");
            drop(stdin);
            let mut stderr = BufReader::new(child.stderr.take().expect("stderr is piped"));
            let mut line = String::new();
            while line.trim_end() != IDLE_BEAT {
                line.clear();
                assert!(stderr.read_line(&mut line).expect("stderr reads") > 0, "a beat before the end");
            }
            Waiting { child, stderr }
        }

        /// The work lock, made and held exclusively, as a run that is still going holds it.
        fn run_going(&self) -> fs::File {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(self.lock())
                .expect("the lock file opens");
            assert!(flocked(&file, libc::LOCK_EX | libc::LOCK_NB), "the work lock is taken");
            file
        }
    }

    #[test]
    fn outputs_with_a_cut_wait_sends_the_archive_once_its_pack_is_done() {
        let case = Case::new("outputs-cut-wait-pack");
        let commit = case.snapshot_holding(&[(".gitignore", "bin/\n.tmp/\n")]);
        let keys = json!({
            "Command": ["/bin/sh", "-c", "mkdir -p .tmp/dumps && echo new > .tmp/dumps/new.dmp; exit 3"],
            "Outputs": ["bin/**"],
            "FailureOutputs": [".tmp/dumps/**"],
        });
        let request = case.outputs_request(&commit, &keys, &Manifest::default());
        let beaten = case.base.join("beaten");
        let run = thread::spawn(move || ran(&["--test-box-pack-delay-ms", "1500"], &request, Reading::All, &beaten));
        let archive = case.archive();
        while !archive.exists() && !run.is_finished() {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(archive.exists(), "the run makes its archive");

        let (status, sent, err) = case.outputs_sent_as(&archive_name(), &cut_wait(10_000), &[]);
        let ended = run.join().expect("the run's reader ends");

        assert_eq!(status, Some(0), "{err:?}");
        assert!(beyond_beats(&err).is_empty(), "{err:?}");
        assert_eq!(members_of(&sent), [".tmp/dumps/new.dmp"], "the whole archive is sent");
        assert!(!archive.exists(), "the archive sent is removed");
        assert_eq!(ended.status, Some(3), "{:?}", ended.err);
    }

    #[test]
    fn outputs_with_a_cut_wait_waits_while_the_archive_is_locked() {
        let case = Case::new("outputs-cut-wait-locked");
        let bytes = some_bytes();
        let archive = case.archive_made(&bytes);
        let held = fs::File::open(&archive).expect("the archive opens");
        assert!(flocked(&held, libc::LOCK_SH), "the archive is held as a pack holds it");

        let waiting = case.waiting_outputs(120_000);
        // The call beat while the lock was held: it waited; only now is the lock let go.
        drop(held);
        let (status, sent, err) = waiting.ended();

        assert_eq!(status, Some(0), "{err:?}");
        assert!(beyond_beats(&err).is_empty(), "{err:?}");
        assert!(sent == bytes, "the archive's bytes, exactly: {} bytes came", sent.len());
        assert!(!archive.exists(), "the archive sent is removed");
    }

    #[test]
    fn outputs_with_a_cut_wait_and_no_archive_says_nothing_was_packed() {
        let case = Case::new("outputs-cut-wait-nothing");

        let (status, sent, err) = case.outputs_sent_as(&archive_name(), &cut_wait(10_000), &[]);

        assert_eq!(status, Some(0), "{err:?}");
        assert!(sent.is_empty(), "nothing is sent: {} bytes came", sent.len());
        assert_eq!(beyond_beats(&err), ["gate-remote-outputs: 0"]);
    }

    #[test]
    fn outputs_with_a_cut_wait_past_its_bound_says_the_run_is_still_going() {
        let case = Case::new("outputs-cut-wait-bound");
        let going = case.run_going();

        let (status, sent, err) = case.outputs_sent_as(&archive_name(), &cut_wait(300), &[]);
        drop(going);

        assert_eq!(status, Some(1), "{err:?}");
        assert!(sent.is_empty(), "nothing is sent: {} bytes came", sent.len());
        let line = format!(
            "gate: remote outputs archive {} is not finished: the run is still going after 1 s",
            archive_name()
        );
        assert_eq!(beyond_beats(&err), [line.as_str()]);
    }

    #[test]
    fn outputs_with_a_cut_wait_says_heartbeats_while_it_waits() {
        let case = Case::new("outputs-cut-wait-beats");
        let going = case.run_going();

        let (status, _, err) = case.outputs_sent_as(&archive_name(), &cut_wait(1000), &["--test-heartbeat-ms", "50"]);
        drop(going);

        assert_eq!(status, Some(1), "{err:?}");
        let beat = err.iter().position(|line| line == IDLE_BEAT);
        let going_line = err
            .iter()
            .position(|line| line.contains("is not finished: the run is still going after 1 s"));
        assert!(
            beat.is_some() && going_line.is_some() && beat < going_line,
            "a beat before the not-finished line: {err:?}"
        );
    }

    #[test]
    fn outputs_with_a_cut_wait_keeps_waiting_on_an_empty_archive() {
        let case = Case::new("outputs-cut-wait-empty");
        let archive = case.archive_made(b"");
        let bytes = some_bytes();
        let staged = case.base.join("staged.tar.zst");
        fs::write(&staged, &bytes).expect("the archive's bytes are staged");

        let waiting = case.waiting_outputs(120_000);
        // The call beat while the archive was empty: it waited. Put in place whole, so it never sees half of it.
        fs::rename(&staged, &archive).expect("the archive is filled");
        let (status, sent, err) = waiting.ended();

        assert_eq!(status, Some(0), "{err:?}");
        assert!(beyond_beats(&err).is_empty(), "{err:?}");
        assert!(sent == bytes, "the archive's bytes, exactly: {} bytes came", sent.len());
        assert!(!archive.exists(), "the archive sent is removed");
    }

    /// A call waiting for its run whose own caller goes stops waiting: it sends nothing, says nothing and exits 255, and
    /// the archive stays for the prune.
    #[test]
    fn outputs_with_a_cut_wait_whose_caller_goes_stops_waiting() {
        let case = Case::new("outputs-cut-wait-gone");
        let archive = case.archive_made(&some_bytes());
        let held = fs::File::open(&archive).expect("the archive opens");
        assert!(flocked(&held, libc::LOCK_SH), "the archive is held as a pack holds it");
        let Waiting { mut child, stderr } = case.waiting_outputs(120_000);
        // The caller goes: both of the call's streams lose their reader.
        drop(stderr);
        drop(child.stdout.take());

        let status = child.wait().expect("gate-box is waited for");
        drop(held);

        assert_eq!(status.code(), Some(255), "a gone caller ends the wait");
        assert!(archive.exists(), "an archive not sent stays");
    }

    #[test]
    fn a_pair_run_brings_back_from_its_main_tree_only() {
        let case = Case::new("outputs-pair");
        let commit = case.snapshot_holding(&[(".gitignore", "bin/\n")]);
        let script = "mkdir -p bin ../lib/bin && echo x > bin/x.txt && echo c > ../lib/c.txt && echo y > ../lib/bin/y.txt";
        let held = manifest_of(&[("a.txt", b"a\n")]);
        let mut keys = case.pair_with_lib();
        if let (Some(object), Some(outputs)) = (keys.as_object_mut(), outputs_keys(script, &["**/*.txt"]).as_object()) {
            object.extend(outputs.clone());
        }
        let request = case.outputs_request(&commit, &keys, &held);

        let ended = ran(&[], &request, Reading::All, &case.base.join("beaten"));

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(outputs_said(&ended), [packed_line(1)], "{:?}", ended.err);
        let back = ended
            .err
            .iter()
            .position(|line| unstamped(line).text.starts_with("gate: remote back commits: repo none, lib "));
        let packed = ended.err.iter().position(|line| *line == packed_line(1));
        assert!(
            back.is_some() && back < packed,
            "the back commits line, then the outputs line: {:?}",
            ended.err
        );
        let archive = fs::read(case.archive()).expect("the archive is read");
        assert_eq!(members_of(&archive), ["bin/x.txt"], "nothing of the sibling's tree comes back");
        case.ended_clean();
    }

    #[test]
    fn a_godot_console_command_with_a_version_runs_the_install_under_the_login_shell_s_godot_root() {
        let case = Case::new("godot");
        let root = case.base.join("godot root");
        let program = root.join("4.7.2").join(GODOT_PROGRAM);
        fs::create_dir_all(program.parent().expect("the program has a folder")).expect("the install is made");
        runnable(&program, "#!/bin/sh\nprintf '%s|%s\\n' \"$*\" \"$GODOT_PATH\"\n");
        // The login shell the box reads its PATH and Godot root from exports the root, then runs as `sh`.
        let shell = case.base.join("login-shell");
        runnable(
            &shell,
            &format!(
                "#!/bin/sh\nGATE_GODOT_ROOT='{}'\nexport GATE_GODOT_ROOT\nshift\nexec /bin/sh \"$@\"\n",
                root.display()
            ),
        );
        let commit = case.snapshot();
        let command = json!(["Godot_console", "--headless", "--path", "src/X", "--build-solutions", "--quit"]);
        let request = case.request(&commit, &json!({ "Command": command, "GodotVersion": "4.7.2" }));
        let ended = ran_in(&[], &request, Reading::All, &case.base.join("beaten"), Some(&shell));
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        let said = format!("--headless --path src/X --build-solutions --quit|{}", program.display());
        assert_eq!(texts(&ended.out), [said.as_str()], "{:?}", ended.err);
        assert!(ended.err_has(&started_line(NONCE)), "the start marker on standard error: {:?}", ended.err);
        case.ended_clean();
    }

    /// A case whose login shell exports `GATE_BLENDER_ROOT` as a root holding a Blender 5.2.2 install, or unsets it
    /// with `root` false, then runs as `sh`; the case, the root and the install's program.
    fn blender_case(name: &str, root: bool) -> (Case, PathBuf, PathBuf) {
        let case = Case::new(name);
        let blender_root = case.base.join("blender root");
        let program = blender_root.join("5.2.2").join(BLENDER_PROGRAM);
        fs::create_dir_all(program.parent().expect("the program has a folder")).expect("the install is made");
        runnable(&program, "#!/bin/sh\necho 'Blender 5.2.2 LTS'\n");
        let export = if root {
            format!("GATE_BLENDER_ROOT='{}'\nexport GATE_BLENDER_ROOT", blender_root.display())
        } else {
            "unset GATE_BLENDER_ROOT".to_owned()
        };
        let shell = case.base.join("login-shell");
        runnable(&shell, &format!("#!/bin/sh\n{export}\nshift\nexec /bin/sh \"$@\"\n"));
        (case, blender_root, program)
    }

    /// A command that says its `MY_BLENDER` and `OTHER_BLENDER`, `|`-joined, `unset` for one not set.
    const SAYS_BLENDER: [&str; 3] = ["/bin/sh", "-c", "printf '%s|%s\\n' \"${MY_BLENDER-unset}\" \"${OTHER_BLENDER-unset}\""];

    #[test]
    fn a_blender_version_sets_each_blender_engine_env_name_to_the_install_under_the_login_shell_s_blender_root() {
        let (case, _, program) = blender_case("blender", true);
        let commit = case.snapshot();
        let keys = json!({
            "Command": SAYS_BLENDER,
            "BlenderVersion": "5.2.2",
            "EngineEnv": { "MY_BLENDER": "blender", "OTHER_BLENDER": "blender" },
            "Env": { "MY_BLENDER": "/theirs/blender" },
        });
        let request = case.request(&commit, &keys);
        let ended = ran_in(
            &[],
            &request,
            Reading::All,
            &case.base.join("beaten"),
            Some(&case.base.join("login-shell")),
        );
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        let said = format!("{0}|{0}", program.display());
        assert_eq!(texts(&ended.out), [said.as_str()], "both names, over the caller's: {:?}", ended.err);
        case.ended_clean();
    }

    #[test]
    fn a_blender_version_with_no_install_ends_127_saying_why() {
        let keys = |version: &str| {
            json!({
                "Command": SAYS_BLENDER,
                "BlenderVersion": version,
                "EngineEnv": { "MY_BLENDER": "blender" },
            })
        };
        let (case, root, _) = blender_case("blender-none", true);
        let commit = case.snapshot();
        let shell = case.base.join("login-shell");
        let ended = ran_in(
            &[],
            &case.request(&commit, &keys("5.3.0")),
            Reading::All,
            &case.base.join("beaten"),
            Some(&shell),
        );
        assert_eq!(ended.status, Some(127), "{:?}", ended.err);
        assert!(ended.out.is_empty(), "the command never ran: {:?}", ended.out);
        let why = format!(
            "gate: could not resolve blender 5.3.0: GATE_BLENDER_ROOT {} holds no folder for blender 5.3.0",
            root.display()
        );
        assert!(ended.err.iter().any(|line| unstamped(line).text == why), "{:?}", ended.err);
        assert!(ended.err_has(&started_line(NONCE)), "after the start marker: {:?}", ended.err);
        case.ended_clean();

        let (case, _, _) = blender_case("blender-unset", false);
        let commit = case.snapshot();
        let shell = case.base.join("login-shell");
        let ended = ran_in(
            &[],
            &case.request(&commit, &keys("5.2.2")),
            Reading::All,
            &case.base.join("beaten"),
            Some(&shell),
        );
        assert_eq!(ended.status, Some(127), "{:?}", ended.err);
        let why = "gate: could not resolve blender 5.2.2: GATE_BLENDER_ROOT is not set";
        assert!(ended.err.iter().any(|line| unstamped(line).text == why), "{:?}", ended.err);
        case.ended_clean();
    }

    #[test]
    fn every_line_of_the_command_is_stamped_out_or_err_and_the_protocol_lines_are_bare() {
        let case = Case::new("stamped");
        let commit = case.snapshot();
        let beaten = case.base.join("beaten");
        let command = waits_for_a_beat("echo one; echo two >&2; echo three", &beaten);
        let ended = ran(
            &[],
            &case.request(&commit, &json!({"Command": command, "Timeout": 3600})),
            Reading::All,
            &beaten,
        );
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert!(ended.err_has(&started_line(NONCE)), "the start marker on standard error: {:?}", ended.err);
        let out: Vec<(Option<Tag>, &str)> = ended.out.iter().map(|line| (unstamped(line).tag, unstamped(line).text)).collect();
        assert_eq!(out, [(Some(Tag::Out), "one"), (Some(Tag::Out), "three")], "{:?}", ended.out);
        let two: Vec<Option<Tag>> = ended
            .err
            .iter()
            .filter(|line| unstamped(line).text == "two")
            .map(|line| unstamped(line).tag)
            .collect();
        assert_eq!(two, [Some(Tag::Err)], "{:?}", ended.err);
        for line in &ended.err {
            let read = unstamped(line);
            let protocol = read.text.starts_with("gate-remote-");
            assert!(protocol || read.tag.is_some(), "a line that is not a protocol line is stamped: {line}");
        }
        assert!(beaten.exists() && ended.adjusted(), "a heartbeat and the adjusted line: {:?}", ended.err);
        ended.protocol_bare();
        case.ended_clean();
    }

    #[test]
    fn the_root_line_comes_before_the_leader_s_spawn_whose_parent_is_the_box() {
        let case = Case::new("root");
        let commit = case.snapshot();
        let ended = ran(
            &[],
            &case.request(&commit, &json!({"Command": ["/bin/sh", "-c", "exit 0"]})),
            Reading::All,
            &case.base.join("beaten"),
        );
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        let lines = ended.process_lines();
        let (root_at, root) = *lines.iter().find(|(_, text)| text.starts_with("gate pid=")).expect("a root line");
        let (spawn_at, spawn) = *lines.iter().find(|(_, text)| text.starts_with("spawn pid=")).expect("a spawn line");
        assert!(root_at < spawn_at, "the root line first: {:?}", ended.err);
        assert_eq!(
            word(root, "ppid"),
            Some(std::process::id().to_string().as_str()),
            "the root is the box this case started: {root}"
        );
        assert_eq!(word(spawn, "ppid"), word(root, "pid"), "the leader's parent is the box: {spawn}");
        assert!(spawn.ends_with(" sh"), "the leader's image is its program's file name: {spawn}");
        let leader = word(spawn, "pid").expect("the spawn names its pid");
        let exit = format!("exit pid={leader} code=0 ran=");
        assert!(
            lines.iter().any(|(at, text)| *at > spawn_at && text.starts_with(&exit)),
            "the leader's exit: {:?}",
            ended.err
        );
        case.ended_clean();
    }

    /// Checks each exit line of `lines` comes after the spawn line of its pid.
    fn exits_follow_spawns(lines: &[(usize, &str)]) {
        for (at, text) in lines.iter().filter(|(_, text)| text.starts_with("exit pid=")) {
            let pid = word(text, "pid");
            assert!(
                lines
                    .iter()
                    .any(|(spawned, spawn)| spawned < at && spawn.starts_with("spawn pid=") && word(spawn, "pid") == pid),
                "{text} has no spawn before it: {lines:?}"
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_shell_s_background_sleep_has_its_spawn_and_exit_before_the_leader_s_exit() {
        let case = Case::new("descendant");
        let commit = case.snapshot();
        let command = json!(["/bin/sh", "-c", "sleep 0.2 & wait; exit 3"]);
        let ended = ran(
            &[],
            &case.request(&commit, &json!({"Command": command})),
            Reading::All,
            &case.base.join("beaten"),
        );
        assert_eq!(ended.status, Some(3), "{:?}", ended.err);
        let lines = ended.process_lines();
        let (_, leader) = *lines.iter().find(|(_, text)| text.starts_with("spawn pid=")).expect("the leader's spawn");
        let shell = word(leader, "pid").expect("the spawn names its pid");
        let found = lines
            .iter()
            .find(|(_, text)| text.starts_with("spawn pid=") && word(text, "ppid") == Some(shell))
            .copied();
        assert!(found.is_some(), "the sleep's spawn, its parent the shell: {:?}", ended.err);
        let (sleep_at, sleep) = found.expect("the sleep's spawn");
        let sleep_pid = word(sleep, "pid").expect("the spawn names its pid");
        let sleep_exit = lines
            .iter()
            .find(|(_, text)| text.starts_with(&format!("exit pid={sleep_pid} ")))
            .expect("the sleep's exit");
        assert!(sleep_exit.1.contains(" code=0 "), "{sleep_exit:?}");
        assert!(sleep_exit.0 > sleep_at);
        let sleep_said = lines.iter().filter(|(_, text)| word(text, "pid") == Some(sleep_pid)).count();
        assert_eq!(sleep_said, 2, "the sleep's spawn and exit, and no other line of it: {lines:?}");
        let leader_exit = lines
            .iter()
            .find(|(_, text)| text.starts_with(&format!("exit pid={shell} ")))
            .expect("the leader's exit");
        assert!(leader_exit.1.contains(" code=3 "), "{leader_exit:?}");
        assert!(leader_exit.0 > sleep_exit.0, "the sleep's exit before the leader's: {lines:?}");
        exits_follow_spawns(&lines);
        case.ended_clean();
    }

    /// The index and the figure of the one CPU line of `ended`.
    #[cfg(target_os = "macos")]
    fn cpu_said(ended: &Ended) -> (usize, CpuUsed) {
        let prefix = cpu_prefix(NONCE);
        let said: Vec<(usize, &str)> = (0..)
            .zip(&ended.err)
            .filter_map(|(at, line)| Some((at, line.strip_prefix(&prefix)?)))
            .collect();
        assert_eq!(said.len(), 1, "one CPU line: {:?}", ended.err);
        (said[0].0, cpu_used(said[0].1).expect("the line carries a figure"))
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_command_s_cpu_counts_the_child_it_waited_for_and_its_own_exit_line_does_not() {
        let case = Case::new("cpu-child");
        let commit = case.snapshot();
        let beaten = case.base.join("beaten");
        // The child ends by the CPU it has used itself, and not before its spawn line was read, however long either takes
        // on a loaded machine.
        let burn = format!(
            "perl -e 'my ($u, $s) = (0, 0); while ($u + $s < 0.5 || !-e $ARGV[0]) {{ ($u, $s) = times }}' '{}'; exit 3",
            beaten.with_extension("joined").display()
        );
        let ended = ran(
            &[],
            &case.request(&commit, &json!({"Command": ["/bin/sh", "-c", burn], "Timeout": 3600})),
            Reading::All,
            &beaten,
        );
        assert_eq!(ended.status, Some(3), "{:?}", ended.err);
        let (at, used) = cpu_said(&ended);
        let total = used.user + used.system;
        assert!(total >= 490_000, "the child's half second counts: {used:?}");
        assert!(used.at_least && used.processes >= 2, "the shell and its child, a floor: {used:?}");
        let adjusted = ended.err.iter().position(|line| line.starts_with(&adjusted_prefix(NONCE)));
        assert!(adjusted.is_some_and(|adjusted| adjusted < at), "after the adjusted line: {:?}", ended.err);

        let lines = ended.process_lines();
        let (_, leader) = *lines.iter().find(|(_, text)| text.starts_with("spawn pid=")).expect("the leader's spawn");
        let shell = word(leader, "pid").expect("the spawn names its pid");
        let exits: Vec<&str> = lines.iter().map(|(_, text)| *text).filter(|text| text.starts_with("exit pid=")).collect();
        let (own, others): (Vec<&str>, Vec<&str>) = exits.iter().partition(|text| word(text, "pid") == Some(shell));
        assert_eq!(own.len(), 1, "the leader's one exit line: {lines:?}");
        let own: f64 = word(own[0], "cpu")
            .and_then(|cpu| cpu.strip_suffix('s')?.parse().ok())
            .expect("the leader's exit line has its CPU");
        assert!(
            Duration::from_secs_f64(own) < Duration::from_micros(total),
            "the leader's own alone, {own} s of {used:?}"
        );
        assert!(
            others.iter().all(|text| word(text, "cpu").is_none()),
            "no other exit line has one: {lines:?}"
        );
        ended.protocol_bare();
        case.ended_clean();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_killed_command_that_burned_cpu_in_a_child_says_no_cpu_line() {
        let case = Case::new("cpu-killed");
        let commit = case.snapshot();
        // The shell waits for its child, and the kill ends both at once, so the shell never reaps the child's CPU.
        let burn = "perl -e '1 while 1'; exit 3";
        let request = case.request(&commit, &json!({"Command": ["/bin/sh", "-c", burn], "Timeout": 1}));
        // The whole machine free, so the ceiling's clock runs with wall time however loaded the machine is.
        let ended = ran(&["--test-box-free-percent", "100"], &request, Reading::All, &case.base.join("beaten"));
        assert_eq!(ended.status, Some(124), "{:?}", ended.err);
        let prefix = cpu_prefix(NONCE);
        assert!(!ended.err.iter().any(|line| line.starts_with(&prefix)), "no CPU line: {:?}", ended.err);
        let lines = ended.process_lines();
        let (_, leader) = *lines.iter().find(|(_, text)| text.starts_with("spawn pid=")).expect("the leader's spawn");
        let shell = word(leader, "pid").expect("the spawn names its pid");
        let exit = format!("exit pid={shell} signal=");
        assert!(
            lines.iter().any(|(_, text)| text.starts_with(&exit) && word(text, "cpu").is_some()),
            "the leader's own CPU is still on its exit line: {lines:?}"
        );
    }

    #[test]
    fn a_killed_run_gives_the_leader_s_exit_by_signal_and_no_process_line_after_its_final_lines() {
        let case = Case::new("killed-lines");
        let commit = case.snapshot();
        let request = case.request(&commit, &json!({"Command": ["/bin/sh", "-c", "sleep 600"], "Timeout": 1}));
        // The whole machine free, so the ceiling's clock runs with wall time however loaded the machine is.
        let ended = ran(&["--test-box-free-percent", "100"], &request, Reading::All, &case.base.join("beaten"));
        assert_eq!(ended.status, Some(124), "{:?}", ended.err);
        let tag = ended
            .err
            .iter()
            .position(|line| *line == killed_line(NONCE, BoxKill::TimedOut))
            .expect("the kill tag, bare");
        let lines = ended.process_lines();
        let (_, leader) = *lines.iter().find(|(_, text)| text.starts_with("spawn pid=")).expect("the leader's spawn");
        let shell = word(leader, "pid").expect("the spawn names its pid");
        let exit = lines
            .iter()
            .find(|(_, text)| text.starts_with(&format!("exit pid={shell} signal=")))
            .expect("the leader's exit, by a signal");
        assert!(exit.0 < tag, "the leader's exit before the kill lines: {:?}", ended.err);
        assert!(
            lines.iter().all(|(at, _)| *at < tag),
            "no process line after the kill lines: {:?}",
            ended.err
        );
        exits_follow_spawns(&lines);
        ended.protocol_bare();
    }

    /// The Unix second the drain cases judge at, through `--test-box-now`.
    const DRAIN_NOW: u64 = 1_800_000_000;

    /// The lines of a drain with no barrier, no ticket and nothing going.
    const OPEN_LINES: [&str; 3] = ["gate: drain barrier none", "gate: drain tickets 0", "gate: drain state open"];

    /// Runs `gate-box box --test-box-now <DRAIN_NOW> --test-box-drain-readable-only true drain --stdin` asking `action`
    /// of the root `root`; its status and its lines. The process scan counts only what it can read, so a process of
    /// another case caught mid-exec never holds this case's drain.
    fn drained(root: &str, action: &str) -> Ended {
        drained_at(root, action, DRAIN_NOW)
    }

    /// [`drained`] at the Unix second `now`.
    fn drained_at(root: &str, action: &str, now: u64) -> Ended {
        let request = STANDARD.encode(json!({ "Root": root, "Action": action }).to_string());
        let now = now.to_string();
        let mut child = Command::new(env!("CARGO_BIN_EXE_gate-box"))
            .args([
                "box",
                "--test-box-now",
                &now,
                "--test-box-drain-readable-only",
                "true",
                "drain",
                "--stdin",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("gate-box starts");
        let mut stdin = child.stdin.take().expect("stdin is piped");
        // A box that refuses the verb before reading its request closes stdin early; its lines are read all the same.
        let _ = stdin.write_all(format!("{request}\n").as_bytes());
        drop(stdin);
        ended_of(&child.wait_with_output().expect("gate-box is waited for"))
    }

    /// The JSON of the drain record `name` under the root `root`.
    fn drain_record(root: &str, name: &str) -> Value {
        let text = fs::read_to_string(format!("{root}/drain/{name}")).expect("the drain record is read");
        serde_json::from_str(&text).expect("the drain record is JSON")
    }

    /// The permission bits of `path`, looked at as itself.
    fn mode_of(path: &str) -> u32 {
        std::os::unix::fs::MetadataExt::mode(&fs::symlink_metadata(path).expect("the path is looked at")) & 0o7777
    }

    #[test]
    fn drain_raise_status_lift_round_trip() {
        let case = Case::new("drain-round-trip");
        let root = case.root();
        let raised = format!("gate: drain barrier {DRAIN_NOW} {}", DRAIN_NOW + 1800);
        let drained_lines = [raised.as_str(), "gate: drain tickets 0", "gate: drain state drained"];

        let raise = drained(&root, "raise");
        assert_eq!(raise.status, Some(0), "{:?}", raise.err);
        assert_eq!(raise.out, drained_lines);
        assert!(raise.err.is_empty(), "{:?}", raise.err);
        assert_eq!(
            drain_record(&root, "barrier"),
            json!({ "Raised": DRAIN_NOW, "Lapses": DRAIN_NOW + 1800, "Generation": 1 })
        );
        for folder in ["drain", "drain/tickets", "drain/sessions"] {
            assert_eq!(mode_of(&format!("{root}/{folder}")), 0o700, "{folder}");
        }

        let status = drained(&root, "status");
        assert_eq!(status.status, Some(0), "{:?}", status.err);
        assert_eq!(status.out, drained_lines);
        let again = drained(&root, "raise");
        assert_eq!(again.status, Some(0), "{:?}", again.err);
        assert_eq!(
            drain_record(&root, "barrier")["Generation"],
            json!(2),
            "a raise while one stands is one generation on"
        );

        let lift = drained(&root, "lift");
        assert_eq!(lift.status, Some(0), "{:?}", lift.err);
        assert_eq!(lift.out, OPEN_LINES);
        assert!(!Path::new(&format!("{root}/drain/barrier")).exists(), "the lift removes the barrier");
        assert_eq!(drain_record(&root, "lifted"), json!({ "At": DRAIN_NOW }));
        let after = drained(&root, "status");
        assert_eq!(after.status, Some(0), "{:?}", after.err);
        assert_eq!(after.out, OPEN_LINES);
    }

    #[test]
    fn drain_status_on_a_missing_root_reads_open() {
        let case = Case::new("drain-missing-root");
        let missing = case.base.join("missing");
        let root = missing.join("gate-remote");
        for action in ["status", "lift"] {
            let ended = drained(root.to_str().expect("the temp folder is UTF-8"), action);
            assert_eq!(ended.status, Some(0), "{action}: {:?}", ended.err);
            assert_eq!(ended.out, OPEN_LINES, "{action}");
            assert!(ended.err.is_empty(), "{action}: {:?}", ended.err);
        }
        assert!(!missing.exists(), "no root is made");

        let without_drain = drained(&case.root(), "status");
        assert_eq!(without_drain.status, Some(0), "{:?}", without_drain.err);
        assert_eq!(without_drain.out, OPEN_LINES);
        assert!(!Path::new(&format!("{}/drain", case.root())).exists(), "a root with no drain/ is left so");
    }

    /// A planted shape's name, how it is planted, and whether a file type is that shape.
    type Shape<'a> = (&'a str, &'a dyn Fn(), fn(&fs::FileType) -> bool);

    #[test]
    fn a_planted_drain_link_file_or_open_folder_is_moved_aside() {
        use std::os::unix::fs::PermissionsExt;
        let case = Case::new("drain-planted");
        let root = case.root();
        let drain = format!("{root}/drain");
        let moved = format!("{root}/drain.gate-moved-1");
        let standing = json!({ "Raised": DRAIN_NOW, "Lapses": DRAIN_NOW + 1800, "Generation": 1 }).to_string();
        let elsewhere = case.base.join("elsewhere");
        fs::create_dir(&elsewhere).expect("the link's target is made");
        fs::write(elsewhere.join("barrier"), &standing).expect("the target's barrier is written");
        let moved_line = format!(
            "gate: drain moved aside {} to drain.gate-moved-1: it was not the box's protected folder",
            escaped(&drain)
        );

        let plant_link = || std::os::unix::fs::symlink(&elsewhere, &drain).expect("the link is planted");
        let plant_file = || fs::write(&drain, &standing).expect("the file is planted");
        let plant_open_folder = || {
            fs::create_dir(&drain).expect("the folder is planted");
            fs::write(format!("{drain}/barrier"), &standing).expect("the folder's barrier is written");
            fs::set_permissions(&drain, fs::Permissions::from_mode(0o755)).expect("the folder is opened to others");
        };
        let shapes: [Shape<'_>; 3] = [
            ("link", &plant_link, fs::FileType::is_symlink),
            ("file", &plant_file, fs::FileType::is_file),
            ("open folder", &plant_open_folder, fs::FileType::is_dir),
        ];
        for (shape, plant, is_shape) in shapes {
            plant();
            let ended = drained(&root, "status");
            assert_eq!(ended.status, Some(0), "{shape}: {:?}", ended.err);
            assert_eq!(ended.out, OPEN_LINES, "{shape}: the planted barrier is never read");
            assert_eq!(ended.err, [moved_line.as_str()], "{shape}");
            let aside = fs::symlink_metadata(&moved).expect("the planted drain is moved aside");
            assert!(is_shape(&aside.file_type()), "{shape}: moved aside as itself");
            assert!(fs::symlink_metadata(&drain).expect("a drain is made").is_dir(), "{shape}");
            assert_eq!(mode_of(&drain), 0o700, "{shape}");

            fs::remove_dir_all(&drain).expect("the made drain is removed");
            if aside.is_dir() {
                fs::remove_dir_all(&moved).expect("the moved folder is removed");
            } else {
                fs::remove_file(&moved).expect("the moved link or file is removed");
            }
        }
        assert_eq!(
            fs::read_to_string(elsewhere.join("barrier")).expect("the link's target is untouched"),
            standing
        );
    }

    #[test]
    fn a_lapsed_barrier_reads_lapsed_and_is_recorded() {
        let case = Case::new("drain-lapsed");
        let root = case.root();
        let raise = drained(&root, "raise");
        assert_eq!(raise.status, Some(0), "{:?}", raise.err);
        let lapses = DRAIN_NOW + 1800;
        let lapsed = format!("gate: drain barrier lapsed {lapses}");
        let lapsed_lines = [lapsed.as_str(), "gate: drain tickets 0", "gate: drain state open"];

        let standing = drained_at(&root, "status", lapses - 1);
        assert_eq!(
            standing.out[0],
            format!("gate: drain barrier {DRAIN_NOW} {lapses}"),
            "it stands until its lapse"
        );
        let at_lapse = drained_at(&root, "status", lapses);
        assert_eq!(at_lapse.status, Some(0), "{:?}", at_lapse.err);
        assert_eq!(at_lapse.out, lapsed_lines);
        assert!(!Path::new(&format!("{root}/drain/barrier")).exists(), "the lapsed barrier is removed");
        assert_eq!(drain_record(&root, "lapsed"), json!({ "At": lapses }));
        let later = drained_at(&root, "status", lapses + 600);
        assert_eq!(later.out, lapsed_lines, "read again from the lapsed record");
    }

    #[test]
    fn an_unreadable_barrier_stands_as_raised() {
        let case = Case::new("drain-unreadable");
        let root = case.root();
        let raise = drained(&root, "raise");
        assert_eq!(raise.status, Some(0), "{:?}", raise.err);
        let barrier = format!("{root}/drain/barrier");
        fs::write(&barrier, "{not json").expect("the barrier is damaged");
        let written = fs::metadata(&barrier)
            .and_then(|metadata| metadata.modified())
            .expect("the barrier's last write is read")
            .duration_since(std::time::UNIX_EPOCH)
            .expect("after 1970")
            .as_secs();

        let within = drained_at(&root, "status", written + 1799);
        assert_eq!(within.status, Some(0), "{:?}", within.err);
        let stands = format!("gate: drain barrier {written} {}", written + 1800);
        assert_eq!(within.out, [stands.as_str(), "gate: drain tickets 0", "gate: drain state drained"]);
        let past = drained_at(&root, "status", written + 1800);
        assert_eq!(
            past.out[0],
            format!("gate: drain barrier lapsed {}", written + 1800),
            "for one lapse and no longer"
        );
    }

    #[test]
    fn a_planted_tickets_or_sessions_folder_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let case = Case::new("drain-planted-inner");
        let root = case.root();
        let raise = drained(&root, "raise");
        assert_eq!(raise.status, Some(0), "{:?}", raise.err);
        let (tickets, sessions) = (format!("{root}/drain/tickets"), format!("{root}/drain/sessions"));

        fs::remove_dir(&tickets).expect("the tickets folder is removed");
        fs::write(&tickets, "").expect("a file is planted at tickets");
        let as_file = drained(&root, "status");
        fs::remove_file(&tickets).expect("the planted file is removed");
        fs::set_permissions(&sessions, fs::Permissions::from_mode(0o755)).expect("sessions is opened to others");
        let as_open = drained(&root, "status");

        let refused = |path: &str| format!("gate: drain failed: {} is not the box user's own folder at mode 0700", escaped(path));
        assert_eq!(as_file.status, Some(1), "{:?}", as_file.err);
        assert_eq!(as_file.err, [refused(&tickets)]);
        assert!(as_file.out.is_empty(), "{:?}", as_file.out);
        assert_eq!(as_open.status, Some(1), "{:?}", as_open.err);
        assert_eq!(as_open.err, [refused(&sessions)]);
        assert_eq!(mode_of(&sessions), 0o755, "a planted folder within drain/ is left as it is");
    }

    #[test]
    fn a_drain_on_an_untrusted_root_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let case = Case::new("drain-untrusted");
        let root = case.root();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).expect("the root is opened to others");

        let ended = drained(&root, "raise");

        assert_eq!(ended.status, Some(1), "{:?}", ended.err);
        assert_eq!(ended.err.len(), 1, "{:?}", ended.err);
        let wanted = format!("gate: drain failed: the builder's work root is not locked down: {root} is not owned by ");
        assert!(ended.err[0].starts_with(&wanted), "{:?}", ended.err);
        assert!(ended.err[0].contains(" or is open to others; run the installer's "), "{:?}", ended.err);
        assert!(!Path::new(&format!("{root}/drain")).exists(), "nothing is made under a root not trusted");
    }

    /// Runs `gate-box box <words> --stdin` with `input` on its stdin; its status and its lines. A box that ends before
    /// reading all its input has its lines read all the same.
    fn boxed(words: &[&str], input: Vec<u8>) -> Ended {
        let mut child = Command::new(env!("CARGO_BIN_EXE_gate-box"))
            .arg("box")
            .args(words)
            .arg("--stdin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("gate-box starts");
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let writer = thread::spawn(move || stdin.write_all(&input));
        let ended = ended_of(&child.wait_with_output().expect("gate-box is waited for"));
        // A box refused before it reads its input closes stdin early, and the write fails; that is no failure here.
        drop(writer.join().expect("the input's writer ends"));
        ended
    }

    /// The payload keys naming the drain session `id` of the PC `pc1` and the repo `repo`.
    fn session_keys(id: &str) -> Value {
        json!({ "Session": id, "Pc": "pc1", "Repo": "repo" })
    }

    /// Runs `gate-box box --test-box-now <DRAIN_NOW> preflight --stdin` for the work folder of `case`, with `extra` keys
    /// set over its payload; its status and its lines.
    fn preflighted(case: &Case, extra: &Value) -> Ended {
        let now = DRAIN_NOW.to_string();
        boxed(
            &["--test-box-now", &now, "preflight"],
            format!("{}\n", case.request("", extra)).into_bytes(),
        )
    }

    /// The lines a call refused by the barrier raised at [`DRAIN_NOW`] says, at `place` in line.
    fn drain_refusal(place: &str) -> [String; 3] {
        [
            refused_line(NONCE, Refusal::Drain),
            format!("gate: drain place {place}"),
            format!("gate: drain barrier {DRAIN_NOW} {}", DRAIN_NOW + 1800),
        ]
    }

    /// The names in the drain folder `folder` of the root `root`, in order.
    fn drain_names(root: &str, folder: &str) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(format!("{root}/drain/{folder}"))
            .expect("the drain folder is listed")
            .map(|entry| entry.expect("an entry is read").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// Raises the barrier on the root `root` at [`DRAIN_NOW`].
    fn raised(root: &str) {
        let raise = drained(root, "raise");
        assert_eq!(raise.status, Some(0), "{:?}", raise.err);
    }

    #[test]
    fn a_preflight_under_a_barrier_refuses_75_after_its_version_line() {
        let case = Case::new("drain-preflight");
        let root = case.root();
        fs::remove_dir_all(case.bare()).expect("the bare repository is removed");
        raised(&root);

        let ended = preflighted(&case, &session_keys("s1"));

        assert_eq!(ended.status, Some(75), "{:?}", ended.err);
        assert!(!Path::new(&case.bare()).exists(), "a refused preflight makes no bare repository");
        assert_eq!(ended.out.len(), 1, "only the version line: {:?}", ended.out);
        assert!(ended.out[0].starts_with("gate: remote version "), "{:?}", ended.out);
        assert_eq!(ended.err, drain_refusal("1"));
        assert_eq!(
            drain_record(&root, "tickets/00000001-s1"),
            json!({ "Session": "s1", "Polled": DRAIN_NOW }),
            "the refused session takes ticket 1"
        );
    }

    #[test]
    fn a_no_ticket_preflight_under_a_barrier_refuses_and_takes_no_place() {
        let case = Case::new("drain-no-ticket");
        let root = case.root();
        raised(&root);

        let ended = preflighted(&case, &json!({ "Session": "s1", "Pc": "pc1", "Repo": "repo", "NoTicket": true }));

        assert_eq!(ended.status, Some(75), "{:?}", ended.err);
        assert_eq!(ended.err, drain_refusal("1"));
        assert!(drain_names(&root, "tickets").is_empty(), "no ticket is taken");
        let next = preflighted(&case, &session_keys("s2"));
        assert_eq!(next.err, drain_refusal("1"), "no place was taken ahead of the next session");
    }

    #[test]
    fn a_waiting_session_is_admitted_by_its_preflight_after_the_lift() {
        let case = Case::new("drain-after-lift");
        let root = case.root();
        raised(&root);
        let waiting = preflighted(&case, &session_keys("s1"));
        assert_eq!(waiting.status, Some(75), "{:?}", waiting.err);
        let lift = drained(&root, "lift");
        assert_eq!(lift.status, Some(0), "{:?}", lift.err);

        let admitted = preflighted(&case, &session_keys("s1"));

        assert_eq!(admitted.status, Some(0), "{:?}", admitted.err);
        assert!(
            admitted.out.first().is_some_and(|line| line.starts_with("gate: remote version ")),
            "{:?}",
            admitted.out
        );
        assert!(drain_names(&root, "tickets").is_empty(), "the admitted session gives up its ticket");
        assert_eq!(
            drain_record(&root, "sessions/s1"),
            json!({ "Pc": "pc1", "Repo": "repo", "Command": "", "Job": "", "Called": DRAIN_NOW })
        );
        assert_eq!(drain_names(&root, "sessions"), ["s1"], "the holder is removed at the call's end");
    }

    #[test]
    fn a_run_of_a_dead_session_under_a_barrier_is_refused_drain() {
        let case = Case::new("drain-run-dead");
        let commit = case.snapshot();
        let root = case.root();
        raised(&root);
        let now = DRAIN_NOW.to_string();

        let ended = ran(
            &["--test-box-now", &now],
            &case.request(&commit, &session_keys("s9")),
            Reading::All,
            &case.base.join("beaten"),
        );

        assert_eq!(ended.status, Some(75), "{:?}", ended.err);
        assert!(ended.out.is_empty(), "nothing ran: {:?}", ended.out);
        assert!(!ended.err_has(&started_line(NONCE)), "no start marker: {:?}", ended.err);
        let refusal = drain_refusal("1");
        let tag = ended.err.iter().position(|line| *line == refusal[0]);
        assert!(
            tag.is_some_and(|tag| ended.err.get(tag..tag + 3) == Some(&refusal[..])),
            "the drain tag, then the place and barrier lines, bare: {:?}",
            ended.err
        );
        ended.protocol_bare();
        assert!(drain_names(&root, "tickets").is_empty(), "a run takes no ticket");
        assert!(case.lock_free(), "the work lock is free");
    }

    #[test]
    fn a_box_run_whose_drain_lock_is_held_is_refused_busy() {
        let case = Case::new("drain-run-lock-held");
        let commit = case.snapshot();
        let root = case.root();
        // A raise and a lift leave `drain/` readied and no barrier standing.
        raised(&root);
        let lift = drained(&root, "lift");
        assert_eq!(lift.status, Some(0), "{:?}", lift.err);
        let lock = format!("{root}/drain/lock");
        let held = OpenOptions::new().read(true).write(true).open(&lock).expect("the drain lock opens");
        // SAFETY: `held` stays open, and its lock held, until the case ends.
        let locked = unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        assert_eq!(locked, 0, "the case holds the drain lock");

        let ended = ran(
            &["--test-box-drain-lock-ms", "50"],
            &case.request(&commit, &session_keys("s1")),
            Reading::All,
            &case.base.join("beaten"),
        );
        drop(held);

        assert_eq!(ended.status, Some(75), "{:?}", ended.err);
        assert!(ended.out.is_empty(), "nothing ran: {:?}", ended.out);
        assert!(!ended.err_has(&started_line(NONCE)), "no start marker: {:?}", ended.err);
        assert_eq!(
            ended.err,
            [
                refused_line(NONCE, Refusal::Busy),
                format!("gate: remote builder busy: the drain lock {} is held by another process", escaped(&lock))
            ],
            "the busy tag and line alone: {:?}",
            ended.err
        );
        ended.protocol_bare();
    }

    #[test]
    fn a_run_of_a_live_session_under_a_barrier_runs() {
        let case = Case::new("drain-run-live");
        let commit = case.snapshot();
        let root = case.root();
        raised(&root);
        let record = json!({ "Pc": "pc1", "Repo": "repo", "Command": "", "Job": "", "Called": DRAIN_NOW });
        fs::write(format!("{root}/drain/sessions/s1"), record.to_string()).expect("the session's record is written");
        let later = (DRAIN_NOW + 60).to_string();

        let ended = ran(
            &["--test-box-now", &later],
            &case.request(&commit, &session_keys("s1")),
            Reading::All,
            &case.base.join("beaten"),
        );

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert!(ended.err_has(&started_line(NONCE)), "the run started: {:?}", ended.err);
        assert_eq!(
            drain_record(&root, "sessions/s1"),
            json!({
                "Pc": "pc1",
                "Repo": "repo",
                "Command": "true",
                "Job": format!("gate-remote-{KEY}-0123456789ab"),
                "Called": DRAIN_NOW + 60
            }),
            "the run records its command and job, and its end"
        );
        assert_eq!(drain_names(&root, "sessions"), ["s1"], "the holder is removed at the run's end");
        case.ended_clean();
    }

    #[test]
    fn an_inputs_call_under_a_barrier_is_refused_before_its_manifest_is_read() {
        let case = Case::new("drain-inputs");
        let root = case.root();
        raised(&root);
        let now = DRAIN_NOW.to_string();
        let request = case.inputs_request_with("diff", &session_keys("s9"));

        let ended = boxed(&["--test-box-now", &now, "inputs"], format!("{request}\nnot a manifest\n").into_bytes());

        assert_eq!(ended.status, Some(75), "{:?}", ended.err);
        assert_eq!(ended.err, drain_refusal("1"), "refused drain, the manifest never read");
        assert!(ended.out.is_empty(), "{:?}", ended.out);
        assert!(!Path::new(&case.work()).exists(), "nothing is laid out");
    }

    #[test]
    fn outputs_of_a_dead_session_under_a_barrier_keeps_the_archive() {
        let case = Case::new("drain-outputs");
        let root = case.root();
        raised(&root);
        std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700)
            .create(format!("{root}/outputs"))
            .expect("the output folder is made");
        fs::write(case.archive(), b"archive bytes").expect("the archive is written");
        let now = DRAIN_NOW.to_string();

        let (status, sent, err) = case.outputs_sent_as(&archive_name(), &json!({ "Session": "s9" }), &["--test-box-now", &now]);

        assert_eq!(status, Some(0), "{err:?}");
        assert_eq!(sent, b"archive bytes", "the archive is sent");
        assert_eq!(err, ["gate: remote outputs kept: the builder is drained"]);
        assert!(case.archive().exists(), "and kept");
    }

    #[test]
    fn a_holder_is_not_inherited_by_the_routed_command() {
        let case = Case::new("drain-holder-cloexec");
        let commit = case.snapshot();
        let root = case.root();
        let (held, open) = (case.base.join("held.txt"), case.base.join("open.txt"));
        // The command lists the holders while it runs, then the files its own shell holds open.
        let script = format!(
            "ls '{root}/drain/sessions' > '{}'; /usr/sbin/lsof -a -p $$ -Fn > '{}'",
            held.display(),
            open.display()
        );
        let mut keys = session_keys("s1");
        keys["Command"] = json!(["/bin/sh", "-c", script]);

        let ended = ran(&[], &case.request(&commit, &keys), Reading::All, &case.base.join("beaten"));

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        let holders = fs::read_to_string(&held).expect("the holders were listed");
        assert!(
            holders.lines().any(|name| name.starts_with("s1.")),
            "the run held its holder while its command ran: {holders:?}"
        );
        let files = fs::read_to_string(&open).expect("the open files were listed");
        assert!(
            files.lines().any(|line| line.starts_with('n')),
            "lsof listed the shell's files: {files:?}"
        );
        assert!(!files.contains("/drain/"), "the command holds no file of the drain open: {files:?}");
        assert_eq!(drain_names(&root, "sessions"), ["s1"], "the holder is removed at the run's end");
    }

    #[test]
    fn a_descriptor_the_box_was_started_with_is_not_inherited_by_the_routed_command() {
        let case = Case::new("descriptor-cloexec");
        let commit = case.snapshot();
        let request = case.request(&commit, &json!({"Command": ["/bin/sh", "-c", "test ! -e /dev/fd/9"]}));
        let mut command = Command::new(env!("CARGO_BIN_EXE_gate-box"));
        // SAFETY: the closure runs in the child between fork and exec and calls only `dup2`, which is
        // async-signal-safe; it allocates nothing and takes no lock.
        unsafe {
            command.pre_exec(|| match libc::dup2(0, 9) {
                -1 => Err(std::io::Error::last_os_error()),
                _ => Ok(()),
            });
        }

        let ended = ran_as(command, &[], &request, Reading::All, &case.base.join("beaten"));

        assert_eq!(ended.status, Some(0), "the command has no descriptor 9: {:?}", ended.err);
    }

    #[test]
    fn a_session_with_a_job_is_not_removed_on_its_lease_alone() {
        let case = Case::new("drain-job-session");
        let root = case.root();
        raised(&root);
        let called_long_ago = |job: &str| json!({ "Pc": "pc1", "Repo": "repo", "Command": "x", "Job": job, "Called": DRAIN_NOW - 1000 });
        fs::write(format!("{root}/drain/sessions/s1"), called_long_ago("gate-remote-job").to_string()).expect("a record naming a job is written");
        fs::write(format!("{root}/drain/sessions/s2"), called_long_ago("").to_string()).expect("a record naming no job is written");
        // The job is live by its work folder's group record, which names it and a group still its run's: the leader of a
        // group of its own, started before the record was written.
        let mut leader = Command::new("/bin/sleep")
            .arg("600")
            .process_group(0)
            .spawn()
            .expect("the group's leader starts");
        fs::write(format!("{}.pgid", case.work()), format!("gate-remote-job\n{}\n", leader.id())).expect("the group record is written");

        let status = drained(&root, "status");
        leader.kill().expect("the leader is killed");
        leader.wait().expect("the leader is waited for");

        assert_eq!(status.status, Some(0), "{:?}", status.err);
        let sessions: Vec<&String> = status.out.iter().filter(|line| line.starts_with("gate: drain session ")).collect();
        assert_eq!(sessions.len(), 1, "{:?}", status.out);
        assert!(sessions[0].starts_with("gate: drain session 1000 "), "{:?}", status.out);
        assert_eq!(status.out.last().map(String::as_str), Some("gate: drain state waiting"));
        assert_eq!(drain_names(&root, "sessions"), ["s1"], "only the record naming no job is removed");
    }

    // The process scan is built for macOS only.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_process_naming_the_root_keeps_the_drain_waiting() {
        let case = Case::new("drain-process");
        let root = case.root();
        raised(&root);
        // The shell waits on its input itself, so no child of it outlives it, and its last argument names the root. It
        // says it runs before the status is asked: macOS's /bin/sh re-executes the shell it selects, and while that exec
        // is under way its arguments cannot be read, which the readable-only scan skips.
        let mut held = Command::new("/bin/sh")
            .args(["-c", "echo started; read line", "sh", &case.work()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("the shell starts");
        let pid = held.id();
        let mut said = String::new();
        BufReader::new(held.stdout.take().expect("stdout is piped"))
            .read_line(&mut said)
            .expect("the shell's line is read");
        assert_eq!(said, "started\n", "the shell runs");

        let waiting = drained(&root, "status");
        held.kill().expect("the shell is killed");
        held.wait().expect("the shell is waited for");
        let after = drained(&root, "status");

        assert_eq!(waiting.status, Some(0), "{:?}", waiting.err);
        assert!(
            waiting.out.contains(&format!("gate: drain process {pid} git")),
            "the shell naming the root is counted: {:?}",
            waiting.out
        );
        assert_eq!(waiting.out.last().map(String::as_str), Some("gate: drain state waiting"));
        assert_eq!(after.status, Some(0), "{:?}", after.err);
        assert_eq!(after.out.last().map(String::as_str), Some("gate: drain state drained"), "{:?}", after.out);
    }

    // The process scan is built for macOS only.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_box_preflight_polling_during_the_status_does_not_hold_the_drain() {
        let case = Case::new("drain-box-poll");
        let root = case.root();
        raised(&root);
        // A program at the box's own path, as each box call runs it, waiting on its input; its arguments name the root.
        std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700)
            .create(format!("{root}/bin"))
            .expect("the box's folder is made");
        let program = format!("{root}/bin/gate-box");
        // `cat` reads its input first, so it waits there before it would read the work folder it names.
        fs::copy("/bin/cat", &program).expect("a stand-in for the box is copied");
        let mut polling = Command::new(&program)
            .args(["-", &case.work()])
            .stdin(Stdio::piped())
            .spawn()
            .expect("the stand-in starts");

        let status = drained(&root, "status");
        polling.kill().expect("the stand-in is killed");
        polling.wait().expect("the stand-in is waited for");

        assert_eq!(status.status, Some(0), "{:?}", status.err);
        assert_eq!(
            status.out.last().map(String::as_str),
            Some("gate: drain state drained"),
            "{:?}",
            status.out
        );
    }

    #[test]
    fn an_inputs_call_on_an_untrusted_root_touches_no_drain() {
        use std::os::unix::fs::PermissionsExt;
        let case = Case::new("drain-inputs-untrusted");
        let root = case.root();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).expect("the root is opened to others");
        let now = DRAIN_NOW.to_string();
        let request = case.inputs_request_with("diff", &session_keys("s1"));

        let ended = boxed(&["--test-box-now", &now, "inputs"], format!("{request}\nnot a manifest\n").into_bytes());

        assert_ne!(ended.status, Some(0), "{:?}", ended.err);
        assert!(
            ended.err.iter().any(|line| line.contains("work root is not locked down")),
            "the root's own line: {:?}",
            ended.err
        );
        assert!(!Path::new(&format!("{root}/drain")).exists(), "nothing is made under drain/");
    }

    // The process scan is built for macOS only.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_run_without_a_session_keeps_the_drain_waiting() {
        let case = Case::new("drain-sessionless-run");
        let commit = case.snapshot();
        let root = case.root();
        // Two pipes the command waits on, outside the root: it says it is up on one, then waits to be let go on the other.
        let (up, go) = (case.base.join("up"), case.base.join("go"));
        for pipe in [&up, &go] {
            let made = Command::new("mkfifo").arg(pipe).status().expect("mkfifo runs");
            assert!(made.success(), "the pipe {} is made", pipe.display());
        }
        let script = r#"echo up > "$0"; read line < "$1""#;
        let keys = json!({ "Command": ["/bin/sh", "-c", script, up.to_str().expect("UTF-8"), go.to_str().expect("UTF-8")] });
        let request = case.request(&commit, &keys);
        let beaten = case.base.join("beaten");
        let run = thread::spawn(move || ran(&[], &request, Reading::All, &beaten));
        // Opened once the command writes to it: the run is going, its group recorded.
        fs::read_to_string(&up).expect("the command says it is up");
        raised(&root);

        let waiting = drained(&root, "status");
        fs::write(&go, "go\n").expect("the command is let go");
        let ended = run.join().expect("the run's thread ends");
        let after = drained(&root, "status");

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert!(
            waiting
                .out
                .iter()
                .any(|line| line.starts_with("gate: drain process ") && line.ends_with(" job")),
            "the run's group holds the drain: {:?}",
            waiting.out
        );
        assert_eq!(waiting.out.last().map(String::as_str), Some("gate: drain state waiting"));
        assert_eq!(after.out.last().map(String::as_str), Some("gate: drain state drained"), "{:?}", after.out);
    }

    // The process scan is built for macOS only.
    #[cfg(target_os = "macos")]
    #[test]
    fn drain_status_reads_drained_after_a_run_ends() {
        let case = Case::new("drain-after-run");
        let commit = case.snapshot();
        let root = case.root();
        let now = DRAIN_NOW.to_string();
        let ended = ran(
            &["--test-box-now", &now],
            &case.request(&commit, &session_keys("s1")),
            Reading::All,
            &case.base.join("beaten"),
        );
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        raised(&root);

        // Past the session's lease, its job's group gone with the run.
        let status = drained_at(&root, "status", DRAIN_NOW + 600);

        assert_eq!(status.status, Some(0), "{:?}", status.err);
        assert_eq!(
            status.out.last().map(String::as_str),
            Some("gate: drain state drained"),
            "{:?}",
            status.out
        );
        assert!(drain_names(&root, "sessions").is_empty(), "the dead session's record is removed");
    }

    /// An idle work folder of `case` and a leftover run folder in its own temp folder, both two days old; the
    /// variables an age prune of it runs with, the free space plenty.
    fn idle_work(case: &Case) -> (PathBuf, PathBuf, [(&'static str, String); 3]) {
        let two_days = std::time::Duration::from_hours(48);
        let work = PathBuf::from(case.work());
        fs::create_dir(&work).expect("the work folder is made");
        backdated(&work, two_days);
        let tmp = case.base.join("tmp");
        let leftover = tmp.join("gate.Ab3dE6g8");
        fs::create_dir_all(&leftover).expect("the leftover run folder is made");
        backdated(&leftover, two_days);
        let env = [
            ("GATE_BOX_TEST_TMP_ROOT", tmp.to_str().expect("the temp folder is UTF-8").to_owned()),
            ("GATE_BOX_TEST_FREE_BYTES", (1000u64 << 30).to_string()),
            ("GATE_BOX_TEST_TOTAL_BYTES", (1000u64 << 30).to_string()),
        ];
        (work, leftover, env)
    }

    #[test]
    fn a_prune_under_a_standing_barrier_prunes_nothing() {
        let case = Case::new("prune-drained");
        let (work, leftover, env) = idle_work(&case);
        raised(&case.root());
        let later = (DRAIN_NOW + 60).to_string();
        // A volume nearly full would have the floor pass remove the folder too.
        let env = [(env[0].0, env[0].1.as_str()), ("GATE_BOX_TEST_FREE_BYTES", "1")];

        let ended = pruned_with(&["--test-box-now", &later], &["--root", &case.root()], &env);

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(ended.out, ["gate: remote prune skipped: the builder is drained"]);
        assert!(ended.err.is_empty(), "{:?}", ended.err);
        assert!(work.exists() && leftover.exists(), "nothing is removed");
    }

    #[test]
    fn a_keyed_prune_under_a_barrier_keeps_every_key() {
        let case = Case::new("prune-keyed-drained");
        let commit = case.snapshot();
        let work = PathBuf::from(case.work());
        fs::create_dir(&work).expect("the work folder is made");
        raised(&case.root());
        let later = (DRAIN_NOW + 60).to_string();
        let never = "never-0123abcd";

        let ended = pruned_with(&["--test-box-now", &later], &["--root", &case.root(), "--keys", KEY, never], &[]);

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(
            ended.out,
            [
                format!("gate: remote kept {KEY}: the builder is drained"),
                format!("gate: remote kept {never}: the builder is drained"),
            ]
        );
        assert!(work.exists(), "the work folder is kept");
        assert_eq!(
            git(&[&case.bare_dir(), "rev-parse", &format!("refs/gate/{KEY}")]),
            commit,
            "the key's refs are kept"
        );
    }

    #[test]
    fn a_prune_after_the_lapse_sweeps() {
        let case = Case::new("prune-lapsed");
        let (work, leftover, env) = idle_work(&case);
        raised(&case.root());
        let lapsed = (DRAIN_NOW + 1800).to_string();
        let env = env.each_ref().map(|(name, value)| (*name, value.as_str()));

        let ended = pruned_with(&["--test-box-now", &lapsed], &["--root", &case.root()], &env);

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(
            ended.out.first().map(String::as_str),
            Some(format!("gate: remote pruned {KEY}: idle 48 h").as_str()),
            "{:?}",
            ended.out
        );
        assert!(!work.exists() && !leftover.exists(), "the sweep removes both");
    }

    /// Writes the root `root`'s count file, giving it `slots` builder slots.
    fn counted(root: &str, slots: u32) {
        fs::write(format!("{root}/slots.json"), json!({ "v": 1, "slots": slots }).to_string()).expect("the count file is written");
    }

    /// The JSON of slot `n`'s claim under the root `root`; `None` when it has none.
    fn claim(root: &str, n: usize) -> Option<Value> {
        let text = fs::read_to_string(format!("{root}/slots/{n}.json")).ok()?;
        Some(serde_json::from_str(&text).expect("a claim is JSON"))
    }

    /// The session slot `n`'s claim under the root `root` names.
    fn claimed_by(root: &str, n: usize) -> Option<String> {
        claim(root, n).and_then(|claim| claim["session"].as_str().map(str::to_owned))
    }

    /// The lines a call of the nonce `nonce` (`hold` for a hold) refused by a builder whose `slots` slots are all held
    /// says, a preflight's after its version line.
    fn full_lines(nonce: &str, slots: u32) -> [String; 2] {
        [
            refused_line(nonce, Refusal::Full),
            format!("gate: remote builder is full: {slots} of {slots} slots held"),
        ]
    }

    /// The key of a second work folder, never made by a case.
    const OTHER_KEY: &str = "other-0123abcd";

    /// The payload keys of a call of the session `id` for the work folder [`OTHER_KEY`] of the bare repository
    /// `<root>/other.git`, neither of them made.
    fn other_keys(case: &Case, id: &str) -> Value {
        let (root, work) = (case.root(), format!("{}/work/{OTHER_KEY}", case.root()));
        json!({
            "Session": id,
            "Pc": "pc1",
            "Repo": "other",
            "Key": OTHER_KEY,
            "Bare": format!("{root}/other.git"),
            "Work": work,
            "Lock": format!("{work}.lock"),
            "Index": format!("{work}.index"),
            "Job": format!("gate-remote-{OTHER_KEY}-0123456789ab"),
        })
    }

    /// The run of the session `id` checking out `commit`, at [`DRAIN_NOW`], read to its end.
    fn session_ran(case: &Case, commit: &str, id: &str) -> Ended {
        let now = DRAIN_NOW.to_string();
        ran(
            &["--test-box-now", &now, "--test-box-lock-wait-ms", "0"],
            &case.request(commit, &session_keys(id)),
            Reading::All,
            &case.base.join("beaten"),
        )
    }

    #[test]
    fn a_full_builder_refuses_a_second_session_s_preflight_until_the_first_run_ends() {
        let case = Case::new("slots-full");
        let commit = case.snapshot();
        let root = case.root();
        counted(&root, 1);

        let first = preflighted(&case, &session_keys("s1"));
        let held = claim(&root, 0);
        let refused = preflighted(&case, &other_keys(&case, "s2"));
        let made_work = Path::new(&format!("{root}/work/{OTHER_KEY}")).exists();
        let made_bare = Path::new(&format!("{root}/other.git")).exists();
        let run = session_ran(&case, &commit, "s1");
        let after_run = claim(&root, 0);
        let second = preflighted(&case, &other_keys(&case, "s2"));

        assert_eq!(first.status, Some(0), "{:?}", first.err);
        let held = held.expect("the first session holds slot 0");
        assert_eq!(held["kind"], json!("session"), "{held}");
        assert_eq!(held["session"], json!("s1"), "{held}");
        assert_eq!(held["pc"], json!("pc1"), "{held}");
        assert_eq!(refused.status, Some(75), "{:?}", refused.err);
        assert_eq!(refused.out.len(), 2, "the version line, then the box slots line: {:?}", refused.out);
        assert!(refused.out[0].starts_with("gate: remote version "), "{:?}", refused.out);
        assert!(
            refused.out[1].starts_with("gate: remote box slots ") && refused.out[1].contains(r#""session":"s1""#),
            "{:?}",
            refused.out
        );
        assert_eq!(refused.err, full_lines(NONCE, 1));
        assert!(!made_work, "a refused preflight makes no work folder");
        assert!(!made_bare, "nor a bare repository");
        assert_eq!(run.status, Some(0), "the run keeps its preflight's slot: {:?}", run.err);
        assert_eq!(after_run, None, "the run's end lets its slot go");
        assert_eq!(second.status, Some(0), "{:?}", second.err);
        assert_eq!(claimed_by(&root, 0).as_deref(), Some("s2"));
    }

    #[test]
    fn a_session_s_second_preflight_keeps_its_slot_and_takes_no_second() {
        let case = Case::new("slots-kept");
        let root = case.root();
        counted(&root, 2);

        let first = preflighted(&case, &session_keys("s1"));
        let again = preflighted(&case, &session_keys("s1"));
        let after_again = claim(&root, 1);
        let other = preflighted(&case, &other_keys(&case, "s2"));

        assert_eq!(first.status, Some(0), "{:?}", first.err);
        assert_eq!(again.status, Some(0), "{:?}", again.err);
        assert_eq!(after_again, None, "the second preflight takes no slot");
        assert_eq!(other.status, Some(0), "a second session finds slot 1 free: {:?}", other.err);
        assert_eq!(claimed_by(&root, 0).as_deref(), Some("s1"));
        assert_eq!(claimed_by(&root, 1).as_deref(), Some("s2"));
    }

    /// The preflight of `case` with `extra` keys at [`DRAIN_NOW`], failing past its slot take: its bare repository is missing
    /// and cannot be made.
    fn preflighted_with_no_bare(case: &Case, extra: &Value) -> Ended {
        use std::os::unix::fs::PermissionsExt;

        let root = case.root();
        // The folders the admission and the slot take write in are there, the bare's lock file is already there so it
        // opens, and the root itself takes no new entry, so the missing bare repository cannot be made.
        for folder in ["drain/tickets", "drain/sessions", "slots"] {
            std::os::unix::fs::DirBuilderExt::mode(fs::DirBuilder::new().recursive(true), 0o700)
                .create(format!("{root}/{folder}"))
                .expect("the root's folder is made");
        }
        fs::remove_dir_all(case.bare()).expect("the bare repository is removed");
        fs::write(format!("{}.lock", case.bare()), "").expect("the bare's lock file is there");
        fs::set_permissions(&root, fs::Permissions::from_mode(0o500)).expect("the root is made read-only");

        let failed = preflighted(case, extra);
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).expect("the root is made writable again");
        failed
    }

    #[test]
    fn a_preflight_that_fails_after_its_slot_take_leaves_no_claim() {
        let case = Case::new("slots-failed-preflight");
        let root = case.root();
        counted(&root, 1);
        let failed = preflighted_with_no_bare(&case, &session_keys("s1"));

        assert!(failed.status.is_some_and(|status| status != 0 && status != 75), "{:?}", failed.err);
        assert!(
            failed
                .err
                .last()
                .is_some_and(|line| line.starts_with("gate: remote git init --bare failed")),
            "the git step's line: {:?}",
            failed.err
        );
        assert_eq!(claim(&root, 0), None, "the failed preflight's slot is let go");
        assert!(!failed.err.iter().any(|line| line.contains("slot release failed")), "{:?}", failed.err);
    }

    #[test]
    fn with_no_count_file_a_preflight_and_its_run_take_no_slot() {
        let case = Case::new("slots-uncounted");
        let commit = case.snapshot();
        let root = case.root();

        let preflight = preflighted(&case, &session_keys("s1"));
        let run = session_ran(&case, &commit, "s1");

        assert_eq!(preflight.status, Some(0), "{:?}", preflight.err);
        assert_eq!(run.status, Some(0), "{:?}", run.err);
        assert!(!Path::new(&format!("{root}/slots")).exists(), "no slot folder is made");
    }

    #[test]
    fn an_unparsable_count_file_is_said_and_takes_no_slot() {
        let case = Case::new("slots-unparsable");
        let root = case.root();
        fs::write(format!("{root}/slots.json"), "not a count").expect("the count file is written");

        let first = preflighted(&case, &session_keys("s1"));
        let other = preflighted(&case, &other_keys(&case, "s2"));

        for ended in [&first, &other] {
            assert_eq!(ended.status, Some(0), "{:?}", ended.err);
            assert_eq!(ended.err.len(), 1, "{:?}", ended.err);
            assert!(
                ended.err[0].starts_with("gate box: the builder's slot count cannot be read, so it takes no slot: ")
                    && ended.err[0].contains("slots.json: it is not JSON"),
                "{:?}",
                ended.err
            );
        }
        assert!(!Path::new(&format!("{root}/slots")).exists(), "no slot folder is made");
    }

    #[test]
    fn a_second_run_call_of_a_session_refused_busy_keeps_the_live_run_s_claim() {
        let case = Case::new("slots-busy");
        let commit = case.snapshot();
        let root = case.root();
        counted(&root, 1);
        let first = preflighted(&case, &session_keys("s1"));
        assert_eq!(first.status, Some(0), "{:?}", first.err);
        let (started, go) = (case.base.join("started"), case.base.join("go"));
        let mut keys = session_keys("s1");
        keys["Command"] = json!(["/bin/sh", "-c", waits_for_go(&started, &go)]);
        let request = case.request(&commit, &keys);
        let beaten = case.base.join("beaten");
        let now = DRAIN_NOW.to_string();
        let live = thread::spawn(move || ran(&["--test-box-now", &now], &request, Reading::All, &beaten));
        waited_for("the live run's command", || started.exists() || live.is_finished());
        assert!(started.exists(), "the live run's command started");

        let second = session_ran(&case, &commit, "s1");
        let while_live = claim(&root, 0);
        fs::write(&go, "").expect("the go marker is made");
        let ended = live.join().expect("the live run's reader ends");

        assert_eq!(second.status, Some(75), "{:?}", second.err);
        let tag = second.err.iter().position(|line| *line == refused_line(NONCE, Refusal::Busy));
        assert!(
            tag.is_some_and(|tag| second.err_texts().get(tag + 1) == Some(&busy_line(KEY).as_str())),
            "the busy tag, then the busy line: {:?}",
            second.err
        );
        assert_eq!(
            while_live.as_ref().and_then(|claim| claim["session"].as_str()),
            Some("s1"),
            "the live run's claim is still there: {while_live:?}"
        );
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(claim(&root, 0), None, "the live run's end lets the slot go");
    }

    /// The payload keys naming the critical drain session `id` of the PC `pc1` and the repo `bench`.
    fn critical_keys(id: &str) -> Value {
        json!({ "Session": id, "Pc": "pc1", "Repo": "bench", "Critical": true })
    }

    /// The preflight of `case` with `extra` keys set over its payload, at the Unix second `now` and with the seams `seams`.
    fn preflight_at(case: &Case, now: u64, seams: &[&str], extra: &Value) -> Ended {
        let now = now.to_string();
        let words = [&["--test-box-now", &now], seams, &["preflight"]].concat();
        boxed(&words, format!("{}\n", case.request("", extra)).into_bytes())
    }

    /// The run of `case` checking out `commit` with `extra` keys set over its payload, at the Unix second `now` and with the
    /// seams `seams`, read to its end.
    fn run_at(case: &Case, commit: &str, now: u64, seams: &[&str], extra: &Value) -> Ended {
        let now = now.to_string();
        let words = [&["--test-box-now", &now], seams].concat();
        ran(&words, &case.request(commit, extra), Reading::All, &case.base.join("beaten"))
    }

    /// A preflight at `now` that passes.
    fn preflight_passes(case: &Case, now: u64, extra: &Value) {
        let passed = preflight_at(case, now, &[], extra);
        assert_eq!(passed.status, Some(0), "{:?}", passed.err);
    }

    /// Asserts the preflight `ended` was refused `refusal` with `line`, after its version line and its box slots line.
    fn preflight_refused(ended: &Ended, refusal: Refusal, line: &str) {
        assert_eq!(ended.status, Some(75), "{:?}", ended.err);
        assert_eq!(ended.out.len(), 2, "{:?}", ended.out);
        assert!(ended.out[0].starts_with("gate: remote version "), "{:?}", ended.out);
        assert!(ended.out[1].starts_with("gate: remote box slots "), "{:?}", ended.out);
        assert_eq!(ended.err, [refused_line(NONCE, refusal), line.to_owned()]);
    }

    /// Asserts the run `ended` was refused `refusal` with `line`, both bare and last, its command never started.
    fn run_refused(ended: &Ended, refusal: Refusal, line: &str) {
        assert_eq!(ended.status, Some(75), "{:?}", ended.err);
        assert!(ended.err.ends_with(&[refused_line(NONCE, refusal), line.to_owned()]), "{:?}", ended.err);
        assert!(!ended.err_has(&started_line(NONCE)), "the command never started: {:?}", ended.err);
    }

    /// The Unix second `second` as a claim says it.
    fn utc(second: u64) -> String {
        jiff::Timestamp::from_second(i64::try_from(second).expect("a second"))
            .expect("a time")
            .to_string()
    }

    /// The line a refusal says of the critical claim `bench` made at [`DRAIN_NOW`] and naming no command.
    fn measuring_line() -> String {
        format!("gate: remote builder is held for a measuring run of bench since {}", utc(DRAIN_NOW))
    }

    /// The line of a critical run that waits for the one session `repo`, whose record names no command.
    const GOING_LINE: &str = "gate: waiting for the builder to empty: 1 still going: repo";
    /// The line of a critical run on a builder with no slot count.
    const UNCOUNTED_LINE: &str = "gate: a critical run needs the builder's slot count; run gate push";

    /// Sets when the critical claim under the root `root` got the builder to the Unix second `second`.
    fn set_admitted(root: &str, second: u64) {
        let mut held = claim(root, 64).expect("the critical claim");
        held["admitted"] = json!(utc(second));
        fs::write(format!("{root}/slots/64.json"), held.to_string()).expect("the claim is written");
    }

    #[test]
    fn a_critical_preflight_on_an_idle_builder_gets_it_and_its_run_lets_it_go() {
        let case = Case::new("critical-idle");
        let commit = case.snapshot();
        let root = case.root();
        counted(&root, 1);
        let seen = case.base.join("seen.json");
        let mut keys = critical_keys("c1");
        keys["Command"] = json!(["/bin/cp", format!("{root}/slots/64.json"), seen]);

        preflight_passes(&case, DRAIN_NOW, &critical_keys("c1"));
        let held = claim(&root, 64).expect("the critical claim");
        let numbered = claim(&root, 0);
        let run = run_at(&case, &commit, DRAIN_NOW + 1, &[], &keys);

        assert_eq!(held["critical"], json!(true), "{held}");
        assert_eq!(held["admitted"], json!(utc(DRAIN_NOW)), "{held}");
        assert_eq!(numbered, None, "it takes no numbered slot");
        assert_eq!(run.status, Some(0), "{:?}", run.err);
        let seen: Value = serde_json::from_str(&fs::read_to_string(&seen).expect("the command read the claim")).expect("a claim is JSON");
        assert!(
            seen["command"].as_str().is_some_and(|command| command.starts_with("/bin/cp ")),
            "the run call adds its command to the claim: {seen}"
        );
        assert_eq!(seen["admitted"], json!(utc(DRAIN_NOW)), "and keeps its first stamp: {seen}");
        assert_eq!(claim(&root, 64), None, "the run's end lets the builder go");
    }

    #[test]
    fn a_critical_preflight_with_work_going_is_refused_going_and_keeps_its_claim_until_it_gets_the_builder() {
        let case = Case::new("critical-going");
        let commit = case.snapshot();
        let root = case.root();
        counted(&root, 2);
        preflight_passes(&case, DRAIN_NOW, &session_keys("s1"));

        let going = preflight_at(&case, DRAIN_NOW, &[], &critical_keys("c1"));
        let waiting = claim(&root, 64).expect("the refused preflight's claim stays");
        let again = preflight_at(&case, DRAIN_NOW + 1, &[], &critical_keys("c1"));
        let second = preflight_at(&case, DRAIN_NOW + 1, &[], &other_keys(&case, "s2"));
        let own = preflight_at(&case, DRAIN_NOW + 2, &[], &session_keys("s1"));
        let run = run_at(&case, &commit, DRAIN_NOW + 3, &[], &session_keys("s1"));
        let after_run = claim(&root, 64);
        let got = preflight_at(&case, DRAIN_NOW + 4, &[], &critical_keys("c1"));

        preflight_refused(&going, Refusal::Going, GOING_LINE);
        assert_eq!(waiting["critical"], json!(true), "{waiting}");
        assert!(waiting.get("admitted").is_none(), "it has not got the builder: {waiting}");
        preflight_refused(&again, Refusal::Going, GOING_LINE);
        preflight_refused(&second, Refusal::Critical, &measuring_line());
        assert!(!Path::new(&format!("{root}/other.git")).exists(), "a refused preflight makes nothing");
        assert_eq!(own.status, Some(0), "a session with a live claim passes: {:?}", own.err);
        assert_eq!(run.status, Some(0), "and runs: {:?}", run.err);
        assert_eq!(after_run, Some(waiting), "nothing changes the critical claim meanwhile");
        assert_eq!(got.status, Some(0), "{:?}", got.err);
        assert_eq!(claim(&root, 64).expect("the critical claim")["admitted"], json!(utc(DRAIN_NOW + 4)));
    }

    #[test]
    fn a_critical_session_that_has_the_builder_is_refused_going_beside_other_work_and_keeps_its_stamp() {
        let case = Case::new("critical-own-going");
        let commit = case.snapshot();
        let root = case.root();
        counted(&root, 2);
        preflight_passes(&case, DRAIN_NOW, &session_keys("s1"));
        let other = format!("{root}/slots/0.json");
        let text = fs::read_to_string(&other).expect("the ordinary claim");
        fs::remove_file(&other).expect("the ordinary claim is taken away");
        preflight_passes(&case, DRAIN_NOW, &critical_keys("c1"));
        let held = claim(&root, 64);
        fs::write(&other, text).expect("the ordinary claim is put back");

        let run = run_at(&case, &commit, DRAIN_NOW + 1, &[], &critical_keys("c1"));
        let after_run = claim(&root, 64);
        let preflight = preflight_at(&case, DRAIN_NOW + 2, &[], &critical_keys("c1"));

        run_refused(&run, Refusal::Going, GOING_LINE);
        assert_eq!(after_run, held);
        preflight_refused(&preflight, Refusal::Going, GOING_LINE);
        assert_eq!(claim(&root, 64), held);
    }

    #[test]
    fn the_going_line_names_the_command_of_a_session_s_record_when_its_claim_has_none() {
        let case = Case::new("critical-going-command");
        let commit = case.snapshot();
        let root = case.root();
        counted(&root, 2);
        preflight_passes(&case, DRAIN_NOW, &session_keys("s1"));
        let run = run_at(&case, &commit, DRAIN_NOW + 1, &[], &session_keys("s1"));
        assert_eq!(run.status, Some(0), "{:?}", run.err);
        preflight_passes(&case, DRAIN_NOW + 2, &session_keys("s1"));
        let ordinary = claim(&root, 0).expect("the ordinary claim");

        let going = preflight_at(&case, DRAIN_NOW + 3, &[], &critical_keys("c1"));

        assert_eq!(ordinary["command"], json!(""), "a preflight's claim names no command: {ordinary}");
        preflight_refused(&going, Refusal::Going, &format!("{GOING_LINE}: true"));
        assert_eq!(claim(&root, 0), Some(ordinary), "the claim is only read");
    }

    #[test]
    fn a_critical_session_s_second_preflight_keeps_its_first_stamp() {
        let case = Case::new("critical-again");
        let root = case.root();
        counted(&root, 1);

        preflight_passes(&case, DRAIN_NOW, &critical_keys("c1"));
        preflight_passes(&case, DRAIN_NOW + 9, &critical_keys("c1"));

        assert_eq!(claim(&root, 64).expect("the critical claim")["admitted"], json!(utc(DRAIN_NOW)));
    }

    #[test]
    fn a_critical_call_behind_another_s_claim_is_refused_critical_and_writes_none() {
        let case = Case::new("critical-behind");
        let commit = case.snapshot();
        let root = case.root();
        counted(&root, 1);
        preflight_passes(&case, DRAIN_NOW, &critical_keys("c1"));
        let held = claim(&root, 64);

        let preflight = preflight_at(&case, DRAIN_NOW + 1, &[], &critical_keys("c2"));
        let run = run_at(&case, &commit, DRAIN_NOW + 1, &[], &critical_keys("c2"));

        preflight_refused(&preflight, Refusal::Critical, &measuring_line());
        run_refused(&run, Refusal::Critical, &measuring_line());
        assert_eq!(claim(&root, 64), held);
    }

    #[test]
    fn a_critical_call_on_a_builder_with_no_count_is_refused_uncounted_and_changes_nothing() {
        let case = Case::new("critical-uncounted");
        let commit = case.snapshot();
        let root = case.root();

        let bare = preflight_at(&case, DRAIN_NOW, &[], &critical_keys("c1"));
        let run = run_at(&case, &commit, DRAIN_NOW, &[], &critical_keys("c1"));
        let made = Path::new(&format!("{root}/slots")).exists();
        counted(&root, 1);
        preflight_passes(&case, DRAIN_NOW + 1, &session_keys("s1"));
        preflight_refused(&preflight_at(&case, DRAIN_NOW + 1, &[], &critical_keys("c1")), Refusal::Going, GOING_LINE);
        let held = claim(&root, 64);
        fs::remove_file(format!("{root}/slots.json")).expect("the count file is removed");
        let own = preflight_at(&case, DRAIN_NOW + 2, &[], &critical_keys("c1"));
        let kept = preflight_at(&case, DRAIN_NOW + 3, &[], &session_keys("s1"));
        let ordinary_claim = claim(&root, 0);
        let ordinary = preflight_at(&case, DRAIN_NOW + 3, &[], &other_keys(&case, "s2"));

        assert_eq!(bare.status, Some(75), "{:?}", bare.err);
        assert_eq!(bare.out.len(), 1, "a root without slots says no slots line: {:?}", bare.out);
        assert_eq!(bare.err, [refused_line(NONCE, Refusal::Uncounted), UNCOUNTED_LINE.to_owned()]);
        run_refused(&run, Refusal::Uncounted, UNCOUNTED_LINE);
        assert!(!made, "no slots folder is made");
        preflight_refused(&own, Refusal::Uncounted, UNCOUNTED_LINE);
        assert_eq!(kept.status, Some(0), "a session with a live claim passes: {:?}", kept.err);
        assert!(ordinary_claim.is_some(), "and keeps it");
        assert_eq!(
            ordinary.status,
            Some(75),
            "no count admits nobody beside a critical claim: {:?}",
            ordinary.err
        );
        assert!(ordinary.err_has(&refused_line(NONCE, Refusal::Critical)), "{:?}", ordinary.err);
        assert_eq!(claim(&root, 64), held, "the claim is as it was");
    }

    #[test]
    fn a_call_with_no_session_passes_beside_a_critical_claim_and_changes_nothing() {
        let case = Case::new("critical-no-session");
        let root = case.root();
        counted(&root, 1);
        preflight_passes(&case, DRAIN_NOW, &critical_keys("c1"));
        let held = claim(&root, 64);

        preflight_passes(&case, DRAIN_NOW + 1, &json!({}));

        assert!(held.is_some(), "the critical claim stands");
        assert_eq!(claim(&root, 64), held);
        assert_eq!(claim(&root, 0), None);
    }

    #[test]
    fn a_critical_run_call_whose_claim_lapsed_gets_the_builder_anew() {
        let case = Case::new("critical-lapsed");
        let commit = case.snapshot();
        let root = case.root();
        counted(&root, 1);
        let (started, go) = (case.base.join("started"), case.base.join("go"));
        let mut keys = critical_keys("c1");
        keys["Command"] = json!(["/bin/sh", "-c", waits_for_go(&started, &go)]);
        let request = case.request(&commit, &keys);
        let beaten = case.base.join("beaten");
        let now = (DRAIN_NOW + 9).to_string();
        let live = thread::spawn(move || ran(&["--test-box-now", &now], &request, Reading::All, &beaten));
        waited_for("the live run's command", || started.exists() || live.is_finished());
        assert!(started.exists(), "the live run's command started");

        let held = claim(&root, 64);
        let busy = run_at(&case, &commit, DRAIN_NOW + 10, &ONE_TRY, &critical_keys("c1"));
        let after_busy = claim(&root, 64);
        fs::write(&go, "").expect("the go marker is made");
        let ended = live.join().expect("the live run's reader ends");

        let held = held.expect("the run takes the critical claim");
        assert_eq!(held["admitted"], json!(utc(DRAIN_NOW + 9)), "{held}");
        assert!(
            held["command"].as_str().is_some_and(|command| command.starts_with("/bin/sh -c ")),
            "a run call names its command: {held}"
        );
        assert_eq!(busy.status, Some(75), "{:?}", busy.err);
        assert!(busy.err_has(&refused_line(NONCE, Refusal::Busy)), "{:?}", busy.err);
        assert_eq!(after_busy, Some(held), "a call refused busy leaves the live run's claim");
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(claim(&root, 64), None, "the run's end lets the builder go");
    }

    #[test]
    fn a_critical_run_call_with_work_going_is_refused_going_and_leaves_its_claim() {
        let case = Case::new("critical-run-going");
        let commit = case.snapshot();
        let root = case.root();
        counted(&root, 2);
        preflight_passes(&case, DRAIN_NOW, &session_keys("s1"));

        let refused = run_at(&case, &commit, DRAIN_NOW + 1, &[], &critical_keys("c1"));

        run_refused(&refused, Refusal::Going, GOING_LINE);
        let held = claim(&root, 64).expect("its claim stays");
        assert!(held.get("admitted").is_none(), "{held}");
    }

    #[test]
    fn an_ordinary_run_whose_claim_lapsed_is_refused_critical() {
        let case = Case::new("critical-ordinary-lapsed");
        let commit = case.snapshot();
        let root = case.root();
        counted(&root, 1);
        preflight_passes(&case, DRAIN_NOW - 1, &session_keys("s1"));
        let first = preflight_at(&case, DRAIN_NOW, &["--test-box-drain-lease-ms", "500"], &critical_keys("c1"));
        assert_eq!(first.status, Some(0), "s1's lease lapsed: {:?}", first.err);
        let held = claim(&root, 64);

        let run = run_at(&case, &commit, DRAIN_NOW + 1, &[], &session_keys("s1"));

        run_refused(&run, Refusal::Critical, &measuring_line());
        assert_eq!(claim(&root, 64), held);
        assert_eq!(claim(&root, 0), None, "it takes no slot");
    }

    #[test]
    fn a_hold_waits_behind_a_critical_claim_and_exits_75_at_its_wait_s_end() {
        let case = Case::new("critical-hold");
        let commit = case.snapshot();
        let root = case.root();
        counted(&root, 4);
        preflight_passes(&case, DRAIN_NOW, &critical_keys("c1"));
        let poll = ["--test-box-hold-poll-ms", "50"];
        let long = [&HOLD_OPTIONS[..], &["--wait", "600"]].concat();

        let gave_up = held(hold_command(&root, &poll, &HOLD_OPTIONS, &["/bin/echo", "never"]));
        let mut waiting = hold_command(&root, &poll, &long, &["/bin/echo", "took"])
            .spawn()
            .expect("gate-box starts");
        let mut err = BufReader::new(waiting.stderr.take().expect("stderr is piped"));
        let mut first_line = String::new();
        err.read_line(&mut first_line).expect("the waiting hold's stderr is read");
        let run = run_at(&case, &commit, DRAIN_NOW, &[], &critical_keys("c1"));
        let mut rest = String::new();
        err.read_to_string(&mut rest).expect("the waiting hold's stderr is read");
        let took = waiting.wait_with_output().expect("the waiting hold is waited for");

        assert_eq!(gave_up.status, Some(75), "{:?}", gave_up.err);
        assert!(gave_up.out.is_empty(), "the command never ran: {:?}", gave_up.out);
        assert_eq!(gave_up.err, [refused_line("hold", Refusal::Full), measuring_line()]);
        assert_eq!(first_line, "gate: waiting for a builder slot: held for a measuring run of bench\n");
        assert_eq!(run.status, Some(0), "{:?}", run.err);
        assert_eq!(took.status.code(), Some(0), "{rest}");
        assert_eq!(String::from_utf8_lossy(&took.stdout), "took\n", "{rest}");
    }

    #[test]
    fn a_critical_claim_past_660_s_is_removed_whatever_its_session() {
        let case = Case::new("critical-aged");
        let root = case.root();
        counted(&root, 1);
        preflight_passes(&case, DRAIN_NOW, &critical_keys("c1"));
        set_admitted(&root, DRAIN_NOW + 10 - 660);

        let at_660 = preflight_at(&case, DRAIN_NOW + 10, &[], &session_keys("s1"));
        let kept = claim(&root, 64);
        let past = preflight_at(&case, DRAIN_NOW + 11, &[], &session_keys("s1"));

        assert_eq!(at_660.status, Some(75), "{:?}", at_660.err);
        assert!(kept.is_some(), "at 660 s it stands");
        assert_eq!(past.status, Some(0), "{:?}", past.err);
        assert_eq!(claim(&root, 64), None);
        assert_eq!(claimed_by(&root, 0).as_deref(), Some("s1"));
    }

    #[test]
    fn a_critical_preflight_that_fails_after_it_got_the_builder_lets_it_go() {
        let case = Case::new("critical-failed-preflight");
        let root = case.root();
        counted(&root, 1);

        let failed = preflighted_with_no_bare(&case, &critical_keys("c1"));

        assert!(failed.status.is_some_and(|status| status != 0 && status != 75), "{:?}", failed.err);
        assert!(
            failed.err.iter().any(|line| line.starts_with("gate: remote git init --bare failed")),
            "the git step's line: {:?}",
            failed.err
        );
        assert_eq!(claim(&root, 64), None, "the builder is let go");
        assert!(!failed.err.iter().any(|line| line.contains("slot release failed")), "{:?}", failed.err);
    }

    #[test]
    fn a_critical_preflight_on_a_full_disk_starts_no_prune() {
        let case = Case::new("critical-disk");
        counted(&case.root(), 1);
        let record = case.base.join("prune-start.record");
        let start = format!("record:{}", record.display());
        let seams = ["--test-box-space", "1000:1000000000000", "--test-box-prune-start", &start];

        let passed = preflight_at(&case, DRAIN_NOW, &seams, &critical_keys("c1"));

        assert_eq!(passed.status, Some(0), "{:?}", passed.err);
        assert!(
            passed.out.iter().any(|line| line == "gate: remote free 1000 1000000000000"),
            "{:?}",
            passed.out
        );
        assert!(!passed.out.iter().any(|line| line.starts_with("gate: remote prune")), "{:?}", passed.out);
        assert!(!record.exists(), "no prune is started");
    }

    #[test]
    fn a_critical_that_is_not_a_bool_is_a_usage_error() {
        let case = Case::new("critical-usage");
        let commit = case.snapshot();
        let mut wrong = critical_keys("c1");
        wrong["Critical"] = json!("yes");

        let preflight = preflight_at(&case, DRAIN_NOW, &[], &wrong);
        let run = run_at(&case, &commit, DRAIN_NOW, &[], &wrong);

        for ended in [&preflight, &run] {
            assert_eq!(ended.status, Some(2), "{:?}", ended.err);
            assert_eq!(ended.err_texts(), ["gate: box payload Critical is not true or false"]);
        }
        assert!(!Path::new(&format!("{}/drain", case.root())).exists(), "nothing is made");
    }

    /// The keys of a critical run of a command that never ends by itself, its root counted and the builder got by its
    /// preflight.
    fn endless(case: &Case) -> Value {
        counted(&case.root(), 1);
        let mut keys = critical_keys("c1");
        keys["Command"] = json!(["/bin/sh", "-c", "sleep 600"]);
        preflight_passes(case, DRAIN_NOW, &keys);
        keys
    }

    /// Where the first line of `ended`'s stderr that starts with `start` is.
    fn said_at(ended: &Ended, start: &str) -> usize {
        let at = ended.err_texts().iter().position(|line| line.starts_with(start));
        assert!(at.is_some(), "no line starts with {start:?}: {:?}", ended.err);
        at.expect("a line that was found")
    }

    #[test]
    fn a_critical_run_with_no_timeout_is_ended_at_the_hold_s_limit_and_lets_the_builder_go() {
        let case = Case::new("critical-limit");
        let commit = case.snapshot();
        let keys = endless(&case);

        // The box's clock stands still, so the limit counts from the command's start however long the checkout took.
        let ended = run_at(&case, &commit, DRAIN_NOW, &["--test-box-critical-limit-ms", "300"], &keys);

        assert_eq!(ended.status, Some(124), "{:?}", ended.err);
        let limit = said_at(&ended, "gate: a critical run may hold a builder for 600 s; ended");
        let kill = said_at(&ended, "gate: TIMED OUT on mac-test after 1 s (wall ");
        let tag = said_at(&ended, &killed_line(NONCE, BoxKill::TimedOut));
        assert!(said_at(&ended, &started_line(NONCE)) < limit, "{:?}", ended.err);
        assert!(limit < kill && kill < tag, "{:?}", ended.err);
        assert_eq!(claim(&case.root(), 64), None, "the claim goes as the box run ends");
        assert!(case.lock_free(), "and so does the work lock");
    }

    #[test]
    fn a_critical_run_s_timeout_counts_wall_time_on_a_busy_builder() {
        let case = Case::new("critical-wall");
        let commit = case.snapshot();
        let mut keys = endless(&case);
        keys["Timeout"] = json!(1);

        // With 1% of the machine free the load-adjusted clock never gets there: only the backstop would end it.
        let ended = run_at(&case, &commit, DRAIN_NOW, &["--test-box-free-percent", "1"], &keys);

        assert_eq!(ended.status, Some(124), "{:?}", ended.err);
        said_at(&ended, "gate: TIMED OUT on mac-test after 1 s (wall ");
        assert!(ended.err_has(&killed_line(NONCE, BoxKill::TimedOut)), "no backstop: {:?}", ended.err);
        assert!(
            !ended.err.iter().any(|line| line.contains("may hold a builder")),
            "its own timeout ended it: {:?}",
            ended.err
        );
    }

    #[test]
    fn a_critical_run_whose_limit_passed_before_its_command_starts_nothing_and_fails() {
        let case = Case::new("critical-passed");
        let commit = case.snapshot();
        let keys = endless(&case);
        set_admitted(&case.root(), DRAIN_NOW - 600);

        let failed = run_at(&case, &commit, DRAIN_NOW, &[], &keys);

        assert_eq!(failed.status, Some(1), "{:?}", failed.err);
        said_at(
            &failed,
            "gate: a critical run may hold a builder for 600 s; they passed before the command started",
        );
        assert!(!failed.err_has(&started_line(NONCE)), "no marker says it started: {:?}", failed.err);
        assert_eq!(claim(&case.root(), 64), None, "the builder is let go");
        case.ended_clean();
    }

    /// The start of every line of a start window.
    const LOAD_START: &str = "gate: load at start";
    /// The start of every line of an end window.
    const LOAD_END: &str = "gate: load at end";
    /// The seams of a window short enough that no case waits on it.
    const SHORT_WINDOW: [&str; 2] = ["--test-box-load-window-ms", "100"];

    /// The keys of a critical run of `script`, its preflight passed.
    fn measured(case: &Case, script: &str) -> Value {
        counted(&case.root(), 1);
        let mut keys = critical_keys("c1");
        keys["Command"] = json!(["/bin/sh", "-c", script]);
        preflight_passes(case, DRAIN_NOW, &keys);
        keys
    }

    /// Asserts `ended` said the block starting `prefix`, its headline and remainder with figures that parse.
    fn assert_block(ended: &Ended, prefix: &str) {
        let headline = ended.err_texts()[said_at(ended, &format!("{prefix} over "))].to_owned();
        let words: Vec<&str> = headline.split_whitespace().collect();
        let busy = words
            .iter()
            .position(|word| *word == "of")
            .map(|at| (words[at - 1].parse::<f64>(), words[at + 1].parse::<u32>()));
        assert!(matches!(busy, Some((Ok(_), Ok(_)))), "{headline}");
        assert!(headline.ends_with(" cores busy outside this gate"), "{headline}");
        let rest = &ended.err_texts()[said_at(ended, &format!("{prefix}:   unattributed "))];
        let figure = rest.split_whitespace().rev().nth(1).map(str::parse::<f64>);
        assert!(matches!(figure, Some(Ok(_))), "{rest}");
        said_at(ended, &format!("{prefix}: GPU use is not read on macOS"));
        said_at(ended, &format!("{prefix}: other gates: none"));
    }

    fn says_no_load(ended: &Ended) {
        assert!(!ended.err_texts().iter().any(|line| line.starts_with("gate: load at")), "{:?}", ended.err);
    }

    #[test]
    fn an_ordinary_run_says_no_load_line() {
        let case = Case::new("load-ordinary");
        let commit = case.snapshot();

        let ended = run_at(&case, &commit, DRAIN_NOW, &SHORT_WINDOW, &json!({}));

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        says_no_load(&ended);
    }

    #[test]
    fn a_critical_run_says_its_load_before_the_start_marker_and_after_its_command() {
        let case = Case::new("load-passed");
        let commit = case.snapshot();
        let keys = measured(&case, "echo the-last-words >&2");

        let ended = run_at(&case, &commit, DRAIN_NOW, &SHORT_WINDOW, &keys);

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_block(&ended, LOAD_START);
        assert_block(&ended, LOAD_END);
        assert!(said_at(&ended, LOAD_START) < said_at(&ended, &started_line(NONCE)), "{:?}", ended.err);
        assert!(said_at(&ended, "the-last-words") < said_at(&ended, LOAD_END), "{:?}", ended.err);
        assert_eq!(claim(&case.root(), 64), None, "the builder is let go");
    }

    #[test]
    fn a_critical_run_ended_at_the_hold_s_limit_says_its_kill_and_then_its_end_load() {
        let case = Case::new("load-limit");
        let commit = case.snapshot();
        let keys = measured(&case, "sleep 600");
        let seams = [&SHORT_WINDOW[..], &["--test-box-critical-limit-ms", "2000"]].concat();

        let ended = run_at(&case, &commit, DRAIN_NOW, &seams, &keys);

        assert_eq!(ended.status, Some(124), "{:?}", ended.err);
        let tag = said_at(&ended, &killed_line(NONCE, BoxKill::TimedOut));
        assert!(
            said_at(&ended, "gate: TIMED OUT ") < tag && tag < said_at(&ended, LOAD_END),
            "{:?}",
            ended.err
        );
        assert_block(&ended, LOAD_END);
    }

    #[test]
    fn a_critical_run_with_less_than_a_window_left_says_no_load_line() {
        let case = Case::new("load-short-hold");
        let commit = case.snapshot();
        let keys = measured(&case, "true");

        let ended = run_at(&case, &commit, DRAIN_NOW, &["--test-box-load-window-ms", "700000"], &keys);

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        says_no_load(&ended);
    }

    #[test]
    fn a_load_sampler_that_fails_says_so_and_leaves_the_status() {
        let case = Case::new("load-sampler");
        let commit = case.snapshot();
        let keys = measured(&case, "true");
        let seams = [&SHORT_WINDOW[..], &["--test-box-sampler-fail", "true"]].concat();

        let ended = run_at(&case, &commit, DRAIN_NOW, &seams, &keys);

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        said_at(&ended, "gate: load at start: cannot read the system's CPU times: ");
        said_at(&ended, "gate: load at end: cannot read the system's CPU times: ");
    }

    #[test]
    fn a_stop_during_a_critical_command_is_answered_and_the_run_ends() {
        let case = Case::new("load-stop");
        let commit = case.snapshot();
        let marker = case.base.join("started");
        let keys = measured(&case, &format!(": > '{}'; sleep 600", marker.display()));
        let request = case.request(&commit, &keys);
        let now = DRAIN_NOW.to_string();
        let seams = [&["--test-box-now", &now][..], &SHORT_WINDOW].concat();
        let run = lock_run(&seams, &request, Vec::new(), false, None);
        until(|| marker.exists(), "the command started");

        let stopped = boxed(&["stop"], format!("{request}\n").into_bytes());
        let ended = run.ended();

        assert_eq!(stopped.status, Some(0), "{:?}", stopped.err);
        assert!(ended.status.is_some_and(|status| status != 0), "{:?}", ended.err);
        assert_block(&ended, LOAD_START);
        assert!(
            !ended.err_texts().iter().any(|line| line.starts_with(LOAD_END)),
            "a stopped run measures no end window: {:?}",
            ended.err
        );
    }

    #[test]
    fn a_critical_run_whose_client_is_gone_says_no_end_load() {
        let case = Case::new("load-gone");
        let commit = case.snapshot();
        let keys = measured(&case, "sleep 600");
        let now = DRAIN_NOW.to_string();
        let seams = [&["--test-box-now", &now][..], &SHORT_WINDOW].concat();

        let ended = ran(&seams, &case.request(&commit, &keys), Reading::CloseAfterStart, &case.base.join("beaten"));

        assert_eq!(ended.status, Some(255), "{:?}", ended.err);
        assert!(!ended.err_texts().iter().any(|line| line.starts_with(LOAD_END)), "{:?}", ended.err);
    }

    #[test]
    fn a_prune_leaves_everything_while_a_critical_claim_stands() {
        let case = Case::new("critical-prune");
        let root = case.root();
        counted(&root, 1);
        let idle = PathBuf::from(case.work());
        fs::create_dir(&idle).expect("the work folder is made");
        backdated(&idle, std::time::Duration::from_hours(48));
        preflight_passes(&case, DRAIN_NOW, &critical_keys("c1"));
        let held = claim(&root, 64);
        let tmp = case.base.join("tmp");
        fs::create_dir(&tmp).expect("the temp folder is made");
        let free = (1000u64 << 30).to_string();
        let env = [
            ("GATE_BOX_TEST_TMP_ROOT", tmp.to_str().expect("the temp folder is UTF-8")),
            ("GATE_BOX_TEST_FREE_BYTES", &free),
            ("GATE_BOX_TEST_TOTAL_BYTES", &free),
        ];
        let at = |now: u64, words: &[&str]| pruned_with(&["--test-box-now", &now.to_string()], words, &env);

        let aged = at(DRAIN_NOW + 1, &["--root", &root]);
        let keyed = at(DRAIN_NOW + 1, &["--root", &root, "--keys", KEY]);
        let stood = (idle.exists(), claim(&root, 64));
        let after = at(DRAIN_NOW + 661, &["--root", &root, "--keys", KEY]);

        assert_eq!(aged.status, Some(0), "{:?}", aged.err);
        assert_eq!(aged.out, ["gate: remote prune skipped: the builder is held for a measuring run"]);
        assert_eq!(keyed.status, Some(0), "{:?}", keyed.err);
        assert_eq!(keyed.out, [format!("gate: remote kept {KEY}: the builder is held for a measuring run")]);
        assert_eq!(stood, (true, held.clone()), "nothing is removed or written");
        assert_eq!(after.status, Some(0), "{:?}", after.err);
        assert!(!idle.exists(), "a claim that lapsed holds no prune back: {:?}", after.out);
        assert_eq!(claim(&root, 64), held, "the reading removes no dead claim");
    }

    /// The holder text of every hold of the suite.
    const HOLDER: &str = "github-actions repo ci/test run 7";

    /// The usual options of a hold: the suite's holder and a ceiling of 600 s.
    const HOLD_OPTIONS: [&str; 4] = ["--holder", HOLDER, "--ceiling", "600"];

    /// `gate-box box --test-box-now <DRAIN_NOW> <seams> hold --root <root> <options> -- <command>`, not started, its
    /// stdin `/dev/null` and its output piped.
    fn hold_command(root: &str, seams: &[&str], options: &[&str], command: &[&str]) -> Command {
        let now = DRAIN_NOW.to_string();
        let mut words = vec!["box", "--test-box-now", &now];
        words.extend_from_slice(seams);
        words.extend_from_slice(&["hold", "--root", root]);
        words.extend_from_slice(options);
        words.push("--");
        words.extend_from_slice(command);
        let mut hold = Command::new(env!("CARGO_BIN_EXE_gate-box"));
        hold.args(&words).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        hold
    }

    /// The hold `command` run to its end.
    fn held(mut command: Command) -> Ended {
        ended_of(&command.output().expect("gate-box runs"))
    }

    /// A command that makes `started`, then waits until `go` is made, as [`waits_for_file`] waits.
    fn waits_for_go(started: &Path, go: &Path) -> String {
        format!(": > '{}'; {}", started.display(), waits_for_file(go))
    }

    /// Waits until `done`, failing as hung after 120 s, a hang guard only.
    fn waited_for(what: &str, done: impl Fn() -> bool) {
        let guard = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while !done() && std::time::Instant::now() < guard {
            thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(done(), "hung waiting for {what}");
    }

    /// Whether slot 0's claim under the root `root` is a hold's.
    fn hold_claims(root: &str) -> bool {
        claim(root, 0).is_some_and(|claim| claim["kind"] == json!("hold"))
    }

    /// An argv word unique to the case `name` of this test process, which every lasting process of its command carries.
    fn marker(name: &str) -> String {
        format!("gate-hold-mark-{}-{name}", std::process::id())
    }

    /// The script of a command run as `/bin/sh -c <script> <marker>`: a shell carrying `marker` started in the
    /// background, looping until it is killed or past 6000 looks 50 ms apart (300 s, a hang guard so a killed case
    /// leaves none for long, not a timing), then `then`.
    fn marked_script(marker: &str, then: &str) -> String {
        format!("/bin/sh -c 'i=0; while [ $i -lt 6000 ]; do i=$((i+1)); sleep 0.05; done' {marker} & {then}")
    }

    /// Whether a process whose command line holds `marker` runs (`pgrep -f`).
    fn marked_running(marker: &str) -> bool {
        Command::new("/usr/bin/pgrep")
            .args(["-f", marker])
            .stdout(Stdio::null())
            .status()
            .expect("pgrep runs")
            .success()
    }

    /// Kills every process whose command line holds its marker when dropped, so a case that fails leaves none behind.
    struct Marked(String);

    impl Drop for Marked {
        fn drop(&mut self) {
            // Best effort: none is left when the case passed.
            let _ = Command::new("/usr/bin/pkill").args(["-9", "-f", &self.0]).status();
        }
    }

    /// [`hold_command`] of the command `/bin/sh -c <script> <marker>`, its stdout and stderr `/dev/null`, so a process
    /// left holding them never keeps the case waiting for their end.
    fn marked_hold(root: &str, options: &[&str], script: &str, marker: &str) -> Command {
        let mut hold = hold_command(root, &[], options, &["/bin/sh", "-c", script, marker]);
        hold.stdout(Stdio::null()).stderr(Stdio::null());
        hold
    }

    #[test]
    fn a_hold_runs_its_command_holding_its_claim_and_exits_with_its_status() {
        let case = Case::new("hold-runs");
        let root = case.root();
        counted(&root, 1);
        let seen = case.base.join("seen.json");
        let script = format!("cat '{root}/slots/0.json' > '{}'; echo held; echo oops >&2; exit 3", seen.display());

        let ended = held(hold_command(&root, &[], &HOLD_OPTIONS, &["/bin/sh", "-c", &script]));

        assert_eq!(ended.status, Some(3), "{:?}", ended.err);
        assert_eq!(ended.out, ["held"]);
        assert_eq!(ended.err, ["oops"]);
        let seen: Value = serde_json::from_str(&fs::read_to_string(&seen).expect("the command read the claim")).expect("a claim is JSON");
        assert_eq!(seen["kind"], json!("hold"), "{seen}");
        assert_eq!(seen["holder"], json!(HOLDER), "{seen}");
        assert_eq!(seen["ceiling"], json!(600), "{seen}");
        assert!(seen["pid"].as_u64().is_some_and(|pid| pid > 0), "{seen}");
        assert_eq!(claim(&root, 0), None, "the hold's claim goes with it");
        assert!(!Path::new(&format!("{root}/slots/0.lock")).exists(), "and its lock");
    }

    #[test]
    fn a_hold_on_a_full_builder_refuses_at_once_and_with_a_wait_takes_the_slot_once_its_holder_ends() {
        let case = Case::new("hold-full");
        let root = case.root();
        counted(&root, 1);
        let (started, go) = (case.base.join("started"), case.base.join("go"));
        let first = hold_command(&root, &[], &HOLD_OPTIONS, &["/bin/sh", "-c", &waits_for_go(&started, &go)]);
        let first = thread::spawn(move || held(first));
        waited_for("the first hold's command", || started.exists());
        let poll = ["--test-box-hold-poll-ms", "50"];
        let long = [&HOLD_OPTIONS[..], &["--wait", "600"]].concat();

        let gave_up = held(hold_command(&root, &poll, &HOLD_OPTIONS, &["/bin/echo", "never"]));
        let mut waiting = hold_command(&root, &poll, &long, &["/bin/echo", "took"])
            .spawn()
            .expect("gate-box starts");
        let mut err = BufReader::new(waiting.stderr.take().expect("stderr is piped"));
        let mut first_line = String::new();
        err.read_line(&mut first_line).expect("the waiting hold says a line");
        fs::write(&go, "").expect("the go marker is made");
        let first = first.join().expect("the first hold's reader ends");
        let mut rest = String::new();
        err.read_to_string(&mut rest).expect("the waiting hold's stderr is read");
        let took = waiting.wait_with_output().expect("the waiting hold is waited for");

        assert_eq!(gave_up.status, Some(75), "{:?}", gave_up.err);
        assert!(gave_up.out.is_empty(), "the command never ran: {:?}", gave_up.out);
        assert_eq!(gave_up.err, full_lines("hold", 1), "no wait refuses at once");
        assert_eq!(first_line, "gate: waiting for a builder slot: 1 of 1 held\n");
        assert_eq!(first.status, Some(0), "{:?}", first.err);
        assert_eq!(took.status.code(), Some(0), "{rest}");
        assert_eq!(String::from_utf8_lossy(&took.stdout), "took\n", "{rest}");
        assert_eq!(claim(&root, 0), None, "the slot is let go");
    }

    #[test]
    fn a_hold_past_its_ceiling_ends_its_command_s_group_and_exits_124() {
        let case = Case::new("hold-ceiling");
        let root = case.root();
        counted(&root, 1);
        let mark = marker("ceiling");
        let _marked = Marked(mark.clone());
        // The background shell is of the command's group, and outlives its parent unless the group is ended. Nothing
        // here needs the shell to get anywhere before the ceiling: a shell ended sooner leaves no process all the same.
        let script = marked_script(&mark, "wait");

        let ended = held(hold_command(
            &root,
            &[],
            &["--holder", HOLDER, "--ceiling", "1"],
            &["/bin/sh", "-c", &script, &mark],
        ));

        assert_eq!(ended.status, Some(124), "{:?}", ended.err);
        assert_eq!(
            ended.err.last().map(String::as_str),
            Some("gate: hold ended at its ceiling of 1 s"),
            "{:?}",
            ended.err
        );
        waited_for("no process of the command", || !marked_running(&mark));
        assert_eq!(claim(&root, 0), None, "the slot is let go");
    }

    #[test]
    fn a_hold_sent_sigterm_ends_its_command_s_group_and_exits_143() {
        let case = Case::new("hold-sigterm");
        let root = case.root();
        counted(&root, 1);
        let mark = marker("sigterm");
        let _marked = Marked(mark.clone());
        let started = case.base.join("started");
        let script = marked_script(&mark, &format!(": > '{}'; wait", started.display()));
        let mut hold = marked_hold(&root, &HOLD_OPTIONS, &script, &mark).spawn().expect("gate-box starts");
        waited_for("the hold's command", || started.exists());
        let pid = libc::pid_t::try_from(hold.id()).expect("a pid is a pid_t");

        // SAFETY: `kill` takes two integers and touches no memory; `pid` is the hold, not yet waited for.
        let sent = unsafe { libc::kill(pid, libc::SIGTERM) };
        let ended = hold.wait().expect("the hold is waited for");

        assert_eq!(sent, 0, "the hold is sent SIGTERM");
        assert_eq!(ended.code(), Some(143), "{ended:?}");
        waited_for("no process of the command", || !marked_running(&mark));
        assert_eq!(claim(&root, 0), None, "the slot is let go");
    }

    #[test]
    fn a_hold_whose_command_s_leader_ends_ends_its_leftovers_and_exits_with_the_leader_s_status() {
        let case = Case::new("hold-leftovers");
        let root = case.root();
        counted(&root, 1);
        let mark = marker("leftovers");
        let _marked = Marked(mark.clone());

        let ended = marked_hold(&root, &HOLD_OPTIONS, &marked_script(&mark, "exit 5"), &mark)
            .status()
            .expect("the hold runs");

        assert_eq!(ended.code(), Some(5), "{ended:?}");
        waited_for("no process of the command", || !marked_running(&mark));
        assert_eq!(claim(&root, 0), None, "the slot is let go");
    }

    #[test]
    fn a_killed_hold_leaves_a_claim_the_next_taker_reclaims() {
        let case = Case::new("hold-killed");
        let root = case.root();
        counted(&root, 1);
        let (started, go) = (case.base.join("started"), case.base.join("go"));
        let mut hold = hold_command(&root, &[], &HOLD_OPTIONS, &["/bin/sh", "-c", &waits_for_go(&started, &go)])
            .spawn()
            .expect("gate-box starts");
        waited_for("the hold's command", || started.exists());
        let holding = hold_claims(&root);

        hold.kill().expect("the hold is killed");
        let killed = hold.wait().expect("the killed hold is waited for");
        let left = hold_claims(&root);
        let next = preflighted(&case, &session_keys("s1"));
        // The killed hold's command is in a group of its own, and runs on until it is let go.
        fs::write(&go, "").expect("the go marker is made");

        assert!(holding, "the hold claimed slot 0");
        assert_eq!(killed.code(), None, "{killed:?}");
        assert!(left, "the killed hold's claim is left behind");
        assert_eq!(next.status, Some(0), "the killed hold's slot is free: {:?}", next.err);
        assert_eq!(claimed_by(&root, 0).as_deref(), Some("s1"));
        assert!(!Path::new(&format!("{root}/slots/0.lock")).exists(), "the dead lock is removed");
    }

    #[test]
    fn a_hold_on_a_builder_with_no_count_file_exits_2_with_its_line() {
        let case = Case::new("hold-uncounted");
        let root = case.root();

        let ended = held(hold_command(&root, &[], &HOLD_OPTIONS, &["/bin/echo", "never"]));

        assert_eq!(ended.status, Some(2), "{:?}", ended.err);
        assert!(ended.out.is_empty(), "{:?}", ended.out);
        assert_eq!(ended.err, ["gate box: this builder has no slot count; run gate push"]);
    }

    #[test]
    fn a_holder_with_a_control_character_is_a_usage_error() {
        let case = Case::new("hold-holder");
        let root = case.root();
        counted(&root, 1);

        let ended = held(hold_command(
            &root,
            &[],
            &["--holder", "ci\u{1b}[2J", "--ceiling", "60"],
            &["/bin/echo", "never"],
        ));

        assert_eq!(ended.status, Some(2), "{:?}", ended.err);
        assert!(ended.out.is_empty(), "{:?}", ended.out);
        assert_eq!(ended.err, [r"gate box: the holder 'ci\u{1b}[2J' holds a control character"]);
        assert!(!Path::new(&format!("{root}/slots")).exists(), "no slot is taken");
    }

    /// The run lock the lock cases name.
    const LOCK_NAME: &str = "signing";
    /// The key of a lock case's second work folder.
    const LOCK_OTHER_KEY: &str = "other-0123abcd";
    /// The line a run says when it waits for the lock its record names held by `repo` from `pc1`, the start of it.
    const HELD_BY_REPO: &str = "gate: remote waiting for lock signing: held by repo from pc1";
    /// The start of every line a run waiting for the lock says.
    const WAITING_FOR_LOCK: &str = "gate: remote waiting for lock signing";

    /// The keys of a run holding the lock [`LOCK_NAME`] while it runs `script` in `sh`, from the repo `repo` and the PC
    /// `pc1`.
    fn lock_keys(script: &str) -> Value {
        json!({
            "Command": ["/bin/sh", "-c", script],
            "RunLock": LOCK_NAME,
            "RunLockWait": 600,
            "Repo": "repo",
            "Pc": "pc1",
        })
    }

    /// `keys` with every key of `more` set over them.
    fn merged(mut keys: Value, more: &Value) -> Value {
        if let (Some(object), Some(more)) = (keys.as_object_mut(), more.as_object()) {
            object.extend(more.clone());
        }
        keys
    }

    /// Waits until `done`, a hang guard of 120 s only: every case waits on a file or a line, never on the clock.
    fn until(done: impl Fn() -> bool, what: &str) {
        let guard = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while !done() && std::time::Instant::now() < guard {
            thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(done(), "{what}");
    }

    impl Case {
        /// The keys naming the work folder [`LOCK_OTHER_KEY`] of this case's root, its `refs/gate/<key>` pointed at `commit`.
        fn lock_other_keys(&self, commit: &str) -> Value {
            git(&[&self.bare_dir(), "update-ref", &format!("refs/gate/{LOCK_OTHER_KEY}"), commit]);
            let work = format!("{}/work/{LOCK_OTHER_KEY}", self.root());
            json!({
                "Key": LOCK_OTHER_KEY,
                "Work": work,
                "Lock": format!("{work}.lock"),
                "Index": format!("{work}.index"),
                "Job": format!("gate-remote-{LOCK_OTHER_KEY}-0123456789ab"),
            })
        }

        /// The file of the builder-wide lock `name`, `<root>/locks/<name>.lock`.
        fn run_lock_file(&self, name: &str) -> PathBuf {
            PathBuf::from(format!("{}/locks/{name}.lock", self.root()))
        }

        /// The holder record of the builder-wide lock `name`, `<root>/locks/<name>.holder.json`.
        fn holder_record(&self, name: &str) -> PathBuf {
            PathBuf::from(format!("{}/locks/{name}.holder.json", self.root()))
        }

        /// The work lock, made and held exclusively, as the box of a run that is still going holds it.
        fn work_lock_held_here(&self) -> fs::File {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(self.lock())
                .expect("the lock file opens");
            // SAFETY: `file` stays open, and its lock held, until the case lets it go.
            let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            assert_eq!(locked, 0, "the case holds the work lock");
            file
        }

        /// The builder-wide lock `name`, made and held by this case as another box holds it, with no holder record.
        fn run_lock_held_here(&self, name: &str) -> fs::File {
            let locks = format!("{}/locks", self.root());
            if !Path::new(&locks).exists() {
                std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700)
                    .create(&locks)
                    .expect("the locks folder is made");
            }
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(self.run_lock_file(name))
                .expect("the run lock opens");
            assert!(flocked(&file, libc::LOCK_EX | libc::LOCK_NB), "the run lock is taken");
            file
        }

        /// The builder-wide lock `name` was let go: its holder record removed, its file still there and free.
        fn run_lock_let_go(&self, name: &str) {
            assert!(!self.holder_record(name).exists(), "the holder record is removed");
            assert!(self.run_lock_file(name).exists(), "the lock file is never removed");
            drop(self.run_lock_held_here(name));
        }
    }

    /// A run started in the background ([`lock_run`]): its box's pid and the reader that gives how it ended.
    struct Background {
        pid: u32,
        ended: thread::JoinHandle<Ended>,
    }

    impl Background {
        fn ended(self) -> Ended {
            self.ended.join().expect("the run's reader ends")
        }
    }

    /// Starts `gate-box box --test-heartbeat-ms 50 --test-box-sample-ms 50 <seams> run --stdin` with `request` on its
    /// stdin, in the background, reading every line. Each of `marks`, in order, is made once a line on stderr starts
    /// with its text after the mark before it was made; with `close`, the box's pipes are closed once the last is made,
    /// a client gone. The box's `SHELL`, which its login `PATH` is read from, is set to `shell` when one is given.
    fn lock_run(seams: &[&str], request: &str, marks: Vec<(&'static str, PathBuf)>, close: bool, shell: Option<&Path>) -> Background {
        let mut words = vec!["box", "--test-heartbeat-ms", "50", "--test-box-sample-ms", "50"];
        words.extend(seams);
        words.extend(["run", "--stdin"]);
        let mut command = Command::new(env!("CARGO_BIN_EXE_gate-box"));
        if let Some(shell) = shell {
            command.env("SHELL", shell);
        }
        let mut child = command
            .args(&words)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("gate-box starts");
        let mut stdin = child.stdin.take().expect("stdin is piped");
        stdin.write_all(format!("{request}\n").as_bytes()).expect("the request is written");
        drop(stdin);
        followed(child, marks, close)
    }

    /// The box `child`, its stdin written and closed, read in the background as [`lock_run`] says of its marks and
    /// `close`.
    fn followed(mut child: Child, marks: Vec<(&'static str, PathBuf)>, close: bool) -> Background {
        let pid = child.id();
        let stdout = child.stdout.take().expect("stdout is piped");
        let stderr = child.stderr.take().expect("stderr is piped");
        let ended = thread::spawn(move || {
            let stop = Arc::new(AtomicBool::new(false));
            let out_stop = Arc::clone(&stop);
            let reading = if close { Reading::CloseAfterStart } else { Reading::All };
            let out = thread::spawn(move || lines_of(stdout, reading, &out_stop));
            let mut marks = marks.into_iter().peekable();
            let mut said = Vec::new();
            let mut reader = BufReader::new(stderr);
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|read| read > 0) {
                let text = line.trim_end_matches('\n').to_owned();
                line.clear();
                if let Some((_, mark)) = marks.next_if(|(start, _)| unstamped(&text).text.starts_with(start)) {
                    fs::write(&mark, "").expect("the mark is made");
                    if close && marks.peek().is_none() {
                        said.push(text);
                        stop.store(true, Ordering::SeqCst);
                        break;
                    }
                }
                said.push(text);
            }
            drop(reader);
            let out = out.join().expect("the stdout reader ends");
            let status = child.wait().expect("gate-box is waited for").code();
            Ended { status, out, err: said }
        });
        Background { pid, ended }
    }

    /// Whether the run that wrote `log` wrote `entry` to it.
    fn wrote(log: &Path, entry: &str) -> bool {
        logged(log).iter().any(|line| line == entry)
    }

    #[test]
    fn a_second_run_on_the_lock_starts_only_after_the_first_command_and_cross_build_end() {
        let case = Case::new("lock-order");
        let commit = case.snapshot_holding(&[(".gitignore", "bin/\n")]);
        let (log, waiting) = (case.base.join("log"), case.base.join("waiting"));
        let shown = log.display();
        let first = format!(
            "echo first-command >> '{shown}'; {}; echo first-command-end >> '{shown}'",
            waits_for_file(&waiting)
        );
        let cross = format!("echo first-cross >> '{shown}'; echo first-cross-end >> '{shown}'");
        let keys = merged(
            cross_keys(&first, &cross),
            &json!({ "RunLock": LOCK_NAME, "RunLockWait": 600, "Repo": "repo", "Pc": "pc1" }),
        );
        let holder = lock_run(&[], &case.outputs_request(&commit, &keys, &Manifest::default()), Vec::new(), false, None);
        until(|| wrote(&log, "first-command"), "the first command started");
        let second_keys = merged(case.lock_other_keys(&commit), &lock_keys(&format!("echo second-command >> '{shown}'")));
        let waiter = lock_run(&[], &case.request(&commit, &second_keys), vec![(HELD_BY_REPO, waiting)], false, None);

        let (first, second) = (holder.ended(), waiter.ended());

        assert_eq!(first.status, Some(0), "{:?}", first.err);
        assert_eq!(second.status, Some(0), "{:?}", second.err);
        assert_eq!(
            logged(&log),
            ["first-command", "first-command-end", "first-cross", "first-cross-end", "second-command"],
            "the second command starts once the first's command and cross build ended"
        );
        let texts = second.err_texts();
        let named = texts.iter().position(|line| line.starts_with(HELD_BY_REPO) && line.ends_with(" s"));
        let took = texts.iter().position(|line| line.starts_with("gate: remote took lock signing after "));
        let started = texts.iter().position(|line| *line == started_line(NONCE));
        assert!(
            matches!((named, took, started), (Some(named), Some(took), Some(started)) if named < took && took < started),
            "named the holder, took the lock, then started: {:?}",
            second.err
        );
        case.run_lock_let_go(LOCK_NAME);
    }

    #[test]
    fn a_preflight_of_a_key_a_live_run_holds_passes_and_leaves_the_tree_alone() {
        let case = Case::new("preflight-live-run");
        let commit = case.snapshot();
        let (started, go) = (case.base.join("started"), case.base.join("go"));
        let script = format!(": > '{}'; {}", started.display(), waits_for_file(&go));
        let command = json!({ "Command": ["/bin/sh", "-c", script] });
        let holder = lock_run(&[], &case.request(&commit, &command), Vec::new(), false, None);
        until(|| started.exists(), "the run's command started");
        let config = format!("{}/.git/config", case.work());
        let before = fs::read(&config).expect("the tree's config is read");
        let config_lock = format!("{}/.git/config.lock", case.work());
        fs::write(&config_lock, "").expect("a lock file takes the config's lock name");

        let ended = preflighted(&case, &json!({}));

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert!(Path::new(&config_lock).exists(), "the stale lock file is left to the run");
        assert_eq!(
            fs::read(&config).expect("the tree's config is read again"),
            before,
            "the preflight writes nothing in the tree while the run holds it"
        );
        fs::remove_file(&config_lock).expect("the stale lock file is removed");
        fs::write(&go, "").expect("the run's command is let go");
        let run = holder.ended();
        assert_eq!(run.status, Some(0), "{:?}", run.err);
    }

    #[test]
    fn a_run_after_a_killed_git_config_sweeps_its_lock_and_passes() {
        let case = Case::new("killed-git-config");
        let commit = case.snapshot();
        let request = case.request(&commit, &json!({}));
        let first = ran(&[], &request, Reading::All, &case.base.join("beaten"));
        assert_eq!(first.status, Some(0), "{:?}", first.err);
        let config_lock = format!("{}/.git/config.lock", case.work());
        fs::write(&config_lock, "").expect("a lock file takes the config's lock name");

        let preflight = preflighted(&case, &json!({}));
        let second = ran(&[], &request, Reading::All, &case.base.join("beaten-again"));

        assert_eq!(preflight.status, Some(0), "{:?}", preflight.err);
        assert_eq!(second.status, Some(0), "{:?}", second.err);
        assert!(!Path::new(&config_lock).exists(), "the run sweeps the stale lock file");
    }

    /// A probe run of the work folder [`LOCK_OTHER_KEY`] on the lock, waiting 300 ms for it: refused `lock` with 75,
    /// its command never run.
    fn assert_probe_refused(case: &Case, commit: &str) {
        let marker = case.base.join("probe-ran");
        let keys = merged(case.lock_other_keys(commit), &lock_keys(&format!(": > '{}'", marker.display())));
        let probe = ran(
            &["--test-box-lock-wait-ms", "300"],
            &case.request(commit, &keys),
            Reading::All,
            &case.base.join("probe-beaten"),
        );
        assert_eq!(probe.status, Some(75), "{:?}", probe.err);
        assert!(
            probe.err_texts().contains(&refused_line(NONCE, Refusal::Lock).as_str()),
            "{:?}",
            probe.err
        );
        assert!(!marker.exists(), "the probe's command never ran");
    }

    /// The keys of a holder run on the lock running `script`, its outputs `bin/**` asked for, with `cross` as its cross
    /// build when one is given.
    fn parked_keys(script: &str, cross: Option<&str>) -> Value {
        let keys = match cross {
            Some(cross) => cross_keys(script, cross),
            None => outputs_keys(script, &["bin/**"]),
        };
        merged(keys, &json!({ "RunLock": LOCK_NAME, "RunLockWait": 600, "Repo": "repo", "Pc": "pc1" }))
    }

    #[test]
    fn a_probe_is_refused_while_the_holder_is_parked_after_its_command() {
        let case = Case::new("lock-park-command");
        let commit = case.snapshot_holding(&[(".gitignore", "bin/\n")]);
        let park = case.base.join("park");
        let park_arg = park.to_str().expect("the temp folder is UTF-8").to_owned();
        let request = case.outputs_request(&commit, &parked_keys("true", None), &Manifest::default());
        let holder = lock_run(&["--test-box-park-outputs", &park_arg], &request, Vec::new(), false, None);
        until(|| case.base.join("park.parked").exists(), "the holder parks after its command");
        assert_probe_refused(&case, &commit);
        fs::write(&park, "").expect("the holder is let go");
        let ended = holder.ended();
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        case.run_lock_let_go(LOCK_NAME);
    }

    #[test]
    fn a_probe_is_refused_while_the_holder_is_parked_in_its_cross_build() {
        let case = Case::new("lock-park-cross");
        let commit = case.snapshot_holding(&[(".gitignore", "bin/\n")]);
        let (started, go) = (case.base.join("cross-started"), case.base.join("cross-go"));
        let cross = format!(": > '{}'; {}", started.display(), waits_for_file(&go));
        let request = case.outputs_request(&commit, &parked_keys("true", Some(&cross)), &Manifest::default());
        let holder = lock_run(&[], &request, Vec::new(), false, None);
        until(|| started.exists(), "the holder's cross build runs");
        assert_probe_refused(&case, &commit);
        fs::write(&go, "").expect("the cross build is let go");
        let ended = holder.ended();
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        case.run_lock_let_go(LOCK_NAME);
    }

    #[test]
    fn a_probe_is_refused_while_the_holder_is_parked_in_its_pack() {
        let case = Case::new("lock-park-pack");
        let commit = case.snapshot_holding(&[(".gitignore", "bin/\n")]);
        let request = case.outputs_request(&commit, &parked_keys("mkdir -p bin && echo x > bin/x.txt", None), &Manifest::default());
        let park = case.base.join("park");
        let park_arg = park.to_str().expect("the temp folder is UTF-8").to_owned();
        let holder = lock_run(&["--test-box-park-pack", &park_arg], &request, Vec::new(), false, None);
        until(|| case.base.join("park.parked").exists(), "the holder parks just before its pack");
        assert!(!case.archive().exists(), "parked before its pack");
        assert_probe_refused(&case, &commit);
        fs::write(&park, "").expect("the holder is let go");
        let ended = holder.ended();
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        case.run_lock_let_go(LOCK_NAME);
    }

    #[test]
    fn a_holder_box_killed_mid_command_keeps_the_lock_until_its_command_ends() {
        let case = Case::new("lock-orphan");
        let commit = case.snapshot();
        let (log, go, orphaned) = (case.base.join("log"), case.base.join("go"), case.base.join("orphaned"));
        let shown = log.display();
        let first = format!("echo first >> '{shown}'; {}; echo first-end >> '{shown}'", waits_for_file(&go));
        let holder = lock_run(&[], &case.request(&commit, &lock_keys(&first)), Vec::new(), false, None);
        until(|| wrote(&log, "first"), "the first command started");
        let record = format!("{}.pgid", case.work());
        let names_a_start = || {
            fs::read(&record)
                .ok()
                .and_then(|bytes| gate_box_unix::lines::recorded_group(&bytes))
                .is_some_and(|recorded| recorded.started.is_some())
        };
        until(names_a_start, "the command's group and its leader's start are recorded");
        let pid = i32::try_from(holder.pid).expect("a pid fits");
        // SAFETY: `kill` with the holder box's own pid touches no memory.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0, "the holder box is killed");
        let killed = holder.ended();
        assert_eq!(killed.status, None, "killed by a signal: {:?}", killed.err);

        let second_keys = merged(case.lock_other_keys(&commit), &lock_keys(&format!("echo second >> '{shown}'")));
        let orphan = format!("{HELD_BY_REPO}, whose box ended; its command still runs");
        let waiter = lock_run(
            &[],
            &case.request(&commit, &second_keys),
            vec![(WAITING_FOR_LOCK, orphaned.clone())],
            false,
            None,
        );
        until(|| orphaned.exists(), "the second run waits");
        fs::write(&go, "").expect("the first command is let go");
        let second = waiter.ended();

        assert_eq!(second.status, Some(0), "{:?}", second.err);
        assert!(second.err_texts().contains(&orphan.as_str()), "the orphan is named: {:?}", second.err);
        assert_eq!(
            logged(&log),
            ["first", "first-end", "second"],
            "the second command starts once the first's ended"
        );
        case.run_lock_let_go(LOCK_NAME);
    }

    /// Runs a lock case's command `script` with `extra` keys and the box's `seams`, read as `reading` says; how it ended.
    fn lock_ran(case: &Case, script: &str, (extra, seams): (&Value, &[&str]), reading: Reading) -> Ended {
        let commit = case.snapshot();
        let request = case.request(&commit, &merged(lock_keys(script), extra));
        ran(seams, &request, reading, &case.base.join("beaten"))
    }

    #[test]
    fn the_lock_is_let_go_after_a_pass() {
        let case = Case::new("lock-pass");
        let ended = lock_ran(&case, "true", (&json!({}), &[]), Reading::All);
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        case.run_lock_let_go(LOCK_NAME);
        case.ended_clean();
    }

    #[test]
    fn the_lock_is_let_go_after_a_failure() {
        let case = Case::new("lock-fail");
        let ended = lock_ran(&case, "exit 3", (&json!({}), &[]), Reading::All);
        assert_eq!(ended.status, Some(3), "{:?}", ended.err);
        case.run_lock_let_go(LOCK_NAME);
        case.ended_clean();
    }

    #[test]
    fn the_lock_is_let_go_after_a_ceiling_kill() {
        let case = Case::new("lock-ceiling");
        // The whole machine free, so the ceiling's clock runs with wall time however loaded the machine is.
        let ended = lock_ran(
            &case,
            "sleep 600",
            (&json!({ "Timeout": 1 }), &["--test-box-free-percent", "100"]),
            Reading::All,
        );
        assert_eq!(ended.status, Some(124), "{:?}", ended.err);
        assert!(ended.err_has(&killed_line(NONCE, BoxKill::TimedOut)), "{:?}", ended.err);
        case.run_lock_let_go(LOCK_NAME);
    }

    #[test]
    fn the_lock_is_let_go_after_a_client_gone_mid_command() {
        let case = Case::new("lock-gone");
        let ended = lock_ran(&case, "sleep 600", (&json!({}), &[]), Reading::CloseAfterStart);
        assert_eq!(ended.status, Some(255), "{:?}", ended.err);
        case.run_lock_let_go(LOCK_NAME);
    }

    #[test]
    fn the_lock_is_let_go_after_a_box_stop() {
        let case = Case::new("lock-stop");
        let commit = case.snapshot();
        let marker = case.base.join("started");
        let request = case.request(&commit, &lock_keys(&format!(": > '{}'; sleep 600", marker.display())));
        let run = lock_run(&[], &request, Vec::new(), false, None);
        let record = format!("{}.pgid", case.work());
        let names_a_start = || {
            fs::read(&record)
                .ok()
                .and_then(|bytes| gate_box_unix::lines::recorded_group(&bytes))
                .is_some_and(|recorded| recorded.started.is_some())
        };
        until(|| marker.exists() && names_a_start(), "the command started and its group is recorded");
        let mut stop = Command::new(env!("CARGO_BIN_EXE_gate-box"))
            .args(["box", "stop", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("gate-box starts");
        let mut stdin = stop.stdin.take().expect("stdin is piped");
        stdin.write_all(format!("{request}\n").as_bytes()).expect("the request is written");
        drop(stdin);
        let stopped = stop.wait_with_output().expect("the stop is waited for");
        let ended = run.ended();

        assert_eq!(stopped.status.code(), Some(0), "{}", String::from_utf8_lossy(&stopped.stderr));
        assert!(
            ended.status.is_some_and(|status| status != 0),
            "the stopped command fails the run: {:?}",
            ended.err
        );
        case.run_lock_let_go(LOCK_NAME);
    }

    /// Runs `script` in `sh` in the work folder of a case `name`, which makes the file `$0` once it is ready to be stopped,
    /// and stops it with `box stop` then; checks that no back ref is left, and gives how the run ended.
    fn command_stopped(name: &str, script: &str) -> Ended {
        let case = Case::new(name);
        let commit = case.snapshot();
        let marker = case.base.join("started");
        let command = json!({ "Command": ["/bin/sh", "-c", script, marker.display().to_string()] });
        let request = case.request(&commit, &command);
        let run = lock_run(&[], &request, Vec::new(), false, None);
        let record = format!("{}.pgid", case.work());
        let names_a_start = || {
            fs::read(&record)
                .ok()
                .and_then(|bytes| gate_box_unix::lines::recorded_group(&bytes))
                .is_some_and(|recorded| recorded.started.is_some())
        };
        until(|| marker.exists() && names_a_start(), "the command started and its group is recorded");
        let mut stop = Command::new(env!("CARGO_BIN_EXE_gate-box"))
            .args(["box", "stop", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("gate-box starts");
        let mut stdin = stop.stdin.take().expect("stdin is piped");
        stdin.write_all(format!("{request}\n").as_bytes()).expect("the request is written");
        drop(stdin);
        let stopped = stop.wait_with_output().expect("the stop is waited for");
        let ended = run.ended();

        assert_eq!(stopped.status.code(), Some(0), "{}", String::from_utf8_lossy(&stopped.stderr));
        assert!(
            Path::new(&format!("{}/made.txt", case.work())).exists(),
            "the command changed the tree: {:?}",
            ended.err
        );
        assert_eq!(case.back(), None, "no back commit: {:?}", ended.err);
        let none = back_none_line(NONCE);
        let texts = ended.err_texts();
        assert!(
            !texts
                .iter()
                .any(|line| *line == none.as_str() || line.starts_with("gate: remote sync-back failed")),
            "no back commit is tried: {texts:?}"
        );
        ended
    }

    #[test]
    fn a_command_that_traps_a_stop_s_signal_and_exits_0_ends_1_with_no_back_commit() {
        let ended = command_stopped("stop-trapped", "trap 'exit 0' TERM; echo x > made.txt; : > \"$0\"; sleep 600; exit 9");
        assert_eq!(ended.status, Some(1), "{:?}", ended.err);
    }

    #[test]
    fn a_command_a_stop_s_signal_ends_keeps_143_with_no_back_commit() {
        let ended = command_stopped("stop-signalled", "echo x > made.txt; : > \"$0\"; sleep 600; exit 9");
        assert_eq!(ended.status, Some(143), "{:?}", ended.err);
    }

    #[test]
    fn a_lock_wait_that_runs_out_is_refused_lock_and_starts_nothing() {
        let case = Case::new("lock-ran-out");
        let held = case.run_lock_held_here(LOCK_NAME);
        let marker = case.base.join("ran");
        let script = format!(": > '{}'", marker.display());
        let ended = lock_ran(&case, &script, (&json!({}), &["--test-box-lock-wait-ms", "300"]), Reading::All);
        drop(held);

        assert_eq!(ended.status, Some(75), "{:?}", ended.err);
        let tag = refused_line(NONCE, Refusal::Lock);
        let texts = ended.err_texts();
        assert!(
            texts
                .windows(2)
                .any(|pair| pair[0] == tag && pair[1] == "gate: remote lock signing stayed held past 0 s; nothing ran"),
            "the lock tag, then the line: {:?}",
            ended.err
        );
        assert!(
            texts.contains(&"gate: remote waiting for lock signing: held by another run"),
            "{:?}",
            ended.err
        );
        assert!(!ended.err_has(&started_line(NONCE)), "no start marker: {:?}", ended.err);
        assert!(!marker.exists(), "the command never ran");
        assert!(!case.holder_record(LOCK_NAME).exists(), "no holder record is written");
        assert!(case.lock_free(), "the work lock is free");
    }

    #[test]
    fn a_run_waiting_for_a_lock_keeps_beating() {
        let case = Case::new("lock-beats");
        let commit = case.snapshot();
        let held = case.run_lock_held_here(LOCK_NAME);
        let (waiting, beaten) = (case.base.join("waiting"), case.base.join("beaten-waiting"));
        let marks = vec![(WAITING_FOR_LOCK, waiting), ("gate-remote-heartbeat:", beaten.clone())];
        let run = lock_run(&[], &case.request(&commit, &lock_keys("true")), marks, false, None);
        until(|| beaten.exists(), "a heartbeat after the waiting line");
        drop(held);
        let ended = run.ended();

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        let texts = ended.err_texts();
        let waited = texts
            .iter()
            .position(|line| line.starts_with(WAITING_FOR_LOCK))
            .expect("the waiting line");
        let took = texts
            .iter()
            .position(|line| line.starts_with("gate: remote took lock signing after "))
            .expect("the took line");
        assert!(
            texts[waited..took].iter().any(|line| line.starts_with("gate-remote-heartbeat:")),
            "a beat while it waits: {:?}",
            ended.err
        );
        case.run_lock_let_go(LOCK_NAME);
    }

    #[test]
    fn a_client_gone_during_the_lock_wait_starts_nothing() {
        let case = Case::new("lock-wait-gone");
        let commit = case.snapshot();
        let held = case.run_lock_held_here(LOCK_NAME);
        let marker = case.base.join("ran");
        let request = case.request(&commit, &lock_keys(&format!(": > '{}'", marker.display())));
        let run = lock_run(&[], &request, vec![(WAITING_FOR_LOCK, case.base.join("waiting"))], true, None);
        let ended = run.ended();
        drop(held);

        assert_eq!(ended.status, Some(255), "{:?}", ended.err);
        assert!(!marker.exists(), "the command never ran");
        assert!(!case.holder_record(LOCK_NAME).exists(), "no holder record is written");
        assert!(case.lock_free(), "the work lock is free");
    }

    /// The start of every line a call waiting for the work folder says.
    const WAITING_FOR_WORK: &str = "gate: remote waiting for work folder ";
    /// The heartbeat a waiting call beats itself, its pump not started.
    const WAITING_BEAT: &str = "gate-remote-heartbeat: 0";

    /// Starts `gate-box box --test-heartbeat-ms 50 inputs --stdin` for `step` of the work folder of `case`, the request,
    /// the manifest of `files` and, for a put, their archive on its stdin, followed as [`lock_run`] follows a run.
    fn inputs_run(case: &Case, step: &str, files: &[(&str, &[u8])], marks: Vec<(&'static str, PathBuf)>, close: bool) -> Background {
        let mut input = format!("{}\n{}", case.inputs_request_with(step, &json!({})), manifest_of(files).line()).into_bytes();
        if step == "put" {
            input.extend(archive_of(files));
        }
        let mut child = Command::new(env!("CARGO_BIN_EXE_gate-box"))
            .args(["box", "--test-heartbeat-ms", "50", "inputs", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("gate-box starts");
        let mut stdin = child.stdin.take().expect("stdin is piped");
        stdin.write_all(&input).expect("the request is written");
        drop(stdin);
        followed(child, marks, close)
    }

    /// The marks of a waiting line and then a beat, the second also returned to wait on.
    fn waiting_then_beat(case: &Case) -> (Vec<(&'static str, PathBuf)>, PathBuf) {
        let beaten = case.base.join("beaten-waiting");
        let marks = vec![(WAITING_FOR_WORK, case.base.join("waiting")), (WAITING_BEAT, beaten.clone())];
        (marks, beaten)
    }

    /// Checks `ended` said the waiting line, then a bare beat, then that it took the work folder; where the took line is.
    fn assert_waited_then_took(ended: &Ended) -> usize {
        let texts = ended.err_texts();
        let waiting = work_folder_waiting_line(KEY);
        let waited = texts.iter().position(|line| *line == waiting);
        let beat = ended.err.iter().position(|line| line == WAITING_BEAT);
        let took = texts
            .iter()
            .position(|line| line.starts_with(&format!("gate: remote took work folder {KEY} after ")));
        assert!(
            matches!((waited, beat, took), (Some(waited), Some(beat), Some(took)) if waited < beat && beat < took),
            "waiting, a bare beat, then took: {:?}",
            ended.err
        );
        took.unwrap_or_default()
    }

    #[test]
    fn a_run_behind_a_held_work_lock_waits_then_runs() {
        let case = Case::new("work-wait");
        let commit = case.snapshot();
        let held = case.work_lock_held_here();
        let (marks, beaten) = waiting_then_beat(&case);
        let run = lock_run(&[], &case.request(&commit, &json!({})), marks, false, None);
        until(|| beaten.exists() || run.ended.is_finished(), "a heartbeat after the waiting line");
        drop(held);
        let ended = run.ended();

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        let took = assert_waited_then_took(&ended);
        let started = ended.err_texts().iter().position(|line| *line == started_line(NONCE));
        assert!(started.is_some_and(|started| took < started), "took, then started: {:?}", ended.err);
    }

    #[test]
    fn a_client_gone_while_waiting_for_the_work_folder_starts_nothing() {
        let case = Case::new("work-wait-gone");
        let commit = case.snapshot();
        let held = case.work_lock_held_here();
        let marker = case.base.join("ran");
        let script = format!(": > '{}'", marker.display());
        let request = case.request(&commit, &json!({ "Command": ["/bin/sh", "-c", script] }));
        let run = lock_run(&[], &request, vec![(WAITING_FOR_WORK, case.base.join("waiting"))], true, None);
        let ended = run.ended();
        drop(held);

        assert_eq!(ended.status, Some(255), "{:?}", ended.err);
        assert!(!marker.exists(), "the command never ran");
        assert!(!Path::new(&case.work()).exists(), "nothing is laid out");
        assert!(case.lock_free(), "the work lock is free");
    }

    #[test]
    fn an_inputs_diff_behind_a_held_work_lock_waits_then_answers() {
        let case = Case::new("diff-wait");
        case.snapshot();
        let held = case.work_lock_held_here();
        let (marks, beaten) = waiting_then_beat(&case);
        let diff = inputs_run(&case, "diff", &INPUTS, marks, false);
        until(|| beaten.exists() || diff.ended.is_finished(), "a heartbeat after the waiting line");
        drop(held);
        let ended = diff.ended();

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        assert_eq!(
            ended.out,
            [
                "gate-remote-inputs: need 2",
                "gate-remote-inputs: path cache/x.bin",
                "gate-remote-inputs: path in.txt"
            ]
        );
        assert_waited_then_took(&ended);
    }

    #[test]
    fn a_put_whose_client_goes_while_it_waits_installs_nothing_and_removes_its_stage() {
        let case = Case::new("put-wait-gone");
        case.snapshot();
        let held = case.work_lock_held_here();
        let marks = vec![(WAITING_FOR_WORK, case.base.join("waiting"))];
        let ended = inputs_run(&case, "put", &INPUTS, marks, true).ended();
        drop(held);

        assert_eq!(ended.status, Some(255), "{:?}", ended.err);
        assert!(!Path::new(&case.work()).exists(), "nothing is laid out or installed");
        let stages = fs::read_dir(format!("{}/inputs-stage", case.root())).expect("the stages folder is made");
        assert_eq!(stages.count(), 0, "the put removes its stage");
        assert!(case.lock_free(), "the work lock is free");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_run_waiting_for_a_lock_counts_as_going_for_a_drain() {
        let case = Case::new("lock-drain");
        let root = case.root();
        let commit = case.snapshot();
        let held = case.run_lock_held_here(LOCK_NAME);
        let waiting = case.base.join("waiting");
        let now = DRAIN_NOW.to_string();
        let request = case.request(&commit, &merged(lock_keys("true"), &session_keys("s1")));
        let run = lock_run(
            &["--test-box-now", &now],
            &request,
            vec![(WAITING_FOR_LOCK, waiting.clone())],
            false,
            None,
        );
        until(|| waiting.exists(), "the run waits for the lock");
        raised(&root);
        // Past the session's lease, so only the run's held session keeps it live.
        let going = drained_at(&root, "status", DRAIN_NOW + 600);
        drop(held);
        let ended = run.ended();
        let after = drained_at(&root, "status", DRAIN_NOW + 600);

        assert_eq!(going.status, Some(0), "{:?}", going.err);
        assert_eq!(going.out.last().map(String::as_str), Some("gate: drain state waiting"), "{:?}", going.out);
        assert_eq!(ended.status, Some(0), "the admitted run runs under the barrier: {:?}", ended.err);
        assert_eq!(after.out.last().map(String::as_str), Some("gate: drain state drained"), "{:?}", after.out);
    }

    #[test]
    fn prune_leaves_the_locks_folder_and_no_lock_file_is_removed() {
        let case = Case::new("lock-prune");
        let ended = lock_ran(&case, "true", (&json!({}), &[]), Reading::All);
        assert_eq!(ended.status, Some(0), "{:?}", ended.err);

        let keyed = pruned(&["--root", &case.root(), "--keys", KEY], &[]);
        let aged = pruned(&["--root", &case.root()], &[]);

        assert_eq!(keyed.status, Some(0), "{:?}", keyed.err);
        assert_eq!(aged.status, Some(0), "{:?}", aged.err);
        assert!(Path::new(&format!("{}/locks", case.root())).is_dir(), "the locks folder stays");
        case.run_lock_let_go(LOCK_NAME);
    }

    /// The builder-wide lock around the box's dotnet tool restore.
    const RESTORE_LOCK: &str = "dotnet_tools";
    /// The start of every line a run waiting for [`RESTORE_LOCK`] says.
    const WAITING_FOR_RESTORE: &str = "gate: remote waiting for lock dotnet_tools";
    /// The start of the line a run says when it waits for [`RESTORE_LOCK`] its record names held by `repo` from `pc1`.
    const RESTORE_HELD_BY_REPO: &str = "gate: remote waiting for lock dotnet_tools: held by repo from pc1";

    /// The keys of a run of `script` in `sh` from the repo `repo` and the PC `pc1`, asking for no lock.
    fn restore_keys(script: &str) -> Value {
        json!({ "Command": ["/bin/sh", "-c", script], "Repo": "repo", "Pc": "pc1" })
    }

    impl Case {
        /// [`Case::snapshot`], the commit also holding a dotnet tool manifest.
        fn tools_snapshot(&self) -> String {
            self.snapshot_holding(&[(".config/dotnet-tools.json", "{\n  \"version\": 1\n}\n")])
        }

        /// Whether the work folder of `key` has a tools record, `<work>.tools`.
        fn tools_recorded(&self, key: &str) -> bool {
            Path::new(&format!("{}/work/{key}.tools", self.root())).exists()
        }
    }

    /// The shim `dotnet` whose first run notes `first` in `log`, makes `started`, waits for `go`, notes `first-end` and
    /// exits `status`; every later run notes `later` and exits 0.
    fn first_restore_held(log: &Path, started: &Path, go: &Path, status: i32) -> String {
        let (log, started) = (log.display(), started.display());
        format!(
            "#!/bin/sh\nif [ -e '{started}' ]; then echo later >> '{log}'; exit 0; fi\n\
             echo first >> '{log}'\n: > '{started}'\n{}\necho first-end >> '{log}'\nexit {status}\n",
            waits_for_file(go)
        )
    }

    #[test]
    fn a_second_new_folder_waits_for_the_first_restore() {
        let case = Case::new("restore-two");
        let commit = case.tools_snapshot();
        let (log, started, go) = (case.base.join("log"), case.base.join("started"), case.base.join("go"));
        let (inside, waiting) = (case.base.join("inside"), case.base.join("waiting"));
        // A copy that finds another inside fails, as a restore that collides in the package folder does.
        let shim = format!(
            "#!/bin/sh\nmkdir '{inside}' || exit 9\necho in >> '{log}'\n: > '{started}'\n{}\necho out >> '{log}'\nrmdir '{inside}'\n",
            waits_for_file(&go),
            inside = inside.display(),
            log = log.display(),
            started = started.display()
        );
        let shell = shell_with_shim(&case, "dotnet", &shim);
        let first = lock_run(&[], &case.request(&commit, &restore_keys("true")), Vec::new(), false, Some(&shell));
        until(|| started.exists(), "the first restore is inside");
        let second_keys = merged(case.lock_other_keys(&commit), &restore_keys("true"));
        let marks = vec![(WAITING_FOR_RESTORE, waiting.clone())];
        let second = lock_run(&[], &case.request(&commit, &second_keys), marks, false, Some(&shell));
        until(|| waiting.exists() || second.ended.is_finished(), "the second run waits or ends");
        fs::write(&go, "").expect("the first restore is let go");
        let (first, second) = (first.ended(), second.ended());

        assert_eq!(first.status, Some(0), "{:?}", first.err);
        assert_eq!(second.status, Some(0), "{:?}", second.err);
        assert_eq!(logged(&log), ["in", "out", "in", "out"], "the restores run one after the other");
        let texts = second.err_texts();
        let named = texts.iter().position(|line| line.starts_with(RESTORE_HELD_BY_REPO));
        let took = texts
            .iter()
            .position(|line| line.starts_with("gate: remote took lock dotnet_tools after "));
        let restored = texts.iter().position(|line| line.starts_with("gate: dotnet tool restore took "));
        assert!(
            matches!((named, took, restored), (Some(named), Some(took), Some(restored)) if named < took && took < restored),
            "named the holder, took the lock, then restored: {:?}",
            second.err
        );
        assert!(
            case.tools_recorded(KEY) && case.tools_recorded(LOCK_OTHER_KEY),
            "both tools records are written"
        );
        case.run_lock_let_go(RESTORE_LOCK);
    }

    #[test]
    fn a_failing_restore_lets_the_waiting_one_run() {
        let case = Case::new("restore-first-fails");
        let commit = case.tools_snapshot();
        let (log, started, go) = (case.base.join("log"), case.base.join("started"), case.base.join("go"));
        let waiting = case.base.join("waiting");
        let shell = shell_with_shim(&case, "dotnet", &first_restore_held(&log, &started, &go, 3));
        let first = lock_run(&[], &case.request(&commit, &restore_keys("true")), Vec::new(), false, Some(&shell));
        until(|| started.exists(), "the first restore runs");
        let second_keys = merged(case.lock_other_keys(&commit), &restore_keys("true"));
        let marks = vec![(WAITING_FOR_RESTORE, waiting.clone())];
        let second = lock_run(&[], &case.request(&commit, &second_keys), marks, false, Some(&shell));
        until(|| waiting.exists(), "the second run waits");
        fs::write(&go, "").expect("the first restore is let go");
        let (first, second) = (first.ended(), second.ended());

        assert_eq!(first.status, Some(75), "{:?}", first.err);
        assert!(first.err_has(&refused_line(NONCE, Refusal::Tools)), "{:?}", first.err);
        assert_eq!(second.status, Some(0), "{:?}", second.err);
        assert_eq!(
            logged(&log),
            ["first", "first-end", "later"],
            "the second restore starts once the first failed"
        );
        assert!(!case.tools_recorded(KEY), "no tools record for the failed restore");
        assert!(case.tools_recorded(LOCK_OTHER_KEY), "the second's tools record is written");
        case.run_lock_let_go(RESTORE_LOCK);
    }

    #[test]
    fn a_restore_lock_that_stays_held_refuses_tools() {
        let case = Case::new("restore-ran-out");
        let commit = case.tools_snapshot();
        let (log, marker) = (case.base.join("log"), case.base.join("ran"));
        let shell = shell_with_shim(&case, "dotnet", &format!("#!/bin/sh\necho \"$*\" >> '{}'\n", log.display()));
        let held = case.run_lock_held_here(RESTORE_LOCK);
        let request = case.request(&commit, &restore_keys(&format!(": > '{}'", marker.display())));
        let seams = ["--test-box-lock-wait-ms", "300"];
        let ended = ran_in(&seams, &request, Reading::All, &case.base.join("beaten"), Some(&shell));
        drop(held);

        assert_eq!(ended.status, Some(75), "{:?}", ended.err);
        let (tag, tools) = (refused_line(NONCE, Refusal::Tools), gate_wire::tools_line(KEY));
        let texts = ended.err_texts();
        assert!(
            texts.windows(2).any(|pair| pair[0] == tag && pair[1] == tools),
            "the tools tag, then its line: {:?}",
            ended.err
        );
        let last: Vec<&str> = texts.into_iter().filter(|line| !line.starts_with("gate-remote-heartbeat:")).collect();
        assert!(
            last.ends_with(&["gate: remote lock dotnet_tools stayed held past 0 s; nothing ran", &tag, &tools]),
            "the run-out line, the tag and the tools line, last: {:?}",
            ended.err
        );
        assert!(logged(&log).is_empty(), "no dotnet ran: {:?}", logged(&log));
        assert!(!marker.exists(), "the command never ran");
        assert!(!case.tools_recorded(KEY), "no tools record");
        assert!(!case.holder_record(RESTORE_LOCK).exists(), "no holder record is written");
        case.ended_clean();
    }

    #[test]
    fn a_client_gone_while_waiting_for_the_restore_lock_starts_nothing() {
        let case = Case::new("restore-wait-gone");
        let commit = case.tools_snapshot();
        let (log, marker) = (case.base.join("log"), case.base.join("ran"));
        let shell = shell_with_shim(&case, "dotnet", &format!("#!/bin/sh\necho \"$*\" >> '{}'\n", log.display()));
        let held = case.run_lock_held_here(RESTORE_LOCK);
        let request = case.request(&commit, &restore_keys(&format!(": > '{}'", marker.display())));
        let marks = vec![(WAITING_FOR_RESTORE, case.base.join("waiting"))];
        let ended = lock_run(&[], &request, marks, true, Some(&shell)).ended();
        drop(held);

        assert_eq!(ended.status, Some(255), "{:?}", ended.err);
        assert!(logged(&log).is_empty(), "no dotnet ran: {:?}", logged(&log));
        assert!(!marker.exists(), "the command never ran");
        assert!(!case.tools_recorded(KEY), "no tools record");
        assert!(!case.holder_record(RESTORE_LOCK).exists(), "no holder record is written");
        case.ended_clean();
    }

    #[test]
    fn a_killed_box_s_restore_is_waited_for_until_its_group_ends() {
        let case = Case::new("restore-orphan");
        let commit = case.tools_snapshot();
        let (log, started, go) = (case.base.join("log"), case.base.join("started"), case.base.join("go"));
        let orphaned = case.base.join("orphaned");
        let shell = shell_with_shim(&case, "dotnet", &first_restore_held(&log, &started, &go, 0));
        let holder = lock_run(&[], &case.request(&commit, &restore_keys("true")), Vec::new(), false, Some(&shell));
        until(|| started.exists(), "the first restore runs");
        let record = format!("{}.tools.pgid", case.work());
        let names_a_start = || {
            fs::read(&record)
                .ok()
                .and_then(|bytes| gate_box_unix::lines::recorded_group(&bytes))
                .is_some_and(|recorded| recorded.started.is_some())
        };
        until(names_a_start, "the restore's group and its leader's start are recorded");
        let pid = i32::try_from(holder.pid).expect("a pid fits");
        // SAFETY: `kill` with the holder box's own pid touches no memory.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0, "the holder box is killed");
        let killed = holder.ended();
        assert_eq!(killed.status, None, "killed by a signal: {:?}", killed.err);

        let second_keys = merged(case.lock_other_keys(&commit), &restore_keys("true"));
        let marks = vec![(WAITING_FOR_RESTORE, orphaned.clone())];
        let waiter = lock_run(&[], &case.request(&commit, &second_keys), marks, false, Some(&shell));
        until(|| orphaned.exists(), "the second run waits");
        fs::write(&go, "").expect("the first restore is let go");
        let second = waiter.ended();

        assert_eq!(second.status, Some(0), "{:?}", second.err);
        let orphan = format!("{RESTORE_HELD_BY_REPO}, whose box ended; its command still runs");
        assert!(second.err_texts().contains(&orphan.as_str()), "the orphan is named: {:?}", second.err);
        assert_eq!(
            logged(&log),
            ["first", "first-end", "later"],
            "the second restore starts once the first's group ended"
        );
        case.run_lock_let_go(RESTORE_LOCK);
    }

    #[test]
    fn a_run_waiting_for_the_restore_lock_keeps_beating() {
        let case = Case::new("restore-beats");
        let commit = case.tools_snapshot();
        let shell = shell_with_shim(&case, "dotnet", "#!/bin/sh\nexit 0\n");
        let held = case.run_lock_held_here(RESTORE_LOCK);
        let (waiting, beaten) = (case.base.join("waiting"), case.base.join("beaten-waiting"));
        let marks = vec![(WAITING_FOR_RESTORE, waiting), ("gate-remote-heartbeat:", beaten.clone())];
        let run = lock_run(&[], &case.request(&commit, &restore_keys("true")), marks, false, Some(&shell));
        until(|| beaten.exists(), "a heartbeat after the waiting line");
        drop(held);
        let ended = run.ended();

        assert_eq!(ended.status, Some(0), "{:?}", ended.err);
        let texts = ended.err_texts();
        let waited = texts
            .iter()
            .position(|line| line.starts_with(WAITING_FOR_RESTORE))
            .expect("the waiting line");
        let took = texts
            .iter()
            .position(|line| line.starts_with("gate: remote took lock dotnet_tools after "))
            .expect("the took line");
        assert!(
            texts[waited..took].iter().any(|line| line.starts_with("gate-remote-heartbeat:")),
            "a beat while it waits: {:?}",
            ended.err
        );
        case.run_lock_let_go(RESTORE_LOCK);
    }

    #[test]
    fn a_restore_whose_record_matches_takes_no_lock() {
        let case = Case::new("restore-matches");
        let commit = case.tools_snapshot();
        let log = case.base.join("log");
        let shell = shell_with_shim(&case, "dotnet", &format!("#!/bin/sh\necho \"$*\" >> '{}'\n", log.display()));
        let request = case.request(&commit, &restore_keys("true"));
        let first = ran_in(&[], &request, Reading::All, &case.base.join("beaten"), Some(&shell));
        assert_eq!(first.status, Some(0), "{:?}", first.err);
        assert!(case.tools_recorded(KEY), "the tools record is written");

        let held = case.run_lock_held_here(RESTORE_LOCK);
        let seams = ["--test-box-lock-wait-ms", "300"];
        let second = ran_in(&seams, &request, Reading::All, &case.base.join("beaten-again"), Some(&shell));
        drop(held);

        assert_eq!(second.status, Some(0), "{:?}", second.err);
        assert!(!second.err_texts().iter().any(|line| line.contains("dotnet_tools")), "{:?}", second.err);
        assert_eq!(logged(&log), ["tool restore"], "only the first run restores");
    }

    #[test]
    fn a_run_without_repo_or_pc_still_restores() {
        let unusable = json!({ "Repo": 7, "Pc": ["pc1"] });
        for (name, keys) in [("restore-unnamed", json!({})), ("restore-unusable", unusable)] {
            let case = Case::new(name);
            let commit = case.tools_snapshot();
            let seen = case.base.join("seen.json");
            let holder = case.holder_record(RESTORE_LOCK);
            let shim = format!("#!/bin/sh\ncp '{}' '{}'\n", holder.display(), seen.display());
            let shell = shell_with_shim(&case, "dotnet", &shim);
            let request = case.request(&commit, &keys);
            let ended = ran_in(&[], &request, Reading::All, &case.base.join("beaten"), Some(&shell));

            assert_eq!(ended.status, Some(0), "{name}: {:?}", ended.err);
            let record = fs::read_to_string(&seen).expect("the restore ran under the lock");
            let record: Value = serde_json::from_str(&record).expect("the holder record is JSON");
            assert_eq!((&record["repo"], &record["pc"]), (&json!("?"), &json!("?")), "{name}");
            assert_eq!(record["work"], json!(format!("{}.tools", case.work())), "{name}");
            assert_eq!(record["job"], json!(format!("gate-remote-{KEY}-0123456789ab-tools")), "{name}");
            assert!(case.tools_recorded(KEY), "{name}: the tools record is written");
            case.run_lock_let_go(RESTORE_LOCK);
        }
    }
}
