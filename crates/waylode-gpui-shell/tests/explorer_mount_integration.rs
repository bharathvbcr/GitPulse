// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The shell's explorer over a real repository.

/// The test home, set up before `main`: this target links the library without
/// its test-only stores, so without it a test writes to the real profile.
#[path = "../../../src-tauri/src/test_support/env.rs"]
mod hermetic_env;

use std::fs;
use std::process::Command;

use waylode_gpui_shell::explorer::verify_headless_explorer;

#[test]
fn the_explorer_mounts_over_a_repository() {
    let repo = tempfile::TempDir::new().expect("tempdir");
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .current_dir(repo.path())
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    fs::write(repo.path().join("a.txt"), "one\ntwo\n").expect("write");
    git(&["add", "."]);
    git(&["commit", "-qm", "first"]);
    fs::write(repo.path().join("a.txt"), "one\n2\n").expect("write");
    fs::write(repo.path().join("b.txt"), "new\n").expect("write");

    let found = verify_headless_explorer(repo.path()).expect("mount");
    assert_eq!(found.files, 2);
    assert_eq!(found.changed, 2);
    assert_eq!(found.opened.as_deref(), Some("a.txt"));
    assert_eq!(found.lines, 3);
    assert!(!found.read_only, "saving goes through the write guard");
}
