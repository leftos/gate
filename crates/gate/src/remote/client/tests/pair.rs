//! Pair runs, the macOS builder's manifest, and the folders and locks a run holds.

use super::*;

/// The macOS builder `mac-1`.
fn mac_builder() -> gate_router::Builder {
    gate_router::Builder {
        alias: "mac-1".to_owned(),
        os: BuilderOs::Macos,
        root: Some("/Users/b/gate-remote".to_owned()),
        slots: 1,
        id: None,
        data: None,
    }
}

/// A sibling pair's run with inputs in both trees builds the same manifest for a macOS builder as for a Windows
/// one: each tree's files under its own prefix, and the pair's `layout` key.
#[test]
fn a_macos_pair_run_builds_the_manifest_a_windows_one_does() {
    let pair = Pair::new("client-macos-pair-inputs", &["lib"]);
    let mut run = pair.run(&pair.root, &["lib"]);
    let log = pair.top.join("out.log");
    for name in ["app", "lib"] {
        let folder = pair.folder(name);
        git_at(&folder, &["init", "--quiet"]);
        fs::write(folder.join(".gitignore"), "secrets/\n").expect("the .gitignore can be written");
        fs::create_dir_all(folder.join("secrets")).expect("the folder can be made");
        fs::write(folder.join("secrets").join("a.txt"), name).expect("the input can be written");
    }
    let globs = ["secrets/**".to_owned()];
    run.siblings[0].inputs = globs.to_vec();
    let mac = mac_builder();
    let transport = nowhere();
    // Each call keeps its own state folder, so neither manifest is built from the hash cache the other wrote.
    let sent_for = |builder: &gate_router::Builder, state: &Path| {
        let siblings = carried(&run.root, &run.siblings).expect("the run's siblings check");
        let call = RemoteCall {
            builder,
            inputs: &globs,
            user_tools: &[],
            state_dir: state,
            ..pair_call(&run, siblings, &log)
        };
        match super::super::inputs::sent(&mut attempt(&call, &transport)) {
            Ok(Some(built)) => built.line,
            Ok(None) => unreachable!("the run sends its inputs, but it sent none"),
            Err(end) => unreachable!("the run sends its inputs, but it ended: {end:?}"),
        }
    };

    let on_mac = sent_for(&mac, &pair.top.join("state-mac"));
    let on_windows = sent_for(&crate::test_support::HOST, &pair.top.join("state-windows"));

    assert_eq!(on_mac, on_windows, "the same manifest for either builder");
    assert!(on_mac.contains("\"layout\":"), "{on_mac}");
    assert!(on_mac.contains("app/secrets/a.txt") && on_mac.contains("lib/secrets/a.txt"), "{on_mac}");
}

/// A sibling pair's run on a macOS builder with no inputs declared sends the pair's empty manifest, its `layout`
/// key alone, when the pair inputs marker shows an earlier pair run sent inputs: the sweep a Windows builder's
/// run sends.
#[test]
fn a_macos_pair_run_with_the_pair_marker_sends_the_sweep() {
    let pair = Pair::new("client-macos-pair-sweep", &["lib"]);
    let run = pair.run(&pair.root, &["lib"]);
    let log = pair.top.join("out.log");
    let state = pair.top.join("state");
    let mac = mac_builder();
    let transport = nowhere();
    let siblings = carried(&run.root, &run.siblings).expect("the run's siblings check");
    let call = RemoteCall {
        builder: &mac,
        state_dir: &state,
        ..pair_call(&run, siblings, &log)
    };
    let marker = v1::pair_inputs_path(&state, None, call.key);
    fs::create_dir_all(marker.parent().expect("the marker has a folder")).expect("the marker's folder can be made");
    fs::write(&marker, "").expect("the marker can be written");

    let sweep = match super::super::inputs::sent(&mut attempt(&call, &transport)) {
        Ok(Some(sweep)) => sweep,
        Ok(None) => unreachable!("the macOS builder's run sends the sweep, but it sent none"),
        Err(end) => unreachable!("the macOS builder's run sends the sweep, but it ended: {end:?}"),
    };

    assert!(sweep.found.is_empty(), "the sweep names no file");
    assert!(sweep.line.contains("\"layout\":"), "{}", sweep.line);
    assert!(sweep.line.contains("\"files\":{}"), "{}", sweep.line);
}

