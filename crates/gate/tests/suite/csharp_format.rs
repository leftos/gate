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
