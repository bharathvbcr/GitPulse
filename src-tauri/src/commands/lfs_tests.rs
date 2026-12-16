//! Trust and policy-gating tests for native Git LFS commands.

use crate::engine::lfs::{self, LfsAction, LfsTransferProgress};
use crate::ipc_error::CommandError;
use crate::test_support::{git_in, git_repo};
use std::fs;

#[test]
fn lfs_commands_reject_untrusted_repository() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    // Initialize a real git repo WITHOUT calling repository_trust::approve (so it is untrusted).
    // Use `pinned_git_command()` to isolate process-global Git config without granting trust.
    let mut init_cmd = crate::test_support::pinned_git_command();
    init_cmd.current_dir(dir.path()).args(["init", "-q"]);
    let init = crate::procguard::LockedSpawn::output_locked(&mut init_cmd).expect("git init");
    assert!(init.status.success());

    let repo_path = dir.path().to_string_lossy().into_owned();

    // Status must reject untrusted repository.
    let status_err = lfs::status(&repo_path).expect_err("untrusted repo must fail status");
    assert!(
        !format!("{status_err:?}").is_empty(),
        "expected trust error message"
    );

    // Action must reject untrusted repository before gate or file writes.
    let mut gate_called = false;
    let mut noop = |_p: &LfsTransferProgress| {};
    let action_err = lfs::execute_action_with(
        &repo_path,
        &LfsAction::Track {
            pattern: "*.bin".into(),
        },
        |_argv| {
            gate_called = true;
            Err(CommandError::from("should not reach gate"))
        },
        &mut noop,
    )
    .expect_err("untrusted repo must fail action");
    assert!(!format!("{action_err:?}").is_empty());
    assert!(
        !gate_called,
        "validate_repo must run before harness::guard or mutations"
    );
    assert!(
        !dir.path().join(".gitattributes").exists(),
        ".gitattributes must not be created for untrusted repo"
    );

    // Smudge preview must also reject untrusted repository.
    let preview_err = lfs::smudge_preview(&repo_path, "assets/hero.png", None, None, false)
        .expect_err("untrusted repo must fail preview");
    assert!(!format!("{preview_err:?}").is_empty());
}

#[test]
fn lfs_action_blocks_when_harness_guard_denies_mutation() {
    let repo = git_repo();
    git_in(
        repo.path(),
        &["commit", "--allow-empty", "-q", "-m", "init"],
    );
    let repo_path = repo.path().to_string_lossy().into_owned();

    let mut judged_argv: Vec<String> = Vec::new();
    let mut noop = |_p: &LfsTransferProgress| {};
    let err = lfs::execute_action_with(
        &repo_path,
        &LfsAction::Track {
            pattern: "*.psd".into(),
        },
        |argv| {
            judged_argv = argv.iter().map(|s| (*s).to_string()).collect();
            Err(CommandError::from("blocked by policy rule: deny-lfs-track"))
        },
        &mut noop,
    )
    .expect_err("denied gate must block mutation");

    assert!(format!("{err:?}").contains("blocked by policy rule"));
    assert_eq!(judged_argv, vec!["git", "lfs", "track", "*.psd"]);
    assert!(
        !repo.path().join(".gitattributes").exists(),
        "denied mutation must not write .gitattributes"
    );

    // Verify cached object store is not touched when prune is denied.
    let fake_oid = lfs::storage::sha256_bytes(b"keep-me");
    let git_dir = repo.path().join(".git");
    lfs::storage::store_verified_bytes(&git_dir, &fake_oid, Some(7), b"keep-me").expect("seed");
    let prune_err = lfs::execute_action_with(
        &repo_path,
        &LfsAction::Prune,
        |_argv| Err(CommandError::from("blocked by policy rule: deny-lfs-prune")),
        &mut noop,
    )
    .expect_err("denied prune must block");
    assert!(format!("{prune_err:?}").contains("blocked by policy rule"));
    assert!(
        lfs::storage::has_object(&git_dir, &fake_oid),
        "denied prune must not delete objects from .git/lfs/objects"
    );
    let _ = fs::remove_file(lfs::storage::object_path(&git_dir, &fake_oid).unwrap());
}

#[test]
fn lfs_smudge_preview_fetch_if_missing_enforces_policy_gate() {
    let repo = git_repo();
    git_in(
        repo.path(),
        &["commit", "--allow-empty", "-q", "-m", "init"],
    );
    let repo_path = repo.path().to_string_lossy().into_owned();
    let missing_oid = lfs::storage::sha256_bytes(b"not-cached-anywhere");

    let mut judged_argv: Vec<String> = Vec::new();
    let err = lfs::smudge_preview_with(
        &repo_path,
        "assets/banner.png",
        Some(&missing_oid),
        Some(19),
        true,
        |argv| {
            judged_argv = argv.iter().map(|s| (*s).to_string()).collect();
            Err(CommandError::from("blocked by policy rule: deny-lfs-fetch"))
        },
    )
    .expect_err("denied preview fetch must fail before network/credential access");

    assert!(format!("{err:?}").contains("blocked by policy rule"));
    assert_eq!(
        judged_argv,
        vec!["git", "lfs", "fetch", "--include", "assets/banner.png"]
    );
}