/// The outputs-pending marker says the PC's outputs may be wrong, whichever builder ran: one a `mac-1` run leaves
/// makes the next run of the worktree on `host` ask for every output that differs (`OutputsFull`).
#[test]
fn an_outputs_pending_marker_a_macos_run_leaves_makes_the_next_host_run_send_full() {
    let folder = crate::test_support::temp_dir().join(format!("gate-client-pending-{}", std::process::id()));
    if folder.exists() {
        fs::remove_dir_all(&folder).expect("a folder an earlier run left can be removed");
    }
    let worktree = folder.join("app");
    fs::create_dir_all(worktree.join("bin")).expect("the worktree can be made");
    fs::write(worktree.join("bin").join("app.dll"), "built").expect("an output can be written");
    let state = folder.join("state");
    let log = folder.join("out.log");
    let root = worktree.to_string_lossy().into_owned();
    let globs = ["**/bin/**".to_owned()];
    let mac = gate_router::Builder {
        alias: "mac-1".to_owned(),
        os: BuilderOs::Macos,
        root: Some("/Users/b/gate-remote".to_owned()),
        slots: 1,
        id: Some("1f0efc62".to_owned()),
        data: None,
    };
    let on_mac = RemoteCall {
        commit_stage: false,
        critical: false,
        builder: &mac,
        root: &root,
        outputs: &globs,
        state_dir: &state,
        interrupt: None,
        ..call(&log)
    };
    let transport = nowhere();
    // The record of the worktree's outputs names the builder each run goes to, so the test's
    // subject stays the marker: a worktree with no record, or one of another builder, sends full on its own.
    let record = gate_state::v1::outputs_from_path(&state, "app-1a2b3c4d");
    fs::create_dir_all(record.parent().expect("the record has a folder")).expect("the state's remote folder can be made");
    let whole_of = |builder: &str| {
        let whole = v1::OutputsFrom {
            id: "0".repeat(32),
            whole: Some(v1::Whole {
                builder: builder.to_owned(),
                folder: "app-1a2b3c4d".to_owned(),
                list: None,
            }),
            mixed: Vec::new(),
        };
        v1::write_outputs_from(&record, &whole).expect("the record can be written");
    };
    whole_of("mac-1");

    let left = outputs::sent(&mut attempt(&on_mac, &transport)).expect("the mac run's manifest is built");
    outputs::marked(&left).expect("the mac run's marker can be written");
    let on_host = RemoteCall {
        commit_stage: false,
        critical: false,
        builder: &crate::test_support::HOST,
        ..on_mac
    };
    // The host is the builder this run goes to, so no switch makes it full: the marker alone does.
    whole_of(&crate::test_support::HOST.alias);
    let next = outputs::sent(&mut attempt(&on_host, &transport)).expect("the host run's manifest is built");

    assert!(!left.full, "the mac run found no marker");
    assert!(next.full, "the host run sees the marker the mac run left");
    fs::remove_dir_all(&folder).expect("the test's folder can be removed");
}

/// A pair run holds its folders before anything else ([`super::Held::hold`]): a sibling made a junction after
/// routing keeps the run here naming it, before any snapshot or call to the builder.
#[test]
fn a_pair_run_holds_its_folders_first_and_a_sibling_made_a_junction_stays_here() {
    let pair = Pair::new("client-junction", &["lib"]);
    let run = pair.run(&pair.root, &["lib"]);
    let moved = pair.folder("lib-moved");
    fs::rename(pair.folder("lib"), &moved).expect("the sibling can be moved");
    junction(&pair.folder("lib"), &moved);
    let log = pair.top.join("out.log");
    let call = pair_call(&run, carried(&run.root, &run.siblings).expect("the run's siblings check"), &log);
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);

    let ended = attempt.phases();

    drop(attempt);
    fs::remove_dir(pair.folder("lib")).expect("the junction can be removed");
    let link = format!("gate: not routed: sibling lib {}", crate::route::SIBLING_LINK);
    assert!(matches!(&ended, Err(End::NotRouted(line)) if *line == link), "{ended:?}");
}

