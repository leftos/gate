//! `gate csharp format`: nothing to do without files, the verb it needs, and a real run's restore, clean check, index
//! check, format and verify through stand-in programs.

use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::process::{Child, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use gate_win32::StoppableProcess;

use crate::support::{Case, FAKE_TOOL, HANG_GUARD, Orphans, USAGE, finish, shown, wait_for_file};

#[test]
fn a_format_of_no_files_says_nothing_and_ends_zero() {
    let case = Case::new("a_format_of_no_files_says_nothing_and_ends_zero");
    let outcome = case.run(&["csharp", "format"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
}

#[test]
fn a_bad_verb_is_a_usage_error() {
    let case = Case::new("a_bad_verb_is_a_usage_error");
    let outcome = case.run(&["csharp", "fix"]);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "nothing is formatted");
    assert_eq!(outcome.stderr, format!("gate: csharp takes the verb format, not fix\n{USAGE}"));
}

#[test]
fn a_real_run_restores_checks_the_index_formats_and_verifies_in_order() {
    let case = Case::new("a_real_run_restores_checks_the_index_formats_and_verifies_in_order");
    let clean_fails = "@if \"%3\"==\"--verify-no-changes\" if \"%7\"==\"--exclude-diagnostics\" exit /b 2";
    let path = stand_ins(&case, &[("dotnet", &[clean_fails]), ("git", &[])]);
    let folder = case.folder();
    fs::write(folder.join("a.csproj"), "").expect("the project can be written");
    fs::write(folder.join("a.cs"), "").expect("the file can be written");

    let mut command = case.gate(&["csharp", "format", "a.cs"]);
    command.env("PATH", path);
    let outcome = finish(command);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let log = fs::read_to_string(folder.join("calls.log")).expect("the stand-ins wrote their calls");
    let calls: Vec<&str> = log.lines().map(str::trim_end).collect();
    assert_eq!(calls.len(), 6, "{calls:?}");
    assert!(calls[0].starts_with("dotnet restore ") && calls[0].ends_with("a.csproj"), "{calls:?}");
    assert_eq!(
        calls[1],
        "dotnet format style --verify-no-changes --severity info --no-restore --exclude-diagnostics IDE0130 --include a.cs"
    );
    assert_eq!(calls[2], "git ls-files --error-unmatch -- a.cs");
    assert_eq!(calls[3], "git diff --quiet -- a.cs");
    assert_eq!(
        calls[4],
        "dotnet format style --severity info --no-restore --exclude-diagnostics IDE0059 IDE0060 IDE0130 --include a.cs"
    );
    assert_eq!(
        calls[5],
        "dotnet format style --verify-no-changes --severity info --no-restore --diagnostics IDE0059 IDE0060 --include a.cs"
    );
}

#[test]
fn a_real_run_stages_the_file_its_format_pass_changed() {
    let case = Case::new("a_real_run_stages_the_file_its_format_pass_changed");
    let clean_check = "@if \"%3\"==\"--verify-no-changes\" if \"%7\"==\"--exclude-diagnostics\" if not exist \"%~dp0formatted\" exit /b 2";
    let marker = "@if \"%2\"==\"style\" if \"%3\"==\"--severity\" if not exist \"%~dp0formatted\" (echo changed>a.cs& echo.>\"%~dp0formatted\")";
    let path = stand_ins(&case, &[("dotnet", &[clean_check, marker]), ("git", &[])]);
    let folder = case.folder();
    fs::write(folder.join("a.csproj"), "").expect("the project can be written");
    fs::write(folder.join("a.cs"), "").expect("the file can be written");

    let mut command = case.gate(&["csharp", "format", "a.cs"]);
    command.env("PATH", path);
    let outcome = finish(command);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let log = fs::read_to_string(folder.join("calls.log")).expect("the stand-ins wrote their calls");
    let calls: Vec<&str> = log.lines().map(str::trim_end).collect();
    let clean = "dotnet format style --verify-no-changes --severity info --no-restore --exclude-diagnostics IDE0130 --include a.cs";
    let format = "dotnet format style --severity info --no-restore --exclude-diagnostics IDE0059 IDE0060 IDE0130 --include a.cs";
    assert_eq!(calls.len(), 7, "{calls:?}");
    assert!(calls[0].starts_with("dotnet restore ") && calls[0].ends_with("a.csproj"), "{calls:?}");
    assert_eq!(calls[1], clean);
    assert_eq!(calls[2], "git ls-files --error-unmatch -- a.cs");
    assert_eq!(calls[3], "git diff --quiet -- a.cs");
    assert_eq!(calls[4], format);
    assert_eq!(calls[5], clean);
    assert_eq!(calls[6], "git add -- a.cs");
    let written = fs::read_to_string(folder.join("a.cs")).expect("the file can be read");
    assert_eq!(written.trim(), "changed", "{written:?}");
}

#[test]
fn a_clean_check_that_exits_0_with_a_message_still_runs_the_pass() {
    let case = Case::new("a_clean_check_that_exits_0_with_a_message_still_runs_the_pass");
    let prints = "@if \"%3\"==\"--verify-no-changes\" if \"%7\"==\"--exclude-diagnostics\" echo Could not format a.cs";
    let fails = "@if \"%2\"==\"style\" if \"%3\"==\"--severity\" exit /b 1";
    let path = stand_ins(&case, &[("dotnet", &[prints, fails]), ("git", &[])]);
    let folder = case.folder();
    fs::write(folder.join("a.csproj"), "").expect("the project can be written");
    fs::write(folder.join("a.cs"), "").expect("the file can be written");

    let mut command = case.gate(&["csharp", "format", "a.cs"]);
    command.env("PATH", path);
    let outcome = finish(command);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert!(
        outcome.stderr.contains("gate: csharp format: dotnet format failed (status 1)"),
        "{outcome:?}"
    );
}

/// The exit code of `gate` once it ended; `None` when it still ran at the hang guard and was killed.
fn ended_within_the_guard(gate: &mut Child) -> Option<i32> {
    let deadline = Instant::now() + HANG_GUARD;
    while Instant::now() < deadline {
        if let Some(status) = gate.try_wait().expect("the gate's status can be read") {
            return status.code();
        }
        thread::sleep(Duration::from_millis(20));
    }
    gate.kill().expect("a stuck gate can be killed");
    gate.wait().expect("a killed gate can be waited for");
    None
}

#[test]
fn a_clean_check_whose_child_outlives_it_does_not_wait_for_it() {
    let case = Case::new("a_clean_check_whose_child_outlives_it_does_not_wait_for_it");
    let folder = case.folder();
    let pid_file = folder.join("outliver.pid");
    let go = folder.join("outliver.go");
    let launch = format!(
        "@if \"%3\"==\"--verify-no-changes\" if \"%7\"==\"--exclude-diagnostics\" start \"\" /B \"{}\" pid-to \"{}\" wait \"{}\"",
        shown(Path::new(FAKE_TOOL)),
        shown(&pid_file),
        shown(&go),
    );
    let clean_exit = "@if \"%3\"==\"--verify-no-changes\" if \"%7\"==\"--exclude-diagnostics\" exit /b 0";
    let path = stand_ins(&case, &[("dotnet", &[&launch, clean_exit]), ("git", &[])]);
    fs::write(folder.join("a.csproj"), "").expect("the project can be written");
    fs::create_dir_all(folder.join("obj")).expect("the obj folder can be made");
    fs::write(folder.join("obj").join("project.assets.json"), "").expect("the assets can be written");
    fs::write(folder.join("a.cs"), "").expect("the file can be written");

    // No stream of the gate's is a pipe of the suite's: the child left behind would inherit it and hold the suite too.
    let mut gate = case
        .gate(&["csharp", "format", "a.cs"])
        .env("PATH", path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("the gate starts");
    let status = ended_within_the_guard(&mut gate);

    wait_for_file(&pid_file);
    let pid: u32 = fs::read_to_string(&pid_file)
        .expect("the child's pid file can be read")
        .trim()
        .parse()
        .expect("the pid file holds a pid");
    let child = StoppableProcess::open(pid)
        .expect("the child opens")
        .expect("the child still runs after the gate exits");
    let orphans = Orphans(vec![child]);
    let child = &orphans.0[0];
    let running = matches!(child.wait(Duration::ZERO), Ok(false));
    fs::write(&go, "").expect("the go file can be written");
    let ended = matches!(child.wait(HANG_GUARD), Ok(true));

    assert_eq!(status, Some(0), "the gate ends clean without waiting for the child");
    assert!(running, "the child {pid} still runs after the gate exits");
    assert!(ended, "the child {pid} ends once the case lets it go");
}

#[test]
fn a_stand_in_that_fails_ends_the_run_with_its_status() {
    let case = Case::new("a_stand_in_that_fails_ends_the_run_with_its_status");
    let path = stand_ins(&case, &[("dotnet", &["@exit /b 4"]), ("git", &[])]);
    let folder = case.folder();
    fs::write(folder.join("a.csproj"), "").expect("the project can be written");
    fs::write(folder.join("a.cs"), "").expect("the file can be written");

    let mut command = case.gate(&["csharp", "format", "a.cs"]);
    command.env("PATH", path);
    let outcome = finish(command);

    assert_eq!(outcome.code, Some(4), "{outcome:?}");
    let log = fs::read_to_string(folder.join("calls.log")).expect("the stand-ins wrote their calls");
    let calls: Vec<&str> = log.lines().map(str::trim_end).collect();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(calls[0].starts_with("dotnet restore "), "{calls:?}");
    assert!(outcome.stderr.contains("failed (status 4)"), "{outcome:?}");
}

#[test]
fn a_missing_program_says_it_cannot_start() {
    let case = Case::new("a_missing_program_says_it_cannot_start");
    let path = stand_ins(&case, &[("git", &[])]);
    let folder = case.folder();
    fs::write(folder.join("a.cs"), "").expect("the file can be written");

    let mut command = case.gate(&["csharp", "format", "a.cs"]);
    command.env("PATH", path);
    let outcome = finish(command);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert!(outcome.stderr.contains("gate: csharp format: cannot start dotnet: "), "{outcome:?}");
    assert!(!folder.join("calls.log").exists(), "no git stand-in ran before the missing dotnet");
}

#[test]
fn the_index_checks_print_nothing_of_their_own() {
    let case = Case::new("the_index_checks_print_nothing_of_their_own");
    let clean_fails = "@if \"%3\"==\"--verify-no-changes\" if \"%7\"==\"--exclude-diagnostics\" exit /b 2";
    let path = stand_ins(
        &case,
        &[("dotnet", &[clean_fails]), ("git", &["@echo noisy-out", "@echo noisy-err 1>&2"])],
    );
    let folder = case.folder();
    fs::write(folder.join("a.csproj"), "").expect("the project can be written");
    fs::write(folder.join("a.cs"), "").expect("the file can be written");

    let mut command = case.gate(&["csharp", "format", "a.cs"]);
    command.env("PATH", path);
    let outcome = finish(command);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stdout.contains("noisy"), "{outcome:?}");
    assert!(!outcome.stderr.contains("noisy"), "{outcome:?}");
    let log = fs::read_to_string(folder.join("calls.log")).expect("the stand-ins wrote their calls");
    assert!(log.contains("git ls-files --error-unmatch -- a.cs"), "the index check ran: {log:?}");
    assert!(log.contains("git diff --quiet -- a.cs"), "the index check ran: {log:?}");
}

/// A checkout at `root`, its `.git` a folder as in a main checkout or a file as in a linked worktree, holding each of
/// `files`.
fn checkout(root: &Path, linked: bool, files: &[&str]) {
    let git = root.join(".git");
    fs::create_dir_all(root.join("app")).expect("the checkout's folders can be made");
    if linked {
        fs::write(git, "gitdir: elsewhere").expect("the linked worktree's .git file can be written");
    } else {
        fs::create_dir_all(git).expect("the checkout's .git folder can be made");
    }
    for file in files {
        fs::write(root.join(file), "").expect("the checkout's file can be written");
    }
}

/// A stand-in line that appends the folder the stand-in runs in to the case's `cwd.log`.
fn logs_its_folder(case: &Case) -> String {
    format!("@echo %CD%>>\"{}\"", shown(&case.folder().join("cwd.log")))
}

/// The lines of the case's `name` log.
fn logged(case: &Case, name: &str) -> Vec<String> {
    let log = fs::read_to_string(case.folder().join(name)).expect("the stand-ins wrote their log");
    log.lines().map(|line| line.trim_end().to_owned()).collect()
}

/// Asserts that every one of `folders` names the folder `expected`, letter case aside.
fn assert_ran_in(folders: &[String], expected: &Path) {
    let expected = shown(expected);
    assert!(
        folders.iter().all(|folder| folder.eq_ignore_ascii_case(&expected)),
        "{folders:?} are not all {expected}"
    );
}

const CLEAN_CHECK: &str = "dotnet format style --verify-no-changes --severity info --no-restore --exclude-diagnostics IDE0130 --include";

#[test]
fn an_absolute_word_of_the_checkout_is_handed_on_relative() {
    let case = Case::new("an_absolute_word_of_the_checkout_is_handed_on_relative");
    let main = case.folder().join("main");
    checkout(&main, false, &["app/a.cs"]);
    let path = stand_ins(&case, &[("dotnet", &[]), ("git", &[])]);

    let mut command = case.gate(&["csharp", "format", &shown(&main.join("app").join("a.cs"))]);
    command.env("PATH", path).current_dir(&main);
    let outcome = finish(command);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(logged(&case, "calls.log"), [format!("{CLEAN_CHECK} app/a.cs")]);
    assert!(
        outcome
            .stderr
            .ends_with("gate: csharp format: 1 file(s) went through dotnet format style, which does not run CSharpier\n"),
        "{outcome:?}"
    );
    assert!(!outcome.stderr.contains("gate: csharp format: in "), "{outcome:?}");
}

#[test]
fn a_file_of_another_worktree_is_formatted_and_staged_in_that_worktree() {
    let case = Case::new("a_file_of_another_worktree_is_formatted_and_staged_in_that_worktree");
    let main = case.folder().join("main");
    let worktree = case.folder().join("wt");
    checkout(&main, false, &[]);
    checkout(&worktree, true, &["app/a.cs"]);
    let folder = logs_its_folder(&case);
    let clean_fails = "@if \"%3\"==\"--verify-no-changes\" if \"%7\"==\"--exclude-diagnostics\" if not exist \"%~dp0formatted\" exit /b 2";
    let changes =
        "@if \"%2\"==\"style\" if \"%3\"==\"--severity\" if not exist \"%~dp0formatted\" (echo changed>app\\a.cs& echo.>\"%~dp0formatted\")";
    let path = stand_ins(&case, &[("dotnet", &[&folder, clean_fails, changes]), ("git", &[&folder])]);

    let mut command = case.gate(&["csharp", "format", &shown(&worktree.join("app").join("a.cs"))]);
    command.env("PATH", path).current_dir(&main);
    let outcome = finish(command);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let calls = logged(&case, "calls.log");
    assert!(calls.iter().any(|call| call == "git add -- app/a.cs"), "{calls:?}");
    assert_ran_in(&logged(&case, "cwd.log"), &worktree);
    let written = fs::read_to_string(worktree.join("app").join("a.cs")).expect("the file can be read");
    assert_eq!(written.trim(), "changed", "{written:?}");
    assert!(
        outcome.stderr.contains(&format!("gate: csharp format: in {}\n", shown(&worktree))),
        "{outcome:?}"
    );
}

#[test]
fn a_missing_file_stops_the_run_before_any_program_starts() {
    let case = Case::new("a_missing_file_stops_the_run_before_any_program_starts");
    let main = case.folder().join("main");
    checkout(&main, false, &["app/a.cs"]);
    let path = stand_ins(&case, &[("dotnet", &[]), ("git", &[])]);

    let mut command = case.gate(&["csharp", "format", "app/a.cs", "app/gone.cs", "app/lost.cs"]);
    command.env("PATH", path).current_dir(&main);
    let outcome = finish(command);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(
        outcome.stderr,
        "gate: csharp format: no such file: app/gone.cs\ngate: csharp format: no such file: app/lost.cs\n"
    );
    assert!(!case.folder().join("calls.log").exists(), "no program started");
}

#[test]
fn each_checkouts_files_run_in_that_checkout_in_the_order_first_given() {
    let case = Case::new("each_checkouts_files_run_in_that_checkout_in_the_order_first_given");
    let main = case.folder().join("main");
    let worktree = case.folder().join("wt");
    checkout(&main, false, &["app/a.cs", "app/c.cs"]);
    checkout(&worktree, true, &["app/b.cs", "app/d.cs"]);
    let folder = logs_its_folder(&case);
    let path = stand_ins(&case, &[("dotnet", &[&folder]), ("git", &[])]);
    let (second, fourth) = (shown(&worktree.join("app").join("b.cs")), shown(&worktree.join("app").join("d.cs")));

    let mut command = case.gate(&["csharp", "format", "app/a.cs", &second, "app/c.cs", &fourth]);
    command.env("PATH", path).current_dir(&main);
    let outcome = finish(command);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        logged(&case, "calls.log"),
        [format!("{CLEAN_CHECK} app/a.cs app/c.cs"), format!("{CLEAN_CHECK} app/b.cs app/d.cs")]
    );
    let folders = logged(&case, "cwd.log");
    assert_eq!(folders.len(), 2, "{folders:?}");
    assert_ran_in(&folders[..1], &main);
    assert_ran_in(&folders[1..], &worktree);
    assert!(
        outcome
            .stderr
            .ends_with("gate: csharp format: 4 file(s) went through dotnet format style, which does not run CSharpier\n"),
        "{outcome:?}"
    );
}

#[test]
fn a_workspace_that_fails_stops_the_next_one() {
    let case = Case::new("a_workspace_that_fails_stops_the_next_one");
    let main = case.folder().join("main");
    let worktree = case.folder().join("wt");
    checkout(&main, false, &["app/a.cs"]);
    checkout(&worktree, true, &["app/b.cs"]);
    let path = stand_ins(&case, &[("dotnet", &["@exit /b 4"]), ("git", &[])]);

    let mut command = case.gate(&["csharp", "format", "app/a.cs", &shown(&worktree.join("app").join("b.cs"))]);
    command.env("PATH", path).current_dir(&main);
    let outcome = finish(command);

    assert_eq!(outcome.code, Some(4), "{outcome:?}");
    let calls = logged(&case, "calls.log");
    assert!(calls.iter().all(|call| call.ends_with("app/a.cs")), "{calls:?}");
    assert!(!outcome.stderr.contains("went through"), "{outcome:?}");
}

#[test]
fn a_worktree_with_no_solution_is_formatted_from_its_root_with_the_project_named() {
    let case = Case::new("a_worktree_with_no_solution_is_formatted_from_its_root_with_the_project_named");
    let main = case.folder().join("main");
    let worktree = case.folder().join("wt");
    checkout(&main, false, &[]);
    checkout(&worktree, true, &["app/a.cs", "app/App.csproj"]);
    fs::create_dir_all(worktree.join("lib")).expect("the second project's folder can be made");
    fs::write(worktree.join("lib").join("Lib.csproj"), "").expect("the second project can be written");
    fs::write(worktree.join("lib").join("b.cs"), "").expect("the second file can be written");
    let folder = logs_its_folder(&case);
    let clean_fails = "@if \"%4\"==\"--verify-no-changes\" if \"%8\"==\"--exclude-diagnostics\" exit /b 2";
    let path = stand_ins(&case, &[("dotnet", &[clean_fails]), ("git", &[&folder])]);
    let (first, second) = (shown(&worktree.join("app").join("a.cs")), shown(&worktree.join("lib").join("b.cs")));

    let mut command = case.gate(&["csharp", "format", &first, &second]);
    command.env("PATH", path).current_dir(&main);
    let outcome = finish(command);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let calls = logged(&case, "calls.log");
    for (project, file) in [("app/App.csproj", "app/a.cs"), ("lib/Lib.csproj", "lib/b.cs")] {
        let clean =
            format!("dotnet format style {project} --verify-no-changes --severity info --no-restore --exclude-diagnostics IDE0130 --include {file}");
        assert!(calls.contains(&clean), "{calls:?}");
    }
    assert_ran_in(&logged(&case, "cwd.log"), &worktree);
    assert_eq!(outcome.stderr.matches("gate: csharp format: in ").count(), 1, "{outcome:?}");
    assert!(outcome.stderr.contains("gate: csharp format: 2 file(s) went through"), "{outcome:?}");
}

#[test]
fn folder_words_and_an_empty_word_stop_the_run_before_any_program_starts() {
    let case = Case::new("folder_words_and_an_empty_word_stop_the_run_before_any_program_starts");
    let main = case.folder().join("main");
    checkout(&main, false, &["app/a.cs"]);
    let path = stand_ins(&case, &[("dotnet", &[]), ("git", &[])]);

    let mut command = case.gate(&["csharp", "format", "app/a.cs", "app", "app/", ""]);
    command.env("PATH", path).current_dir(&main);
    let outcome = finish(command);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(
        outcome.stderr,
        "gate: csharp format: app is a folder; name its files\ngate: csharp format: app/ is a folder; name its files\n\
         gate: csharp format: an empty file name\n"
    );
    assert!(!case.folder().join("calls.log").exists(), "no program started");
}

#[test]
fn a_hooks_git_variables_reach_only_the_current_checkouts_programs() {
    let case = Case::new("a_hooks_git_variables_reach_only_the_current_checkouts_programs");
    let main = case.folder().join("main");
    let worktree = case.folder().join("wt");
    checkout(&main, false, &["app/a.cs"]);
    checkout(&worktree, true, &["app/b.cs"]);
    let seen = format!("@echo [%GIT_DIR%] [%GIT_INDEX_FILE%]>>\"{}\"", shown(&case.folder().join("env.log")));
    let clean_fails = "@if \"%3\"==\"--verify-no-changes\" if \"%7\"==\"--exclude-diagnostics\" exit /b 2";
    let path = stand_ins(&case, &[("dotnet", &[clean_fails]), ("git", &[&seen])]);

    let mut command = case.gate(&["csharp", "format", "app/a.cs", &shown(&worktree.join("app").join("b.cs"))]);
    command
        .env("PATH", path)
        .env("GIT_DIR", "hook-dir")
        .env("GIT_INDEX_FILE", "hook-index")
        .current_dir(&main);
    let outcome = finish(command);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        logged(&case, "env.log"),
        ["[hook-dir] [hook-index]", "[hook-dir] [hook-index]", "[] []", "[] []"]
    );
}

/// The case's `stub` folder, holding a `{name}.cmd` for each of `programs` that appends its name and words to the case's
/// `calls.log` and then runs its own lines; answers it as the `PATH` the gate's child programs are found through.
fn stand_ins(case: &Case, programs: &[(&str, &[&str])]) -> OsString {
    let stub = case.folder().join("stub");
    fs::create_dir_all(&stub).expect("the stub folder can be made");
    let log = case.folder().join("calls.log");
    for (name, lines) in programs {
        let mut script = format!("@echo {name} %*>>\"{}\"\r\n", log.display());
        for line in *lines {
            script.push_str(line);
            script.push_str("\r\n");
        }
        fs::write(stub.join(format!("{name}.cmd")), script).expect("a stand-in can be written");
    }
    stub.into_os_string()
}
