use super::*;

#[test]
fn restore_turn_checkpoint_and_non_standard_ref_inventory_commands_work() {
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
    let cp_ref = capture.ref_name.expect("checkpoint ref created");

    // Also create a non-standard backup ref.
    let head_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();
    crate::test_support::git_in(repo, &["update-ref", "refs/backup/save-1", &head_oid]);

    // Inventory command sees both refs/gitpulse and refs/backup without mutating them.
    let inv = tauri::async_runtime::block_on(cmd_non_standard_ref_inventory(repo_str.clone()))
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

    // Mutate tracked.txt further and verify restore refuses without force, then succeeds with force.
    std::fs::write(repo.join("tracked.txt"), "v3-dirty\n").unwrap();
    let refused = tauri::async_runtime::block_on(cmd_restore_turn_checkpoint(
        repo_str.clone(),
        None,
        cp_ref.clone(),
        Some(false),
    ));
    assert!(refused.is_err());

    let restored = tauri::async_runtime::block_on(cmd_restore_turn_checkpoint(
        repo_str,
        None,
        cp_ref.clone(),
        Some(true),
    ))
    .expect("cmd_restore_turn_checkpoint with force");
    assert_eq!(restored.checkpoint_ref, cp_ref);
    assert_eq!(restored.branch.as_deref(), Some("refs/heads/main"));
    assert!(restored.forced);
    assert_eq!(
        std::fs::read_to_string(repo.join("tracked.txt")).unwrap(),
        "v2-checkpoint\n"
    );

    // Linked worktree restore checks policy against `wt_str` and records a ledger event.
    let wt = dir.path().join("linked-wt");
    crate::test_support::git_in(
        repo,
        &[
            "worktree",
            "add",
            "-b",
            "feat/wt-restore",
            wt.to_str().unwrap(),
        ],
    );
    std::fs::write(wt.join("tracked.txt"), "wt-v2\n").unwrap();
    let wt_str = wt.to_str().unwrap().to_string();
    let wt_cap = crate::engine::turn_checkpoint::capture_turn_checkpoint(
        &wt_str,
        &crate::engine::turn_checkpoint::CaptureRequest {
            event: crate::engine::turn_checkpoint::TurnEvent::TurnEnd,
            session_id: Some("sess-wt"),
            label: Some("wt turn"),
        },
        &crate::engine::turn_checkpoint::CaptureConfig::production(),
    );
    let wt_ref = wt_cap.ref_name.expect("wt checkpoint ref");
    std::fs::write(wt.join("tracked.txt"), "wt-v3-dirty\n").unwrap();
    crate::test_support::trust_repo(&wt);
    let wt_restored = tauri::async_runtime::block_on(cmd_restore_turn_checkpoint(
        repo.to_str().unwrap().to_string(),
        Some(wt_str.clone()),
        wt_ref.clone(),
        Some(true),
    ))
    .expect("linked worktree restore");
    assert_eq!(wt_restored.checkpoint_ref, wt_ref);
    assert_eq!(
        std::fs::read_to_string(wt.join("tracked.txt")).unwrap(),
        "wt-v2\n"
    );

    let ledger_path = crate::ledger::ledger_path(repo.to_str().unwrap());
    let conn = rusqlite::Connection::open(ledger_path).expect("open ledger");
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM events WHERE action = ?1 AND object = ?2",
            rusqlite::params![crate::ledger::TURN_CHECKPOINT_RESTORE_ACTION, wt_ref],
            |row| row.get(0),
        )
        .expect("query turn.checkpoint.restore event");
    assert!(count >= 1, "expected turn.checkpoint.restore ledger event");
}

#[test]
fn capture_and_fork_turn_checkpoint_commands_work() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
    crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
    crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
    std::fs::write(repo.join("tracked.txt"), "v1\n").unwrap();
    crate::test_support::git_in(repo, &["add", "tracked.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "init"]);
    crate::test_support::trust_repo(repo);

    std::fs::write(repo.join("tracked.txt"), "manual-capture\n").unwrap();
    let repo_str = repo.to_str().unwrap().to_string();

    let captured = tauri::async_runtime::block_on(cmd_capture_turn_checkpoint(
        repo_str.clone(),
        Some("Manual snapshot".into()),
    ))
    .expect("cmd_capture_turn_checkpoint");
    assert_eq!(
        captured.outcome,
        crate::engine::turn_checkpoint::CaptureOutcome::Captured
    );
    let cp_ref = captured.ref_name.expect("checkpoint ref");

    let forked = tauri::async_runtime::block_on(cmd_fork_turn_checkpoint(
        repo_str.clone(),
        cp_ref.clone(),
        "checkpoint/from-cmd".into(),
        None,
    ))
    .expect("cmd_fork_turn_checkpoint branch");
    assert_eq!(forked.branch, "checkpoint/from-cmd");
    assert!(forked.worktree_path.is_none());

    let wt_parent = tempfile::tempdir().expect("wt tempdir");
    let wt_path = wt_parent.path().join("cmd-fork-wt");
    let forked_wt = tauri::async_runtime::block_on(cmd_fork_turn_checkpoint(
        repo_str,
        cp_ref,
        "checkpoint/from-cmd-wt".into(),
        Some(wt_path.to_string_lossy().into_owned()),
    ))
    .expect("cmd_fork_turn_checkpoint worktree");
    assert_eq!(forked_wt.branch, "checkpoint/from-cmd-wt");
    assert_eq!(
        std::fs::read_to_string(wt_path.join("tracked.txt")).unwrap(),
        "manual-capture\n"
    );
}
