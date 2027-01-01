//! The fetch from the builder: a Ctrl+C, the transport's end and the retries.

use super::*;

/// git's call to the builder fails while the console interrupt is raised, as a Ctrl+C ends the git it reaches: the
/// run is an interrupt, not the client's failure. The worktree is a repository of the test's own, so the fetch finds
/// its pack folder and git's fetch itself runs.
#[test]
fn a_ctrl_c_during_a_sync_back_call_to_the_builder_is_an_interrupt() {
    let folder = crate::test_support::temp_dir().join(format!("gate-sync-back-interrupt-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("the test's folder can be made");
    let root = folder.to_string_lossy().into_owned();
    let log = folder.join("out.log");
    let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
    let interrupt = Interrupt::install().expect("the console handler is installed");
    interrupt.raise();
    let call = RemoteCall {
        commit_stage: false,
        critical: false,
        cross_build: None,
        builder: &crate::test_support::HOST,
        key: "app-1a2b3c4d",
        lane: None,
        session: "0123456789abcdef0123456789abcdef",
        root: &root,
        root_id: crate::route::root_id(&root).expect("the test's folder's id is read"),
        leaf: "app",
        siblings: Vec::new(),
        repo: "app",
        subfolder: "",
        words: &[],
        outputs: &[],
        outputs_list: None,
        outputs_withheld: false,
        bins_withheld: false,
        given: &[],
        declared_no_outputs: false,
        pre_restore: None,
        failure_outputs: &[],
        dropped_no_build: false,
        send: None,
        desktop: None,
        inputs: &[],
        user_tools: &[],
        log: &log,
        timeout: 60,
        usual: None,
        stall: 60,
        tail: 0,
        no_markers: false,
        bring_tracked: &[],
        lock: None,
        godot: None,
        env: &[],
        interrupt: Some(interrupt),
        state: &state,
        state_dir: Path::new(r"C:\gate-sync-back-tests"),
        spare_folders: &[],
        warmth: crate::remote::Warmth::Unasked,
    };
    let transport = Local::new(r"local:C:\gate-sync-back-tests", None).expect("a local transport");
    let mut attempt = Attempt::for_tests(&call, &transport);
    let git = Git::find(&folder).expect("git is found");
    git.output(&git::Call::bounded(&folder, &["init", "--quiet"], git::GIT_BOUNDS))
        .expect("the test's folder is made a repository");
    let objects = folder.join(".git").join("objects");
    let quarantine = Quarantine::made(&objects, &incoming_name(std::process::id(), 1, NONCE)).expect("the quarantine is made");
    let remote = Remote {
        url: r"C:\gate-sync-back-tests\no-such.git",
        pack: None,
        ssh: None,
        reference: "refs/gate-back/app-1a2b3c4d",
    };

    let snapshot = Snapshot {
        commit: SNAPSHOT.to_owned(),
        bridge: None,
        objects: objects.clone(),
        head: None,
        base: None,
    };
    let target = Target::new(routed("app", &root), "app", &snapshot, "app-1a2b3c4d");
    let worktree = Worktree {
        target: &target,
        git,
        pair: false,
    };

    let listed = has_back(&mut attempt, &worktree, &remote);
    std::fs::remove_file(&log).expect("the ls-remote's call opened the log");
    let fetched = fetch(&mut attempt, &worktree, &remote, &quarantine, 0);

    assert!(matches!(listed, Err(End::Interrupted)), "the ls-remote: {listed:?}");
    assert!(matches!(fetched, Err(End::Interrupted)), "the fetch: {fetched:?}");
    assert!(log.exists(), "the fetch's own git call was started, which opens the log");
    std::fs::remove_dir_all(&folder).expect("the test's folder can be removed");
}

#[test]
fn the_network_calls_carry_the_pack_then_dash_dash_the_url_and_the_ref() {
    let remote = Remote {
        url: "builder:D:/gate-remote/app.git",
        pack: Some("pwsh -NoProfile -NonInteractive -Command git-upload-pack"),
        ssh: Some("ssh -o BatchMode=yes"),
        reference: "refs/gate-back/app-1a2b3c4d",
    };
    assert_eq!(
        remote.args(&["ls-remote"]),
        [
            "ls-remote",
            "--upload-pack=pwsh -NoProfile -NonInteractive -Command git-upload-pack",
            "--",
            "builder:D:/gate-remote/app.git",
            "refs/gate-back/app-1a2b3c4d",
        ]
    );
    let local = Remote { pack: None, ..remote };
    assert_eq!(
        local.args(&["-c", "fetch.fsckObjects=true", "fetch", "-q"]),
        [
            "-c",
            "fetch.fsckObjects=true",
            "fetch",
            "-q",
            "--",
            "builder:D:/gate-remote/app.git",
            "refs/gate-back/app-1a2b3c4d"
        ]
    );
}

/// The fetch turns off git's automatic housekeeping, whose lock a Ctrl+C during the fetch can leave behind: the
/// two config overrides it carries before the verb, as the `fetch.fsckObjects` one does.
#[test]
fn the_fetch_turns_off_auto_maintenance() {
    let remote = Remote {
        url: "builder:D:/gate-remote/app.git",
        pack: None,
        ssh: None,
        reference: "refs/gate-back/app-1a2b3c4d",
    };
    let args = remote.args(&FETCH_WORDS);
    let verb = args.iter().position(|word| word == "fetch").expect("the fetch verb is in the words");
    let pairs: Vec<(&str, &str)> = args[..verb].windows(2).map(|pair| (pair[0].as_str(), pair[1].as_str())).collect();
    assert!(pairs.contains(&("-c", "maintenance.auto=false")), "{args:?}");
    assert!(pairs.contains(&("-c", "gc.auto=0")), "{args:?}");
}

/// Every file under `objects` but those in the folder `left_out`, sorted.
fn stored(objects: &Path, left_out: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut folders = vec![objects.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).expect("a folder of the store can be listed") {
            let path = entry.expect("an entry can be read").path();
            if path == left_out {
                continue;
            }
            if path.is_dir() {
                folders.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// A fetch run with the quarantine's two variables writes nothing into the real store, and the commit it brought
/// is read through them alone: `FETCH_HEAD` names it, the real store lacks it, and the quarantine holds it.
#[test]
fn a_fetch_into_the_quarantine_leaves_the_real_store_alone_and_is_read_through_it() {
    let builder = repository("quarantine-builder");
    asked(&builder, &[], &["add", "-A"]).expect("the builder's file is added");
    asked(&builder, &[], &[&COMMITTER[..], &["commit", "--quiet", "-m", "back"]].concat()).expect("the builder commits");
    let client = repository("quarantine-client");
    let objects = client.join(".git").join("objects");
    let folder = objects.join("incoming-gate-test");
    std::fs::create_dir(&folder).expect("the quarantine can be made");
    let before = stored(&objects, &folder);
    let real = alternates(&objects);
    let set = [
        ("GIT_OBJECT_DIRECTORY", folder.as_os_str()),
        ("GIT_ALTERNATE_OBJECT_DIRECTORIES", real.as_os_str()),
    ];
    let url = builder.to_string_lossy();

    asked(&client, &set, &["fetch", "--quiet", "--no-tags", "--", &url, "HEAD"]).expect("the fetch goes through");

    assert_eq!(stored(&objects, &folder), before, "the real store is as it was");
    let back = asked(&client, &[], &["rev-parse", "FETCH_HEAD"]).expect("FETCH_HEAD names the commit");
    let back = back.trim_end();
    assert!(asked(&client, &[], &["cat-file", "-e", back]).is_err(), "the real store lacks {back}");
    assert_eq!(
        asked(&client, &set, &["cat-file", "-e", back]),
        Ok(String::new()),
        "the quarantine holds {back}"
    );
    std::fs::remove_dir_all(&builder).expect("the builder can be removed");
    std::fs::remove_dir_all(&client).expect("the client can be removed");
}

/// git reads a C-quoted entry of `GIT_ALTERNATE_OBJECT_DIRECTORIES` whole, so a real store whose path holds the
/// list's separator `;` is still read through it; unquoted, the path splits there and the object is not found.
#[test]
fn an_alternate_quoted_for_a_path_holding_a_semicolon_is_honoured() {
    let root = repository("alternates;semicolon");
    let objects = root.join(".git").join("objects");
    let id = asked(&root, &[], &["hash-object", "-w", "a.txt"]).expect("the file is stored");
    let id = id.trim_end();
    let folder = objects.join("incoming-gate-test");
    std::fs::create_dir(&folder).expect("the quarantine can be made");
    let quoted = alternates(&objects);
    let through = |alternate: &OsStr| {
        let set = [
            ("GIT_OBJECT_DIRECTORY", folder.as_os_str()),
            ("GIT_ALTERNATE_OBJECT_DIRECTORIES", alternate),
        ];
        asked(&root, &set, &["cat-file", "-e", id])
    };

    assert!(quoted.to_string_lossy().starts_with('"'), "a path holding ';' is quoted: {quoted:?}");
    assert_eq!(through(&quoted), Ok(String::new()), "the quoted store is read");
    assert!(through(objects.as_os_str()).is_err(), "unquoted, the path splits at its ';'");
    assert_eq!(
        alternates(Path::new(r"C:\work\app\.git\objects")),
        OsStr::new(r"C:\work\app\.git\objects"),
        "no ';', no quotes"
    );
    std::fs::remove_dir_all(&root).expect("the repository can be removed");
}

/// The repository of the test `name`'s own whose one commit is the snapshot, and this process's quarantine in it,
/// which waits 50 ms for a held file and holds a back commit of the snapshot's own tree: the repository, the
/// snapshot, the back commit and the quarantine.
fn backed(name: &str) -> (PathBuf, Snapshot, String, Quarantine) {
    let root = repository(name);
    asked(&root, &[], &["add", "-A"]).expect("the file is added");
    asked(&root, &[], &[&COMMITTER[..], &["commit", "--quiet", "-m", "snapshot"]].concat()).expect("the snapshot is committed");
    let snapshot = asked(&root, &[], &["rev-parse", "HEAD"]).expect("HEAD is read").trim_end().to_owned();
    let objects = root.join(".git").join("objects");
    let mut quarantine = Quarantine::made(&objects, &incoming_name(std::process::id(), 1, NONCE)).expect("the quarantine is made");
    quarantine.wait = Duration::from_millis(50);
    let tree = format!("{snapshot}^{{tree}}");
    let words = [&COMMITTER[..], &["commit-tree", "-p", &snapshot, "-m", "back", &tree]].concat();
    let back = asked(&root, &quarantine.env(), &words).expect("the back commit is made");
    let snapshot = Snapshot {
        commit: snapshot,
        bridge: None,
        objects,
        head: None,
        base: None,
    };
    (root, snapshot, back.trim_end().to_owned(), quarantine)
}

/// How a sync-back whose move failed ends: `ended` is a passing run's 1, the repository `root` holds no kept ref, the
/// quarantine stays marked after the sync-back's removal, and the log `log` says one line of where it is kept.
fn assert_unmoved(ended: &Result<End, End>, root: &Path, quarantine: &Quarantine, log: &Path) {
    assert!(matches!(ended, Ok(End::Status(1))), "{ended:?}");
    let kept = format!("refs/gate-remote/{KEY}-back");
    assert!(asked(root, &[], &["rev-parse", "--verify", "--quiet", &kept]).is_err(), "no kept ref");
    assert_eq!(quarantine.removed(HANG_GUARD, || {}), None, "the sync-back's removal says nothing");
    assert!(quarantine.folder.join("gate-kept").exists(), "the quarantine stays, marked kept");
    let said = crate::remote::log_texts(log);
    let owner = "gate: remote changes not applied: the fetched objects could not be moved into the repository: ";
    assert_eq!(said.lines().filter(|line| line.starts_with(owner)).count(), 1, "{said}");
}

/// The back commit `back`'s loose object in the quarantine `folder`.
fn loose_object(folder: &Path, back: &str) -> PathBuf {
    folder.join(&back[..2]).join(&back[2..])
}

/// A back commit that may be applied, whose objects cannot be moved in as one is held open past the wait, is
/// neither applied nor kept.
#[test]
fn a_back_commit_whose_objects_cannot_be_moved_in_is_not_applied() {
    let (root, snapshot, back, quarantine) = backed("unmoved-receive");
    let shown = root.to_string_lossy().into_owned();
    let log = test_log("unmoved-receive");
    let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
    let call = call_in(&shown, &log, &state);
    let transport = Local::new(r"local:C:\gate-sync-back-tests", None).expect("a local transport");
    let mut attempt = Attempt::for_tests(&call, &transport);
    let target = Target::new(routed("app", &shown), "app", &snapshot, KEY);
    let worktree = Worktree {
        target: &target,
        git: Git::find(&root).expect("git is found"),
        pair: false,
    };
    let handle = held_open(&loose_object(&quarantine.folder, &back));

    let back_of = Back {
        commit: &back,
        quarantine: &quarantine,
    };
    let ended = receive(&mut attempt, &worktree, &back_of, 0);

    drop(handle);
    assert_unmoved(&ended, &root, &quarantine, &log);
    assert!(
        !std::fs::read_to_string(&log).expect("the log").contains("synced back"),
        "nothing is applied"
    );
    std::fs::remove_dir_all(&root).expect("the repository can be removed");
    std::fs::remove_file(&log).expect("the log can be removed");
}

/// A refused back commit whose objects cannot be moved in, as one is held open past the wait, is not kept, and the
/// refusal's own line is not said.
#[test]
fn a_refused_back_commit_whose_objects_cannot_be_moved_in_is_not_kept() {
    let (root, snapshot, back, quarantine) = backed("unmoved-refused");
    let shown = root.to_string_lossy().into_owned();
    let log = test_log("unmoved-refused");
    let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
    let call = call_in(&shown, &log, &state);
    let transport = Local::new(r"local:C:\gate-sync-back-tests", None).expect("a local transport");
    let mut attempt = Attempt::for_tests(&call, &transport);
    let target = Target::new(routed("app", &shown), "app", &snapshot, KEY);
    let worktree = Worktree {
        target: &target,
        git: Git::find(&root).expect("git is found"),
        pair: false,
    };
    let handle = held_open(&loose_object(&quarantine.folder, &back));

    let back_of = Back {
        commit: &back,
        quarantine: &quarantine,
    };
    let ended = refused_end(&mut attempt, &worktree, &back_of, "gate: the refusal's own line".to_owned(), 0);

    drop(handle);
    assert_unmoved(&ended, &root, &quarantine, &log);
    assert!(
        !std::fs::read_to_string(&log).expect("the log").contains("the refusal's own line"),
        "the refusal is not said"
    );
    std::fs::remove_dir_all(&root).expect("the repository can be removed");
    std::fs::remove_file(&log).expect("the log can be removed");
}

/// A fetch whose first try fails before the banner is tried again with the same variables, so the retry writes into
/// the same quarantine: the commit it brought is read through it, and the real store lacks it. The first try's
/// pack command fails as ssh does when the builder closes the connection before its banner.
#[test]
fn a_fetch_retried_before_the_banner_writes_into_the_same_quarantine() {
    let builder = repository("retry-builder");
    asked(&builder, &[], &["add", "-A"]).expect("the builder's file is added");
    asked(&builder, &[], &[&COMMITTER[..], &["commit", "--quiet", "-m", "back"]].concat()).expect("the builder commits");
    let client = repository("retry-client");
    asked(&client, &[], &["add", "-A"]).expect("the client's file is added");
    asked(&client, &[], &[&COMMITTER[..], &["commit", "--quiet", "-m", "base"]].concat()).expect("the client commits");
    let base = asked(&client, &[], &["rev-parse", "HEAD"]).expect("HEAD is read").trim_end().to_owned();
    let objects = client.join(".git").join("objects");
    let quarantine = Quarantine::made(&objects, &incoming_name(std::process::id(), 1, NONCE)).expect("the quarantine is made");
    let marker = crate::test_support::temp_dir().join(format!("gate-sync-back-retry-{}", std::process::id()));
    if marker.exists() {
        std::fs::remove_file(&marker).expect("an earlier run's marker is removed");
    }
    let at = marker.to_string_lossy().replace('\\', "/");
    let pack = format!(
        "f() {{ if [ -e '{at}' ]; then git-upload-pack \"$@\"; else : > '{at}'; \
         echo 'kex_exchange_identification: read: Connection reset by peer' >&2; exit 128; fi; }}; f"
    );
    let url = builder.to_string_lossy().into_owned();
    let remote = Remote {
        url: &url,
        pack: Some(&pack),
        ssh: None,
        reference: "HEAD",
    };
    let shown = client.to_string_lossy().into_owned();
    let log = test_log("retry");
    let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
    let call = call_in(&shown, &log, &state);
    let transport = Local::new(r"local:C:\gate-sync-back-tests", None).expect("a local transport");
    let mut attempt = Attempt::for_tests(&call, &transport);
    let snapshot = Snapshot {
        commit: base,
        bridge: None,
        objects: objects.clone(),
        head: None,
        base: None,
    };
    let target = Target::new(routed("app", &shown), "app", &snapshot, KEY);
    let worktree = Worktree {
        target: &target,
        git: Git::find(&client).expect("git is found"),
        pair: false,
    };

    let fetched = fetch(&mut attempt, &worktree, &remote, &quarantine, 0);

    assert!(matches!(fetched, Ok(None)), "{fetched:?}");
    let said = crate::remote::log_texts(&log);
    assert!(
        said.contains("gate: builder did not answer the ssh banner; trying again (1 of 3)"),
        "{said}"
    );
    let back = asked(&builder, &[], &["rev-parse", "HEAD"]).expect("the builder's commit is read");
    let back = back.trim_end();
    assert!(asked(&client, &[], &["cat-file", "-e", back]).is_err(), "the real store lacks {back}");
    assert_eq!(
        asked(&client, &quarantine.env(), &["cat-file", "-e", back]),
        Ok(String::new()),
        "the quarantine holds {back}"
    );
    let quarantines = std::fs::read_dir(&objects)
        .expect("the store can be listed")
        .filter(|entry| {
            let entry = entry.as_ref().expect("an entry can be read");
            entry.file_name().to_string_lossy().starts_with("incoming-gate-")
        })
        .count();
    assert_eq!(quarantines, 1, "no other quarantine was made");
    std::fs::remove_dir_all(&builder).expect("the builder can be removed");
    std::fs::remove_dir_all(&client).expect("the client can be removed");
    std::fs::remove_file(&marker).expect("the marker can be removed");
    std::fs::remove_file(&log).expect("the log can be removed");
}

/// A commit stage's snapshot no object of the worktree names still fetches: the negotiation tip is given only when
/// the store holds the snapshot, as a `git gc --prune=now` during a stage can take a loose snapshot away.
#[test]
fn a_fetch_whose_snapshot_is_gone_fetches_without_the_tip() {
    let builder = repository("gone-builder");
    asked(&builder, &[], &["add", "-A"]).expect("the builder's file is added");
    asked(&builder, &[], &[&COMMITTER[..], &["commit", "--quiet", "-m", "back"]].concat()).expect("the builder commits");
    let client = repository("gone-client");
    let objects = client.join(".git").join("objects");
    let quarantine = Quarantine::made(&objects, &incoming_name(std::process::id(), 1, NONCE)).expect("the quarantine is made");
    let url = builder.to_string_lossy().into_owned();
    let remote = Remote {
        url: &url,
        pack: None,
        ssh: None,
        reference: "HEAD",
    };
    let shown = client.to_string_lossy().into_owned();
    let log = test_log("gone");
    let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
    let mut call = call_in(&shown, &log, &state);
    call.commit_stage = true;
    let transport = Local::new(r"local:C:\gate-sync-back-tests", None).expect("a local transport");
    let mut attempt = Attempt::for_tests(&call, &transport);
    let snapshot = Snapshot {
        commit: SNAPSHOT.to_owned(),
        bridge: None,
        objects: objects.clone(),
        head: None,
        base: None,
    };
    let target = Target::new(routed("app", &shown), "app", &snapshot, KEY);
    let worktree = Worktree {
        target: &target,
        git: Git::find(&client).expect("git is found"),
        pair: false,
    };

    let fetched = fetch(&mut attempt, &worktree, &remote, &quarantine, 0);

    assert!(matches!(fetched, Ok(None)), "{fetched:?}");
    let back = asked(&builder, &[], &["rev-parse", "HEAD"]).expect("the builder's commit is read");
    let back = back.trim_end();
    assert!(asked(&client, &[], &["cat-file", "-e", back]).is_err(), "the real store lacks {back}");
    assert_eq!(
        asked(&client, &quarantine.env(), &["cat-file", "-e", back]),
        Ok(String::new()),
        "the quarantine holds {back}"
    );
    std::fs::remove_dir_all(&builder).expect("the builder can be removed");
    std::fs::remove_dir_all(&client).expect("the client can be removed");
    std::fs::remove_file(&log).expect("the log can be removed");
}

/// A stage's snapshot the check finds and that goes before the fetch: git cannot read the tip, so the fetch is made
/// again without it and says the snapshot went.
#[test]
fn a_stage_s_snapshot_that_goes_before_the_fetch_is_fetched_without_a_tip() {
    let builder = repository("tip-gone-builder");
    asked(&builder, &[], &["add", "-A"]).expect("the builder's file is added");
    asked(&builder, &[], &[&COMMITTER[..], &["commit", "--quiet", "-m", "back"]].concat()).expect("the builder commits");
    let client = repository("tip-gone-client");
    asked(&client, &[], &["add", "-A"]).expect("the client's file is added");
    let tree = asked(&client, &[], &["write-tree"]).expect("the client's tree is written");
    let snapshot = asked(
        &client,
        &[],
        &[&COMMITTER[..], &["commit-tree", tree.trim_end(), "-m", "snapshot"]].concat(),
    )
    .expect("the stage's snapshot is made");
    let snapshot = snapshot.trim_end().to_owned();
    let objects = client.join(".git").join("objects");
    let quarantine = Quarantine::made(&objects, &incoming_name(std::process::id(), 1, NONCE)).expect("the quarantine is made");
    let url = builder.to_string_lossy().into_owned();
    let remote = Remote {
        url: &url,
        pack: None,
        ssh: None,
        reference: "HEAD",
    };
    let shown = client.to_string_lossy().into_owned();
    let log = test_log("tip-gone");
    let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
    let mut call = call_in(&shown, &log, &state);
    call.commit_stage = true;
    let transport = Local::new(r"local:C:\gate-sync-back-tests", None).expect("a local transport");
    let mut attempt = Attempt::for_tests(&call, &transport);
    let made = Snapshot {
        commit: snapshot.clone(),
        bridge: None,
        objects: objects.clone(),
        head: None,
        base: None,
    };
    let target = Target::new(routed("app", &shown), "app", &made, KEY);
    let worktree = Worktree {
        target: &target,
        git: Git::find(&client).expect("git is found"),
        pair: false,
    };
    let loose = objects.join(&snapshot[..2]).join(&snapshot[2..]);
    BEFORE_FETCH.set(Some(Box::new(move |_: &Path| {
        std::fs::remove_file(&loose).expect("the snapshot's object can be removed");
    })));

    let fetched = fetch(&mut attempt, &worktree, &remote, &quarantine, 0);

    BEFORE_FETCH.set(None);
    assert!(matches!(fetched, Ok(None)), "{fetched:?}");
    let said = crate::remote::log_texts(&log);
    assert!(
        said.contains(&format!(
            "gate: the stage's snapshot {snapshot} went before the fetch; fetching without it"
        )),
        "{said}"
    );
    let back = asked(&builder, &[], &["rev-parse", "HEAD"]).expect("the builder's commit is read");
    let back = back.trim_end();
    assert!(asked(&client, &[], &["cat-file", "-e", back]).is_err(), "the real store lacks {back}");
    assert_eq!(
        asked(&client, &quarantine.env(), &["cat-file", "-e", back]),
        Ok(String::new()),
        "the quarantine holds {back}"
    );
    std::fs::remove_dir_all(&builder).expect("the builder can be removed");
    std::fs::remove_dir_all(&client).expect("the client can be removed");
    std::fs::remove_file(&log).expect("the log can be removed");
}