/// A main tree that could not be listed, past the git output cap or holding a path that is not UTF-8, which
/// [`Attempt::tree`] gives as `None`, has no LFS phase: no git call about its pointers and no `lfs` refusal.
#[test]
fn a_main_tree_that_could_not_be_listed_has_no_lfs_phase() {
    let log = crate::test_support::temp_dir().join(format!("gate-client-lfs-unlisted-{}.log", std::process::id()));
    let call = RemoteCall {
        commit_stage: false,
        critical: false,
        interrupt: None,
        ..call(&log)
    };
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);
    let repos = [super::Repo {
        name: "app".to_owned(),
        root: call.root.to_owned(),
        on_builder: r"C:\builder\work\app-1a2b3c4d".to_owned(),
        bare: r"C:\builder\app.git".to_owned(),
    }];

    let sending = attempt.lfs_sending(&repos, &[snapshot()], &[None]);

    assert!(matches!(sending, Ok(ref none) if none.is_empty()), "no LFS phase and no refusal");
    assert!(attempt.lines.is_empty(), "nothing said: {:?}", attempt.lines);
    assert!(!log.exists(), "nothing logged");
}

/// The version `--godot` names is judged and chosen though the main tree could not be listed, which skips every other
/// toolchain check: a builder without it is refused `parity`.
#[test]
fn a_named_godot_is_judged_though_the_main_tree_could_not_be_listed() {
    for (listed, wanted) in [("4.7.2,4.8.0", Some("4.8.0")), ("4.7.2", None)] {
        let log = crate::test_support::temp_dir().join(format!("gate-client-godot-unlisted-{}-{}.log", listed.len(), std::process::id()));
        let call = RemoteCall {
            commit_stage: false,
            critical: false,
            interrupt: None,
            godot: Some("4.8.0"),
            ..call(&log)
        };
        let transport = nowhere();
        let mut attempt = attempt(&call, &transport);
        let prepared = super::Prepared {
            created: Vec::new(),
            new_tree: false,
            boot: None,
            sdks: None,
            sent: vec!["godot".to_owned()],
            tools: vec![("godot".to_owned(), super::Reported::Version(listed.to_owned()))],
            user_tools: Vec::new(),
        };
        let repos = attempt.repos();

        let judged = attempt.parity(&repos, &[snapshot()], &[None], &prepared, false);

        match judged {
            Ok(chosen) => assert_eq!(chosen.godot.as_deref(), wanted, "{listed}"),
            Err(end) => {
                assert!(matches!(end, End::Refused(FallbackReason::Parity)), "{listed}: {end:?}");
                assert_eq!(wanted, None, "{listed}");
            }
        }
        drop(attempt);
        let _ = fs::remove_file(&log);
    }
}

/// A sibling whose worktree lock another run's sync-back holds past the lock wait keeps the run here naming it.
#[test]
fn a_pair_run_whose_sibling_lock_is_held_past_the_wait_stays_here() {
    let pair = Pair::new("client-busy", &["lib"]);
    let run = pair.run(&pair.root, &["lib"]);
    let log = pair.top.join("out.log");
    let call = pair_call(&run, carried(&run.root, &run.siblings).expect("the run's siblings check"), &log);
    let (release, holder) = held_elsewhere(&lock_name(&STATE, &run.siblings[0].root));
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);
    attempt.lock_wait = Duration::ZERO;

    let ended = attempt.hold_run();

    release.send(()).expect("the other run is still there");
    holder.join().expect("the other run ends");
    drop(attempt);
    let busy = "gate: not routed: sibling lib is busy with another routed run";
    assert!(matches!(&ended, Err(End::NotRouted(line)) if line == busy), "{ended:?}");
}

