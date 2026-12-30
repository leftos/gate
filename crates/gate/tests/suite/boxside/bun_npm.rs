//! The bun and npm installs before a run's command.

use std::fs;
use std::path::Path;

use regex::Regex;
use serde_json::{Value, json};

use super::calls::{ReadBack, lines};
use super::fixtures::{field, push_snapshot, refused_line, renamed, restricted_dacl_line, snapshot};
use super::stubs::{
    BUN_LOCKFILE, BUN_LOCKFILE_PATH, NODE_MODULES_IGNORED, NPM_LOCKFILE, NPM_LOCKFILE_PATH, PNPM_LOCKFILE, PNPM_LOCKFILE_PATH, bun_install_call,
    command_call, install_call, npm_install_call, packages_record, path_for_bun, path_for_npm, pnpm_box, pnpm_calls, said_took, stub_bun, stub_npm,
    stub_pnpm, stub_script,
};
use crate::support::{Case, FAKE_TOOL, box_payload, shown, wait_until_closed};

/// How many of the stub bun's calls were installs.
fn bun_installs(case: &Case) -> usize {
    pnpm_calls(case)
        .iter()
        .filter(|call| call.contains("|bun install --frozen-lockfile|"))
        .count()
}

/// How many of the stub npm's calls were installs.
fn npm_installs(case: &Case) -> usize {
    pnpm_calls(case)
        .iter()
        .filter(|call| call.contains("|npm ci --ignore-scripts --no-audit --no-fund|"))
        .count()
}

/// A bun case's payload of `command` with `files` snapshotted beside the ignore file and the root's lockfile.
fn bun_payload(case: &Case, command: &[&str], files: &[(&str, &str)]) -> Value {
    let mut payload = box_payload(case, "k", command);
    let mut all = vec![NODE_MODULES_IGNORED, (BUN_LOCKFILE_PATH, BUN_LOCKFILE)];
    all.extend_from_slice(files);
    snapshot(case, &mut payload, &all);
    payload
}

#[test]
fn box_run_installs_bun_packages_in_the_nearest_lockfile_folder_before_a_bunx_command() {
    let case = Case::new("box_run_bun_install");
    let mut payload = box_payload(&case, "k", &["bunx", "vitest", "run"]);
    payload["Subfolder"] = json!("web");
    snapshot(
        &case,
        &mut payload,
        &[
            NODE_MODULES_IGNORED,
            (BUN_LOCKFILE_PATH, BUN_LOCKFILE),
            ("web/bun.lock", BUN_LOCKFILE),
            ("web/package.json", "{}\n"),
        ],
    );
    let stub = stub_bun(&case, 0, "");

    let outcome = pnpm_box(&case, &payload, &path_for_bun(&[stub])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let web = format!(r"{}\web", field(&payload, "Work"));
    assert_eq!(
        pnpm_calls(&case),
        [bun_install_call(&web), command_call(&web, "bunx vitest run")],
        "bun's install in web, the nearest lockfile's folder, then the command: {outcome:?}"
    );
    assert!(
        outcome.stdout.contains("install: out"),
        "the install's output passes through: {outcome:?}"
    );
    assert!(said_took(&outcome, "bun", " in web"), "the elapsed line names the folder: {outcome:?}");
    let record = fs::read_to_string(packages_record(&payload)).expect("the record is written");
    let shape = Regex::new(r"^bun:web\t[0-9a-f]{64}\n$").expect("the pattern compiles");
    assert!(shape.is_match(&record), "bun's line for web: {record:?}");
    assert!(Path::new(&web).join("node_modules").is_dir(), "the install's folder stays");
    assert!(
        !Path::new(field(&payload, "Work")).join("node_modules").exists(),
        "no install at the root"
    );
}

#[test]
fn box_run_skips_the_bun_install_while_the_lockfile_and_node_modules_are_unchanged() {
    let case = Case::new("box_run_bun_unchanged");
    let payload = bun_payload(&case, &["bun", "test"], &[]);
    let path = path_for_bun(&[stub_bun(&case, 0, "")]);
    let first = pnpm_box(&case, &payload, &path).finish_read();
    assert_eq!(first.code, Some(0), "{first:?}");

    let second = pnpm_box(&case, &renamed(&payload, 1), &path).finish_read();

    assert_eq!(second.code, Some(0), "{second:?}");
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case),
        [bun_install_call(work), command_call(work, "bun test"), command_call(work, "bun test")],
        "one install, the command in both runs: {second:?}"
    );
    assert!(!second.stderr.contains("gate: bun install took"), "{second:?}");
}

