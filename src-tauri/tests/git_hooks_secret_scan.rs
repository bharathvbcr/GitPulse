// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode-hook install-pre-push --secret-scan`, end to end: the real binary
//! writes the hook files, and git's own commits and pushes are refused by it.
//! No assertion prints what git or the hook said: a fixture token passed
//! through it.
#![cfg(unix)]

mod common;

use std::path::Path;
use std::process::Command;
use waylode_lib::hooks::git_hooks::SKIP_SCAN_ENV;
use waylode_lib::logging::LOG_DIR_ENV;
use waylode_lib::procguard::LockedSpawn;

const HOOK: &str = env!("CARGO_BIN_EXE_waylode-hook");

fn token() -> String {
    format!("ghp_{}", "aB3dE5gH7jK9mN1pQ3sT5vW7yZ9bC1dE3fG5")
}

/// Where the hook logs, whether a test or git starts it: this process's own home.
fn log_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("HOME").expect("HOME")).join("logs")
}

/// Whether `program` succeeded, and what it said on stderr.
fn run(program: &str, repo: &Path, args: &[&str], skip: bool) -> (bool, String) {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(repo)
        .env(LOG_DIR_ENV, log_dir());
    if skip {
        command.env(SKIP_SCAN_ENV, "1");
    }
    let output = command.output_locked().expect("spawn");
    let said = String::from_utf8_lossy(&output.stderr).into_owned();
    (output.status.success(), said)
}

/// `git args` is refused by the scan, which names `place` and not the token.
fn refused(repo: &Path, args: &[&str], stopped: &str, place: &str) {
    let (passed, said) = run("git", repo, args, false);
    assert!(!passed, "a git {} with a token went through", args[0]);
    assert!(said.contains(stopped), "expected {stopped}");
    assert!(said.contains(place), "expected {place}");
    assert!(said.contains(SKIP_SCAN_ENV), "no way to go on is named");
    assert!(
        !said.contains("did not run"),
        "the scan is said not to have run"
    );
    assert!(!said.contains(&token()), "the refusal shows the token");
}

#[test]
fn commits_messages_and_pushes_made_with_git_are_scanned_until_uninstalled() {
    common::unmetered_spawns();
    let remote = tempfile::tempdir().unwrap();
    common::run_git(remote.path(), &["init", "-q", "--bare"]);
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    let git = |args: &[&str]| common::run_git(root, args);
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "commit.gpgsign", "false"]);
    git(&["remote", "add", "origin", remote.path().to_str().unwrap()]);
    let install = ["install-pre-push", "--secret-scan"];
    assert!(run(HOOK, root, &install, false).0, "the install failed");

    std::fs::write(root.join("a.txt"), "clean\n").unwrap();
    git(&["add", "a.txt"]);
    git(&["commit", "-q", "-m", "clean"]);

    // `-a` and a named file are committed from an index of their own.
    std::fs::write(root.join("a.txt"), format!("key = {}\n", token())).unwrap();
    let stopped = "Nothing was committed";
    refused(root, &["commit", "-am", "leak"], stopped, "a.txt:1");
    refused(root, &["commit", "-m", "leak", "a.txt"], stopped, "a.txt:1");

    std::fs::write(root.join("MSG"), format!("fix: it\n\nuses {}\n", token())).unwrap();
    let message = ["commit", "--allow-empty", "-F", "MSG"];
    refused(root, &message, stopped, "commit message:3");

    // Without an editor git commits what is below a scissors line too.
    let cut = "------------------------ >8 ------------------------";
    let below = format!("fix: it\n# {cut}\n-key = {}\n", token());
    std::fs::write(root.join("MSG"), below).unwrap();
    refused(root, &message, stopped, "commit message:3");

    let leak = run("git", root, &["commit", "-qam", "leak"], true);
    assert!(leak.0, "the variable leaves the scan out");
    let push = ["push", "-q", "origin", "main"];
    refused(root, &push, "Nothing was pushed", "a.txt:1");
    assert!(run("git", root, &push, true).0, "the push is let through");

    assert!(run(HOOK, root, &["uninstall-pre-push"], false).0);
    std::fs::write(root.join("a.txt"), format!("other = {}\n", token())).unwrap();
    let after = run("git", root, &["commit", "-qam", "after"], false);
    assert!(after.0, "uninstalling ends the scan");
}

/// Git takes exit 0 for "go on", so a scan that did not run must not give it.
#[test]
fn a_scan_that_cannot_run_exits_non_zero() {
    let folder = tempfile::tempdir().unwrap();
    for mode in ["git-pre-commit", "git-commit-msg", "git-pre-push"] {
        assert!(!run(HOOK, folder.path(), &[mode], false).0, "{mode}");
    }
    use std::os::unix::ffi::OsStrExt as _;
    let status = Command::new(HOOK)
        .args(["git-pre-commit", "--repo"])
        .arg(std::ffi::OsStr::from_bytes(b"/not-utf8-\xff"))
        .current_dir(folder.path())
        .env(LOG_DIR_ENV, log_dir())
        .output_locked()
        .expect("spawn")
        .status;
    assert!(!status.success());
}