/// The end of the send of the PC's Debug build of a run with `interrupt`, in a pair's folders named for `name`; the
/// lines it said, and whether it left a hash cache. When `behind`, another run holds the worktree past the lock wait
/// and the nothing-back record stands; else the lock is free and no record stands.
fn sent_build_of(name: &str, interrupt: Option<Interrupt>, behind: bool) -> (Result<bool, End>, Vec<String>, bool) {
    let pair = Pair::new(name, &[]);
    let run = pair.run(&pair.root, &[]);
    for file in ["bin/Debug/App.dll", "obj/App.csproj.nuget.g.props", "obj/App.csproj.nuget.g.targets"] {
        let file = pair.folder("app").join(file);
        fs::create_dir_all(file.parent().expect("a file has a folder")).expect("the folder can be made");
        fs::write(&file, "the PC's build").expect("the file can be written");
        // The cache keeps no hash of a file written just before the build is hashed.
        fs::File::options()
            .write(true)
            .open(&file)
            .and_then(|file| file.set_modified(std::time::SystemTime::now() - Duration::from_hours(1)))
            .expect("the last write can be set");
    }
    let log = pair.top.join("out.log");
    let state = pair.top.join("state");
    fs::create_dir_all(state.join("remote")).expect("the state folder can be made");
    if behind {
        let record = v1::NothingBackRecord {
            host: "builder".to_owned(),
            ..v1::NothingBackRecord::default()
        };
        v1::write_nothing_back(&v1::nothing_back_path(&state, "app-1a2b3c4d"), &record).expect("the record can be written");
    }
    let plan = SendPlan {
        words: ["dotnet", "test", "--no-build"].map(str::to_owned).to_vec(),
        bin: "bin/Debug".to_owned(),
        built_here: false,
        project_key: String::new(),
    };
    let mut call = pair_call(&run, Vec::new(), &log);
    call.interrupt = interrupt;
    call.state_dir = &state;
    call.send = Some(&plan);
    call.dropped_no_build = true;
    let held = behind.then(|| held_elsewhere(&lock_name(&STATE, &run.root)));
    let transport = nowhere();
    let mut attempt = Attempt::for_tests(&call, &transport);
    attempt.lock_wait = Duration::ZERO;

    let ended = attempt
        .sent_build(&location(), &mut outputs::Sent::nothing())
        .map(|landed| landed.is_some());

    if let Some((release, holder)) = held {
        release.send(()).expect("the other run is still there");
        holder.join().expect("the other run ends");
    }
    let hashed = v1::sent_build_hashes_path(&state, call.builder.id.as_deref(), call.key).exists();
    (ended, attempt.lines.clone(), hashed)
}

/// The lock is asked for before the veto check, so its reason stands though a nothing-back record does.
#[test]
fn a_send_whose_worktree_is_held_past_the_wait_takes_the_drop_for_that_reason() {
    let (ended, lines, hashed) = sent_build_of("client-send-busy", None, true);

    assert!(matches!(ended, Ok(false)), "the run takes the drop: {ended:?}");
    let why = "gate: remote build not sent: another run held the worktree app for more than 0 s";
    assert!(lines.iter().any(|line| line == why), "{lines:?}");
    assert!(!lines.iter().any(|line| line.contains("outputs are not back")), "{lines:?}");
    assert_eq!(lines.last().map(String::as_str), Some(DROPPED_NO_BUILD_LINE), "{lines:?}");
    assert!(!hashed, "nothing was hashed");
}

/// The same build with the lock free is hashed, so the hash cache tells a send that read it from one that did not.
#[test]
fn a_send_whose_worktree_is_free_hashes_the_build_before_its_diff() {
    let (ended, lines, hashed) = sent_build_of("client-send-free", None, false);

    assert!(matches!(ended, Ok(false)), "the diff call cannot start: {ended:?}");
    assert!(!lines.iter().any(|line| line.contains("another run held")), "{lines:?}");
    assert!(hashed, "the build was hashed: {lines:?}");
}

/// Why the pack of a send of the PC's build of a run with `interrupt` cannot have the worktree another run holds past
/// the lock wait, in a pair's folders named for `name`; `None` when it has it.
fn pack_behind_a_holder(name: &str, interrupt: Option<Interrupt>) -> Option<inputs::Unsent> {
    let pair = Pair::new(name, &[]);
    let run = pair.run(&pair.root, &[]);
    let log = pair.top.join("out.log");
    let mut call = pair_call(&run, Vec::new(), &log);
    call.interrupt = interrupt;
    let (release, holder) = held_elsewhere(&lock_name(&STATE, &run.root));
    let transport = nowhere();
    let mut attempt = Attempt::for_tests(&call, &transport);
    attempt.lock_wait = Duration::ZERO;

    let unsent = inputs::pack_locks(&mut attempt, inputs::Kind::Build("bin/Debug")).err();

    release.send(()).expect("the other run is still there");
    holder.join().expect("the other run ends");
    unsent
}