#[test]
fn box_run_installs_bun_packages_again_when_package_json_changes() {
    let case = Case::new("box_run_bun_package_json_changed");
    let mut payload = bun_payload(&case, &["bun", "test"], &[("package.json", "{}\n")]);
    let path = path_for_bun(&[stub_bun(&case, 0, "")]);
    assert_eq!(pnpm_box(&case, &payload, &path).finish_read().code, Some(0));

    let changed = push_snapshot(&case, &payload, &[("package.json", "{\"name\": \"x\"}\n")]);
    payload["Snapshot"] = json!(changed);
    let second = pnpm_box(&case, &renamed(&payload, 1), &path).finish_read();

    assert_eq!(second.code, Some(0), "{second:?}");
    assert_eq!(bun_installs(&case), 2, "a changed package.json installs again: {second:?}");
    assert!(said_took(&second, "bun", ""), "{second:?}");
}

#[test]
fn box_run_skips_the_bun_install_when_node_modules_is_not_ignored() {
    let case = Case::new("box_run_bun_not_ignored");
    let mut payload = box_payload(&case, "k", &["bun", "test"]);
    snapshot(&case, &mut payload, &[(BUN_LOCKFILE_PATH, BUN_LOCKFILE)]);

    let outcome = pnpm_box(&case, &payload, &path_for_bun(&[stub_bun(&case, 0, "")])).finish_read();

    assert_eq!(outcome.code, Some(0), "the command still runs: {outcome:?}");
    assert!(
        lines(&outcome.stderr).contains(&"gate: remote bun install skipped: node_modules is not ignored in ."),
        "{outcome:?}"
    );
    assert_eq!(
        pnpm_calls(&case),
        [command_call(field(&payload, "Work"), "bun test")],
        "no install: {outcome:?}"
    );
    assert!(!Path::new(&packages_record(&payload)).exists(), "no record");
}

#[test]
fn box_run_a_bun_install_drops_the_pnpm_line_of_its_folder_so_pnpm_installs_again() {
    let case = Case::new("box_run_bun_then_pnpm");
    let payload = bun_payload(
        &case,
        &["pnpm", "run", "x"],
        &[(PNPM_LOCKFILE_PATH, PNPM_LOCKFILE), ("package.json", "{}\n")],
    );
    let mut bun = renamed(&payload, 1);
    bun["Command"] = json!(["bun", "run", "x"]);
    // The stubs lead the `PATH`, so a real pnpm after them is never found.
    let path = path_for_bun(&[stub_pnpm(&case, 0, ""), stub_bun(&case, 0, "")]);
    let only = |key: &str| Regex::new(&format!(r"^{key}\t[0-9a-f]{{64}}\n$")).expect("the pattern compiles");
    let record = || fs::read_to_string(packages_record(&payload)).expect("the record is written");

    assert_eq!(pnpm_box(&case, &payload, &path).finish_read().code, Some(0));
    let after_bun = pnpm_box(&case, &bun, &path).finish_read();
    assert_eq!(after_bun.code, Some(0), "{after_bun:?}");
    assert!(only(r"bun:\.").is_match(&record()), "bun's install dropped pnpm's line: {:?}", record());
    let again = pnpm_box(&case, &renamed(&payload, 2), &path).finish_read();

    assert_eq!(again.code, Some(0), "{again:?}");
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case),
        [
            install_call(work),
            command_call(work, "run x"),
            bun_install_call(work),
            command_call(work, "bun run x"),
            install_call(work),
            command_call(work, "run x"),
        ],
        "pnpm installs again over bun's node_modules: {again:?}"
    );
    assert!(only(r"\.").is_match(&record()), "pnpm's install dropped bun's line: {:?}", record());
}

