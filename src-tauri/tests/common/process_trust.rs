// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Real persistent fixture approvals, isolated from the developer's profile.
use std::path::Path;
use std::process::Command;
use waylode_lib::procguard::LockedSpawn;

/// The variables every platform reads GitPulse's profile from, pointed into
/// `home`. A process that should see an [`approve`]d repository needs all of
/// them: Linux prefers `XDG_CONFIG_HOME` and `XDG_STATE_HOME` to `HOME`. The
/// same as `profile_vars` in `src/test_support/env.rs`.
pub fn profile_env(home: &Path) -> [(&'static str, std::path::PathBuf); 4] {
    [
        ("HOME", home.to_path_buf()),
        ("APPDATA", home.join("AppData")),
        ("XDG_CONFIG_HOME", home.join(".config")),
        ("XDG_STATE_HOME", home.join(".local").join("state")),
    ]
}

pub fn approve(repo: &Path, home: &Path) {
    std::fs::create_dir_all(home).unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "process_trust::approve_subprocess_fixture",
            "--ignored",
        ])
        .envs(profile_env(home))
        .env("GITPULSE_TEST_GRANT_REPO", repo)
        .status_locked()
        .unwrap();
    assert!(status.success(), "isolated fixture approval failed");
}

#[test]
#[ignore = "fixture helper invoked explicitly in an isolated subprocess"]
fn approve_subprocess_fixture() {
    let repo = std::env::var("GITPULSE_TEST_GRANT_REPO").expect("fixture repository");
    let view = waylode_lib::repository_trust::inspect(&repo).unwrap();
    waylode_lib::repository_trust::grant(&repo, &view.identity, true).unwrap();
    // The fixture must end up covering the repository, not just the checkout
    // it named: worktrees added by a test are otherwise refused.
    assert_eq!(
        waylode_lib::repository_trust::inspect(&repo).unwrap().scope,
        waylode_lib::repository_trust::TrustScope::Repository
    );
}