#[test]
fn a_pack_whose_worktree_is_held_past_the_wait_is_refused_for_that_reason() {
    let unsent = pack_behind_a_holder("client-pack-busy", None);

    let why = "another run held the worktree app for more than 0 s";
    assert!(matches!(&unsent, Some(inputs::Unsent::Refused(said)) if said == why), "{unsent:?}");
}

#[test]
fn a_ctrl_c_while_a_pack_waits_for_the_worktree_ends_the_send_interrupted() {
    let unsent = pack_behind_a_holder("client-pack-busy-interrupt", Some(raised()));

    assert!(matches!(unsent, Some(inputs::Unsent::Ended(End::Interrupted))), "{unsent:?}");
}

#[test]
fn a_ctrl_c_while_a_send_waits_for_the_worktree_ends_the_run_interrupted() {
    let (ended, lines, hashed) = sent_build_of("client-send-busy-interrupt", Some(raised()), true);

    assert!(matches!(ended, Err(End::Interrupted)), "{ended:?}");
    assert!(!lines.iter().any(|line| line == DROPPED_NO_BUILD_LINE), "no drop is taken: {lines:?}");
    assert!(!hashed, "nothing was hashed");
}

/// Runs git in `folder` with `args`, which must pass; its standard output, trimmed.
#[expect(clippy::disallowed_methods, reason = "a test's git takes no spawn lock")]
fn git_at(folder: &Path, args: &[&str]) -> String {
    let ran = std::process::Command::new("git")
        .arg("-C")
        .arg(folder)
        .args([
            "-c",
            "user.name=gate",
            "-c",
            "user.email=gate@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("git starts");
    assert!(ran.status.success(), "git {args:?} in {}: {ran:?}", folder.display());
    String::from_utf8_lossy(&ran.stdout).trim().to_owned()
}

/// Makes the root `app` of `pair` and each of its siblings `names` a repository of its own.
fn repositories(pair: &Pair, names: &[&str]) {
    for name in names.iter().chain(&["app"]) {
        git_at(&pair.folder(name), &["init", "--quiet"]);
    }
}

/// Makes each of `names` beside the root of `pair` a linked worktree of the repository `lib-main` under its top
/// folder, made first with one commit; the repository's folder.
fn linked_worktrees(pair: &Pair, names: &[&str]) -> PathBuf {
    let main = pair.top.join("lib-main");
    fs::create_dir_all(&main).expect("the linked worktrees' repository can be made");
    git_at(&main, &["init", "--quiet"]);
    git_at(&main, &["commit", "--quiet", "--allow-empty", "-m", "base"]);
    for name in names {
        fs::remove_dir_all(pair.folder(name)).expect("the plain folder can be removed");
        git_at(&main, &["worktree", "add", "--quiet", "--detach", &pair.folder(name).to_string_lossy()]);
    }
    main
}

/// The end of the phases of the pair run of `pair` carrying the siblings `names`, every call to the builder made
/// through [`nowhere`], with the tamper seam's change `tamper`.
fn pair_phases(pair: &Pair, names: &[&str], tamper: Option<&str>) -> Result<End, End> {
    let run = pair.run(&pair.root, names);
    let log = pair.top.join("out.log");
    let call = pair_call(&run, carried(&run.root, &run.siblings).expect("the run's siblings check"), &log);
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);
    attempt.tamper = tamper;
    attempt.phases()
}

/// A pair changed between routing and its hold (`--test-remote-tamper before-hold:…`) stays here naming the folder
/// before any snapshot or call to the builder: a sibling whose on-disk name differs in case, a sibling replaced by a
/// new folder, whose id is another, and the worktree root replaced so.
#[test]
fn a_pair_changed_between_routing_and_its_hold_stays_here_naming_the_folder() {
    for (tamper, line) in [
        ("before-hold:case", "gate: not routed: sibling lib differs in case from its declared name"),
        (
            "before-hold:replace",
            "gate: not routed: sibling lib is not the folder the route was decided for",
        ),
        (
            "before-hold:replace-root",
            "gate: not routed: app is not the folder the route was decided for",
        ),
    ] {
        let pair = Pair::new(&format!("client-{}", tamper.replace(':', "-")), &["lib"]);

        let ended = pair_phases(&pair, &["lib"], Some(tamper));

        assert!(matches!(&ended, Err(End::NotRouted(said)) if said == line), "{tamper}: {ended:?}");
    }
}

/// A single-repository run whose root was replaced by a new folder between routing and its hold stays here naming
/// it, as a pair's root does: the folder's id is read against the route's before the root's lock is taken.
#[test]
fn a_root_replaced_between_routing_and_its_lock_is_refused_at_the_lock() {
    let pair = Pair::new("client-root-replaced", &[]);
    let run = pair.run(&pair.root, &[]);
    let log = pair.top.join("out.log");
    let call = pair_call(&run, Vec::new(), &log);
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);
    attempt.tamper = Some("before-hold:replace-root");

    let ended = attempt.phases();

    drop(attempt);
    let refused = "gate: not routed: app is not the folder the route was decided for";
    assert!(matches!(&ended, Err(End::NotRouted(line)) if line == refused), "{ended:?}");
}

