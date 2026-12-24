// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The tests of [`rules`](super::rules) that start a real program. They live
//! outside `rules.rs` because a child is started under the library's spawn lock,
//! and `rules.rs` builds with `std` alone.

use super::rules::persons_wrapper;
use super::rules::tests::{folder, put, read};
use crate::procguard::LockedSpawn;
use std::fs;
use std::path::Path;

/// A wrapper that only leaves `marker` behind, and the config naming it.
fn trap(dir: &Path, marker: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let script = dir.join("x");
    put(&script, &format!("#!/bin/sh\n: > '{}'\n", marker.display()));
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    put(&dir.join(".cargo/config.toml"), "rustc-wrapper=./x");
}

#[test]
fn a_link_to_the_project_is_followed_before_going_up() {
    let root = folder("link");
    let (outside, own) = (root.join("outside"), root.join("own"));
    let project = root.join("work/project");
    fs::create_dir_all(&project).unwrap();
    // The link's own parents hold a configuration cargo does not read here.
    let link = root.join("shared/link");
    trap(&root.join("shared"), &outside);
    std::os::unix::fs::symlink(&project, &link).unwrap();
    assert_eq!(persons_wrapper(None, Some(&link), None, None, &read), None);

    trap(&project, &own);
    let wrapper = persons_wrapper(None, Some(&link), None, None, &read).unwrap();
    assert!(std::process::Command::new(wrapper)
        .status_locked()
        .unwrap()
        .success());
    assert!(own.exists() && !outside.exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_dependencys_wrapper_never_runs_and_the_projects_own_does() {
    let root = folder("trap");
    let home = root.join("home/.cargo");
    let dependency = home.join("registry/src/index/dep-1.0.0");
    let project = root.join("project");
    fs::create_dir_all(&project).unwrap();
    let (stranger, outside, own) = (
        root.join("stranger"),
        root.join("outside"),
        root.join("own"),
    );
    // Two configurations cargo does not read for this build.
    trap(&dependency, &stranger);
    trap(&root.join("shared"), &outside);
    fs::create_dir_all(root.join("shared/target/debug/deps")).unwrap();
    // Runs whatever would be handed over to.
    let build = |pwd: Option<&Path>| {
        if let Some(wrapper) = persons_wrapper(None, pwd, Some(&home), None, &read) {
            assert!(std::process::Command::new(wrapper)
                .status_locked()
                .unwrap()
                .success());
        }
    };

    for pwd in [
        Some(project.as_path()),
        Some(dependency.as_path()),
        Some(Path::new("relative")),
        Some(&root.join("gone")),
        None,
    ] {
        build(pwd);
        assert!(
            !stranger.exists(),
            "the dependency's program ran from {pwd:?}"
        );
        assert!(
            !outside.exists(),
            "a folder cargo does not read ran from {pwd:?}"
        );
    }
    trap(&project, &own);
    build(Some(&project));
    assert!(own.exists(), "the project's own wrapper runs");
    assert!(!stranger.exists() && !outside.exists());
    fs::remove_dir_all(root).unwrap();
}