#[test]
fn box_run_a_failed_pnpm_install_drops_the_bun_line_of_its_folder_so_bun_installs_again() {
    let case = Case::new("box_run_bun_then_failed_pnpm");
    let payload = bun_payload(
        &case,
        &["bun", "run", "x"],
        &[(PNPM_LOCKFILE_PATH, PNPM_LOCKFILE), ("package.json", "{}\n")],
    );
    let mut pnpm = renamed(&payload, 1);
    pnpm["Command"] = json!(["pnpm", "run", "x"]);
    // The stubs lead the `PATH`, so a real pnpm after them is never found.
    let path = path_for_bun(&[stub_pnpm(&case, 3, ""), stub_bun(&case, 0, "")]);

    assert_eq!(pnpm_box(&case, &payload, &path).finish_read().code, Some(0));
    let failed = pnpm_box(&case, &pnpm, &path).finish_read();
    assert_eq!(failed.code, Some(75), "{failed:?}");
    let again = pnpm_box(&case, &renamed(&payload, 2), &path).finish_read();

    assert_eq!(again.code, Some(0), "{again:?}");
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case),
        [
            bun_install_call(work),
            command_call(work, "bun run x"),
            install_call(work),
            bun_install_call(work),
            command_call(work, "bun run x"),
        ],
        "bun installs again over the failed pnpm install's node_modules: {again:?}"
    );
    let record = fs::read_to_string(packages_record(&payload)).expect("the record is written");
    let shape = Regex::new(r"^bun:\.\t[0-9a-f]{64}\n$").expect("the pattern compiles");
    assert!(shape.is_match(&record), "bun's line alone: {record:?}");
}

#[test]
fn box_run_installs_bun_packages_for_a_bun_lockb_alone() {
    let case = Case::new("box_run_bun_lockb");
    let mut payload = box_payload(&case, "k", &["bun", "test"]);
    snapshot(&case, &mut payload, &[NODE_MODULES_IGNORED, ("bun.lockb", "binary lockfile\n")]);

    let outcome = pnpm_box(&case, &payload, &path_for_bun(&[stub_bun(&case, 0, "")])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let work = field(&payload, "Work");
    assert_eq!(pnpm_calls(&case), [bun_install_call(work), command_call(work, "bun test")], "{outcome:?}");
    let record = fs::read_to_string(packages_record(&payload)).expect("the record is written");
    let shape = Regex::new(r"^bun:\.\t[0-9a-f]{64}\n$").expect("the pattern compiles");
    assert!(shape.is_match(&record), "bun's line for the root: {record:?}");
}

#[test]
fn box_run_refuses_tools_when_the_bun_install_fails() {
    let case = Case::new("box_run_bun_install_fails");
    let payload = bun_payload(&case, &["bunx", "vitest", "run"], &[]);

    let outcome = pnpm_box(&case, &payload, &path_for_bun(&[stub_bun(&case, 3, "")])).finish_read();

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    let said = lines(&outcome.stderr);
    let tag = refused_line(&payload, "tools");
    let failed = said.iter().position(|line| *line == "gate: remote package restore failed (status 3)");
    let tagged = said.iter().position(|line| *line == tag);
    let refused = said
        .iter()
        .position(|line| *line == "gate: remote work folder k could not restore its bun packages");
    assert!(
        matches!((failed, tagged, refused), (Some(failed), Some(tagged), Some(refused)) if failed < tagged && tagged + 1 == refused),
        "the status line, then the tag just before the packages line: {outcome:?}"
    );
    assert!(said_took(&outcome, "bun", ""), "the elapsed line of a failed install: {outcome:?}");
    assert_eq!(
        pnpm_calls(&case),
        [bun_install_call(field(&payload, "Work"))],
        "bun installed, and the command never ran: {outcome:?}"
    );
    assert!(!Path::new(&packages_record(&payload)).exists(), "no record");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// An npm case's payload of `command` with `files` snapshotted beside the ignore file and the root's lockfile.
fn npm_payload(case: &Case, command: &[&str], files: &[(&str, &str)]) -> Value {
    let mut payload = box_payload(case, "k", command);
    let mut all = vec![NODE_MODULES_IGNORED, (NPM_LOCKFILE_PATH, NPM_LOCKFILE)];
    all.extend_from_slice(files);
    snapshot(case, &mut payload, &all);
    payload
}

#[test]
fn box_run_installs_npm_packages_before_an_npm_command() {
    let case = Case::new("box_run_npm_install");
    let payload = npm_payload(&case, &["npm", "test"], &[("package.json", "{}\n")]);
    let stub = stub_npm(&case, 0, "");

    let outcome = pnpm_box(&case, &payload, &path_for_npm(&[stub])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case),
        [npm_install_call(work), command_call(work, "npm test")],
        "npm ci with its exact words in the lockfile's folder, then the command: {outcome:?}"
    );
    assert!(
        outcome.stdout.contains("install: out"),
        "the install's output passes through: {outcome:?}"
    );
    assert!(said_took(&outcome, "npm", ""), "the elapsed line, no folder for the root: {outcome:?}");
    let record = fs::read_to_string(packages_record(&payload)).expect("the record is written");
    let shape = Regex::new(r"^npm:\.\t[0-9a-f]{64}\n$").expect("the pattern compiles");
    assert!(shape.is_match(&record), "npm's line for the root: {record:?}");
    assert!(Path::new(work).join("node_modules").is_dir(), "the install's folder stays");
}

#[test]
fn box_run_installs_npm_packages_with_npm_before_an_npx_command() {
    let case = Case::new("box_run_npm_npx");
    let payload = npm_payload(&case, &["npx", "vitest", "run"], &[]);
    let stub = stub_npm(&case, 0, "");

    let outcome = pnpm_box(&case, &payload, &path_for_npm(&[stub])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case),
        [npm_install_call(work), command_call(work, "npx vitest run")],
        "an npx command installs with npm, not npx: {outcome:?}"
    );
    assert!(said_took(&outcome, "npm", ""), "{outcome:?}");
}