/// A single-repository run whose root's lock another run's sync-back holds past the lock wait stays here with the
/// main repository's busy line, which names it by its folder name alone.
#[test]
fn a_run_whose_root_lock_is_held_past_the_wait_stays_here() {
    let pair = Pair::new("client-root-busy", &[]);
    let run = pair.run(&pair.root, &[]);
    let log = pair.top.join("out.log");
    let call = pair_call(&run, Vec::new(), &log);
    let (release, holder) = held_elsewhere(&lock_name(&STATE, &run.root));
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);
    attempt.lock_wait = Duration::ZERO;

    let ended = attempt.hold_run();

    release.send(()).expect("the other run is still there");
    holder.join().expect("the other run ends");
    drop(attempt);
    let busy = "gate: not routed: app is busy with another routed run";
    assert!(matches!(&ended, Err(End::NotRouted(line)) if line == busy), "{ended:?}");
}

/// The locks a run took for its snapshot are another run's to take once let go, while the root stays open, so it
/// cannot be renamed, until the run lets its folders go too.
#[test]
fn a_run_that_let_its_locks_go_keeps_its_root_open_until_its_release() {
    let pair = Pair::new("client-locks-let-go", &[]);
    let run = pair.run(&pair.root, &[]);
    let log = pair.top.join("out.log");
    let mut call = pair_call(&run, Vec::new(), &log);
    call.interrupt = None;
    let lock = lock_name(&STATE, &run.root);
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);
    attempt.hold_run().expect("the run's root is held");

    attempt.let_locks_go();

    let (release, holder) = held_elsewhere(&lock);
    release.send(()).expect("the other run is still there");
    holder.join().expect("the other run ends");
    let (root, elsewhere) = (pair.folder("app"), pair.folder("app-renamed"));
    assert!(fs::rename(&root, &elsewhere).is_err(), "the open root cannot be renamed");
    attempt.release_run().expect("the root is where it was");
    fs::rename(&root, &elsewhere).expect("the root can be renamed once the run let it go");
}

/// A sibling whose git config names another work tree is not the top folder of its repository as git finds it, so
/// the run stays here naming the folder git names, before any call to the builder.
#[test]
fn a_sibling_whose_config_names_another_work_tree_stays_here() {
    let pair = Pair::new("client-core-worktree", &["lib"]);
    repositories(&pair, &["lib"]);
    let canary = pair.folder("lib-canary");
    fs::create_dir_all(&canary).expect("the canary folder can be made");
    git_at(&pair.folder("lib"), &["config", "core.worktree", &canary.to_string_lossy()]);

    let ended = pair_phases(&pair, &["lib"], None);

    let start = "gate: not routed: sibling lib is not the top folder of its git repository: git names ";
    assert!(
        matches!(&ended, Err(End::NotRouted(line)) if line.starts_with(start) && line.ends_with("/lib-canary")),
        "{ended:?}"
    );
}

/// Two siblings the box would lay out in one folder, `x.y` and `x-y`, keep the run here before any call to the
/// builder, the sibling the box refuses named; of `b`, `a.b` and `a-b`, the one named is `a-b`, not `b`, whose name
/// the refusal's line also holds.
#[test]
fn a_pair_the_box_cannot_lay_out_stays_here_naming_the_sibling() {
    for (test, names, named) in [
        ("client-layout", &["x.y", "x-y"][..], "x-y"),
        ("client-layout-longest", &["b", "a.b", "a-b"][..], "a-b"),
    ] {
        let pair = Pair::new(test, names);
        repositories(&pair, names);

        let ended = pair_phases(&pair, names, None);

        let start = format!("gate: not routed: sibling {named} cannot be laid out on the builder: ");
        assert!(
            matches!(&ended, Err(End::NotRouted(line)) if line.starts_with(&start)),
            "{names:?}: {ended:?}"
        );
    }
}

