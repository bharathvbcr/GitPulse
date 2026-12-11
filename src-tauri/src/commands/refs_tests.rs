use super::*;

#[test]
fn non_standard_ref_inventory_command_works() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
    crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
    crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
    std::fs::write(repo.join("tracked.txt"), "v1\n").unwrap();
    crate::test_support::git_in(repo, &["add", "tracked.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "init"]);
    crate::test_support::trust_repo(repo);

    // Capture a turn checkpoint after editing tracked.txt.
    std::fs::write(repo.join("tracked.txt"), "v2-checkpoint\n").unwrap();
    let repo_str = repo.to_str().unwrap().to_string();
    let capture = crate::engine::turn_checkpoint::capture_turn_checkpoint(
        &repo_str,
        &crate::engine::turn_checkpoint::CaptureRequest {
            event: crate::engine::turn_checkpoint::TurnEvent::TurnEnd,
            session_id: Some("sess-1"),
            label: Some("turn 1"),
        },
        &crate::engine::turn_checkpoint::CaptureConfig::production(),
    );
    let _cp_ref = capture.ref_name.expect("checkpoint ref created");

    // Also create a non-standard backup ref.
    let head_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();
    crate::test_support::git_in(repo, &["update-ref", "refs/backup/save-1", &head_oid]);

    // Inventory command sees both refs/gitpulse and refs/backup without mutating them.
    let inv = tauri::async_runtime::block_on(cmd_non_standard_ref_inventory(repo_str))
        .expect("cmd_non_standard_ref_inventory");
    assert!(inv.total_refs >= 2);
    assert!(inv
        .namespaces
        .iter()
        .any(|n| n.namespace == "refs/backup" && n.count == 1));
    assert!(inv
        .namespaces
        .iter()
        .any(|n| n.namespace == "refs/gitpulse" && n.count >= 1));
}