#[test]
fn box_run_finds_an_npm_shrinkwrap_when_there_is_no_package_lock() {
    let case = Case::new("box_run_npm_shrinkwrap");
    let mut payload = box_payload(&case, "k", &["npm", "test"]);
    payload["Subfolder"] = json!("web");
    snapshot(
        &case,
        &mut payload,
        &[
            NODE_MODULES_IGNORED,
            ("web/npm-shrinkwrap.json", NPM_LOCKFILE),
            ("web/package.json", "{}\n"),
        ],
    );
    let stub = stub_npm(&case, 0, "");

    let outcome = pnpm_box(&case, &payload, &path_for_npm(&[stub])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let web = format!(r"{}\web", field(&payload, "Work"));
    assert_eq!(
        pnpm_calls(&case),
        [npm_install_call(&web), command_call(&web, "npm test")],
        "the install in the shrinkwrap's folder: {outcome:?}"
    );
    assert!(said_took(&outcome, "npm", " in web"), "the elapsed line names the folder: {outcome:?}");
    let record = fs::read_to_string(packages_record(&payload)).expect("the record is written");
    let shape = Regex::new(r"^npm:web\t[0-9a-f]{64}\n$").expect("the pattern compiles");
    assert!(shape.is_match(&record), "npm's line for web: {record:?}");
    assert!(
        !Path::new(field(&payload, "Work")).join("node_modules").exists(),
        "no install at the root"
    );
}

#[test]
fn box_run_skips_the_npm_install_when_the_lockfile_is_unchanged() {
    let case = Case::new("box_run_npm_unchanged");
    let payload = npm_payload(&case, &["npm", "test"], &[]);
    let path = path_for_npm(&[stub_npm(&case, 0, "")]);
    let first = pnpm_box(&case, &payload, &path).finish_read();
    assert_eq!(first.code, Some(0), "{first:?}");

    let second = pnpm_box(&case, &renamed(&payload, 1), &path).finish_read();

    assert_eq!(second.code, Some(0), "{second:?}");
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case),
        [npm_install_call(work), command_call(work, "npm test"), command_call(work, "npm test")],
        "one install, the .packages record skips the second run: {second:?}"
    );
    assert_eq!(npm_installs(&case), 1, "the record's line skipped the second run: {second:?}");
    assert!(!second.stderr.contains("gate: npm install took"), "{second:?}");
}

#[test]
fn box_run_installs_npm_packages_again_when_the_lockfile_changes() {
    let case = Case::new("box_run_npm_lockfile_changed");
    let mut payload = npm_payload(&case, &["npm", "test"], &[]);
    let path = path_for_npm(&[stub_npm(&case, 0, "")]);
    assert_eq!(pnpm_box(&case, &payload, &path).finish_read().code, Some(0));
    let record = fs::read_to_string(packages_record(&payload)).expect("the record is written");

    let changed = push_snapshot(&case, &payload, &[(NPM_LOCKFILE_PATH, "{\n  \"lockfileVersion\": 2\n}\n")]);
    payload["Snapshot"] = json!(changed);
    let second = pnpm_box(&case, &renamed(&payload, 1), &path).finish_read();

    assert_eq!(second.code, Some(0), "{second:?}");
    assert_eq!(npm_installs(&case), 2, "the changed lockfile installs again: {second:?}");
    assert!(said_took(&second, "npm", ""), "{second:?}");
    assert_ne!(
        fs::read_to_string(packages_record(&payload)).expect("the record is read"),
        record,
        "the record holds the new hash"
    );
}