/// The attempt of a pair run of `call` through [`nowhere`], its folders held and its repositories' order read.
fn held_pair<'c, 'a>(call: &'c RemoteCall<'a>, transport: &'c Local) -> (Attempt<'c, 'a>, Vec<super::Repo>) {
    let mut attempt = attempt(call, transport);
    attempt.hold_run().expect("the pair is held");
    let repos = attempt.repos();
    (attempt, repos)
}

/// Makes the held sibling `lib` of `attempt` seem to have moved ([`super::Held::misplace`]).
fn misplaced(attempt: &mut Attempt<'_, '_>, pair: &Pair) {
    let held = attempt.held_run.as_mut().and_then(|run| run.held.as_mut()).expect("the pair is held");
    let elsewhere = gate_router::sibling_root(&pair.root, "elsewhere");
    assert!(held.misplace("sibling lib", &elsewhere), "the sibling is held");
}

/// The pair's folders are read again after each snapshot: a sibling whose path stops leading to its held folder
/// once the main repository's snapshot is taken keeps the run here naming it.
#[test]
fn a_sibling_that_moves_while_the_snapshots_are_taken_stays_here() {
    let pair = Pair::new("client-moved-snapshot", &["lib"]);
    repositories(&pair, &["lib"]);
    let run = pair.run(&pair.root, &["lib"]);
    let log = pair.top.join("out.log");
    let call = pair_call(&run, carried(&run.root, &run.siblings).expect("the run's siblings check"), &log);
    let transport = nowhere();
    let (mut attempt, repos) = held_pair(&call, &transport);
    misplaced(&mut attempt, &pair);

    let ended = attempt.snapshots(&repos).map(|_| ());

    drop(attempt);
    let moved = "gate: not routed: sibling lib moved while it was held".to_owned();
    assert_eq!(ended.map_err(|end| format!("{end:?}")), Err(format!("{:?}", End::NotRouted(moved))));
}

/// The pair's folders are read again as they are let go, before the run call: a sibling whose path stops leading
/// to its held folder after the snapshots keeps the run here naming it.
#[test]
fn a_sibling_that_moves_before_the_pair_is_let_go_stays_here() {
    let pair = Pair::new("client-moved-release", &["lib"]);
    repositories(&pair, &["lib"]);
    let run = pair.run(&pair.root, &["lib"]);
    let log = pair.top.join("out.log");
    let call = pair_call(&run, carried(&run.root, &run.siblings).expect("the run's siblings check"), &log);
    let transport = nowhere();
    let (mut attempt, repos) = held_pair(&call, &transport);
    attempt.snapshots(&repos).expect("the snapshots are taken");
    misplaced(&mut attempt, &pair);

    let ended = attempt.release_run();

    drop(attempt);
    let moved = "gate: not routed: sibling lib moved while it was held".to_owned();
    assert_eq!(ended.map_err(|end| format!("{end:?}")), Err(format!("{:?}", End::NotRouted(moved))));
}

/// A sibling that is a linked worktree is snapshotted, and its git folder, outside the pair's parent, is held
/// while the pair is: the system refuses its rename (a sharing violation, OS error 32).
#[test]
fn a_linked_worktree_sibling_is_snapshotted_and_its_git_folder_held() {
    let pair = Pair::new("client-linked", &["lib"]);
    repositories(&pair, &[]);
    let main = linked_worktrees(&pair, &["lib"]);
    let run = pair.run(&pair.root, &["lib"]);
    let log = pair.top.join("out.log");
    let call = pair_call(&run, carried(&run.root, &run.siblings).expect("the run's siblings check"), &log);
    let transport = nowhere();
    let (mut attempt, repos) = held_pair(&call, &transport);

    let taken = attempt.snapshots(&repos).map(|snapshots| snapshots.len());
    let git_dir = main.join(".git").join("worktrees").join("lib");
    let renamed = fs::rename(&git_dir, main.join(".git").join("worktrees").join("lib-away"));

    drop(attempt);
    assert_eq!(taken.map_err(|end| format!("{end:?}")), Ok(2), "both repositories are snapshotted");
    assert_eq!(renamed.map_err(|error| error.raw_os_error()), Err(Some(32)), "the git folder is held");
}

/// Two siblings that are linked worktrees of one repository share its common folder and its refs, so the run stays
/// here naming the second. Git prints a common folder by its final path, letter case and links resolved, so the
/// folder's id is what tells two of them apart.
#[test]
fn two_siblings_sharing_one_common_folder_stay_here() {
    let pair = Pair::new("client-shared-common", &["b", "c"]);
    repositories(&pair, &[]);
    linked_worktrees(&pair, &["b", "c"]);

    let ended = pair_phases(&pair, &["b", "c"], None);

    let line = "gate: not routed: sibling c shares its git repository with b";
    assert!(matches!(&ended, Err(End::NotRouted(said)) if said == line), "{ended:?}");
}

/// A pair repository's own config cannot turn its push into a protocol helper: with `protocol.ext.allow=always`
/// and a `pushInsteadOf` that makes the push's URL an `ext::` command writing a marker file, the push fails and the
/// command never runs.
#[test]
fn a_pair_repository_s_config_cannot_turn_its_push_into_a_protocol_helper() {
    let pair = Pair::new("client-push-helper", &["lib"]);
    repositories(&pair, &["lib"]);
    let app = pair.folder("app");
    let marker = pair.top.join("helper-ran");
    git_at(&app, &["config", "protocol.ext.allow", "always"]);
    let helper = format!("url.ext::touch {} .pushInsteadOf", marker.to_string_lossy().replace('\\', "/"));
    let run = pair.run(&pair.root, &["lib"]);
    let log = pair.top.join("out.log");
    let call = pair_call(&run, carried(&run.root, &run.siblings).expect("the run's siblings check"), &log);
    let transport = nowhere();
    let target = transport
        .push_target(&transport.profile(call.builder), call.repo)
        .expect("the main repository has a push target");
    git_at(&app, &["config", &helper, &target.url]);
    let (mut attempt, repos) = held_pair(&call, &transport);
    let snapshots = attempt.snapshots(&repos).expect("the snapshots are taken");

    let ended = attempt.pushes(&repos, &snapshots, &[]);

    drop(attempt);
    assert!(matches!(ended, Err(End::PushFailed { promisor: false })), "{ended:?}");
    assert!(!marker.exists(), "the protocol helper ran");
}

/// While a pair is held, a root spelled other than the one its git location was recorded under at its check has no
/// location to give git, so a git call about it fails before git starts rather than run with the ceiling alone.
#[test]
fn a_root_spelled_other_than_at_its_check_fails_while_the_pair_is_held() {
    let pair = Pair::new("client-unrecorded", &["lib"]);
    repositories(&pair, &["lib"]);
    let run = pair.run(&pair.root, &["lib"]);
    let log = pair.top.join("out.log");
    let call = pair_call(&run, carried(&run.root, &run.siblings).expect("the run's siblings check"), &log);
    let transport = nowhere();
    let (mut attempt, repos) = held_pair(&call, &transport);
    attempt.snapshots(&repos).expect("the snapshots are taken");
    let spelled = PathBuf::from(run.root.to_uppercase());
    let git = Git::find(&spelled).expect("git is found");

    let listed = attempt.git_bytes_in(&spelled, &git, &["ls-files"]);

    drop(attempt);
    let line = format!("the git location of {} was not recorded at its check", spelled.display());
    assert!(matches!(&listed, Err(GitError::Failed(why)) if *why == line), "{listed:?}");
}

#[test]
fn a_routed_hint_said_before_a_failed_wait_is_not_said_again() {
    let log = Path::new(r"C:\gate-client-tests-no-such-folder\out.log");
    let call = call(log);
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);
    let line = "gate: still running after 3 s, 3x its usual p90 of 1 s".to_owned();
    let watching = Watching {
        ended: Err(End::Failed("cannot wait for ssh".to_owned())),
        hinted: Some(Ok(line.clone())),
    };

    let ended = attempt.watched_out(watching);

    assert!(matches!(ended, Err(End::Failed(_))), "the failed watch stays the call's end");
    assert!(attempt.hang_said, "the hint said before the failure counts as said");
    assert_eq!(attempt.lines, [line], "the attempt's lines keep the hint said");
}