#[test]
fn box_run_installs_npm_packages_again_when_package_json_changes() {
    let case = Case::new("box_run_npm_package_json_changed");
    let mut payload = npm_payload(&case, &["npm", "test"], &[("package.json", "{}\n")]);
    let path = path_for_npm(&[stub_npm(&case, 0, "")]);
    assert_eq!(pnpm_box(&case, &payload, &path).finish_read().code, Some(0));

    let changed = push_snapshot(&case, &payload, &[("package.json", "{\"name\": \"x\"}\n")]);
    payload["Snapshot"] = json!(changed);
    let second = pnpm_box(&case, &renamed(&payload, 1), &path).finish_read();

    assert_eq!(second.code, Some(0), "{second:?}");
    assert_eq!(npm_installs(&case), 2, "a changed package.json installs again: {second:?}");
    assert!(said_took(&second, "npm", ""), "{second:?}");
}

#[test]
fn box_run_runs_no_npm_install_before_a_node_command() {
    let case = Case::new("box_run_npm_node");
    let mut payload = box_payload(&case, "k", &["node", "script.js"]);
    snapshot(
        &case,
        &mut payload,
        &[NODE_MODULES_IGNORED, (NPM_LOCKFILE_PATH, NPM_LOCKFILE), ("package.json", "{}\n")],
    );
    let stub = stub_npm(&case, 0, "");
    fs::write(stub.join("node.cmd"), stub_script(&case, "never", "node ", 0, "")).expect("the node stub can be written");

    let outcome = pnpm_box(&case, &payload, &path_for_npm(&[stub])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case),
        [command_call(work, "node script.js")],
        "a node command is no npm command, so nothing installs: {outcome:?}"
    );
    assert!(!outcome.stderr.contains("npm install"), "nothing is said: {outcome:?}");
    assert!(!Path::new(&packages_record(&payload)).exists(), "no record");
}

#[test]
fn box_run_runs_the_npm_install_with_the_restricted_token() {
    let case = Case::new("box_run_npm_token");
    let payload = npm_payload(&case, &["npm", "test"], &[]);
    let token = case.folder().join("token.txt");
    let stub = stub_npm(&case, 0, &format!("\"{FAKE_TOOL}\" token >\"{}\"\r\n", shown(&token)));

    let outcome = pnpm_box(&case, &payload, &path_for_npm(&[stub])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = fs::read_to_string(&token).expect("the install wrote its token's facts");
    let lines: Vec<&str> = said.lines().collect();
    assert!(lines.contains(&"not-elevated"), "{lines:?}");
    assert!(lines.contains(&"owner user"), "{lines:?}");
    assert!(lines.contains(&restricted_dacl_line().as_str()), "the restricted token's DACL: {lines:?}");
}

#[test]
fn box_run_runs_no_npm_install_in_a_folder_with_a_pnpm_lockfile() {
    let case = Case::new("box_run_npm_with_pnpm_lockfile");
    let mut payload = box_payload(&case, "k", &["pnpm", "run", "x"]);
    snapshot(
        &case,
        &mut payload,
        &[
            NODE_MODULES_IGNORED,
            (PNPM_LOCKFILE_PATH, PNPM_LOCKFILE),
            (NPM_LOCKFILE_PATH, NPM_LOCKFILE),
            ("package.json", "{}\n"),
        ],
    );
    let path = path_for_npm(&[stub_pnpm(&case, 0, ""), stub_npm(&case, 0, "")]);
    assert_eq!(pnpm_box(&case, &payload, &path).finish_read().code, Some(0));

    let mut npm = renamed(&payload, 1);
    npm["Command"] = json!(["npx", "x"]);
    let second = pnpm_box(&case, &npm, &path).finish_read();

    assert_eq!(second.code, Some(0), "the command still runs: {second:?}");
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case),
        [install_call(work), command_call(work, "run x"), command_call(work, "npx x")],
        "one pnpm install, no npm install: {second:?}"
    );
    assert!(
        lines(&second.stderr).contains(&"gate: remote npm install skipped: . holds a pnpm or bun lockfile"),
        "{second:?}"
    );
    assert!(!second.stderr.contains("uses both"), "no refusal: {second:?}");
    assert_eq!(npm_installs(&case), 0, "{second:?}");
}
