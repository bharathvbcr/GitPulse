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
fn undo_op_snapshot_reverts_clean_and_dirty_turn_checkpoint_restores() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
    crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
    crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
    std::fs::write(repo.join("tracked.txt"), "v1-committed\n").unwrap();
    crate::test_support::git_in(repo, &["add", "tracked.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "init"]);
    crate::test_support::trust_repo(repo);

    // Capture a checkpoint with v2-checkpoint, then return to clean HEAD (v1-committed).
    std::fs::write(repo.join("tracked.txt"), "v2-checkpoint\n").unwrap();
    let repo_str = repo.to_str().unwrap().to_string();
    let capture = crate::engine::turn_checkpoint::capture_turn_checkpoint(
        &repo_str,
        &crate::engine::turn_checkpoint::CaptureRequest {
            event: crate::engine::turn_checkpoint::TurnEvent::TurnEnd,
            session_id: Some("sess-undo"),
            label: Some("turn undo"),
        },
        &crate::engine::turn_checkpoint::CaptureConfig::production(),
    );
    let cp_ref = capture.ref_name.expect("checkpoint ref created");
    crate::test_support::git_in(repo, &["checkout", "--", "tracked.txt"]);
    assert_eq!(
        std::fs::read_to_string(repo.join("tracked.txt")).unwrap(),
        "v1-committed\n"
    );

    // 1. Clean worktree restore -> undo restores v1-committed.
    let restored_clean = tauri::async_runtime::block_on(cmd_restore_turn_checkpoint(
        repo_str.clone(),
        None,
        cp_ref.clone(),
        Some(false),
    ))
    .expect("clean restore");
    assert_eq!(
        std::fs::read_to_string(repo.join("tracked.txt")).unwrap(),
        "v2-checkpoint\n"
    );

    let mut clean_undo_plan =
        GitWriter::prepare_op_undo(&repo_str, restored_clean.op_snapshot_seq).expect("plan");
    clean_undo_plan.confirm_dirty = true;
    tauri::async_runtime::block_on(cmd_undo_op_snapshot(repo_str.clone(), clean_undo_plan))
        .expect("undo clean restore");
    assert_eq!(
        std::fs::read_to_string(repo.join("tracked.txt")).unwrap(),
        "v1-committed\n"
    );

    // 2. Dirty worktree force restore -> undo restores dirty pre-restore content.
    std::fs::write(repo.join("tracked.txt"), "v3-local-dirty\n").unwrap();
    let restored_dirty = tauri::async_runtime::block_on(cmd_restore_turn_checkpoint(
        repo_str.clone(),
        None,
        cp_ref,
        Some(true),
    ))
    .expect("dirty force restore");
    assert_eq!(
        std::fs::read_to_string(repo.join("tracked.txt")).unwrap(),
        "v2-checkpoint\n"
    );

    let mut dirty_undo_plan =
        GitWriter::prepare_op_undo(&repo_str, restored_dirty.op_snapshot_seq).expect("plan");
    dirty_undo_plan.confirm_dirty = true;
    tauri::async_runtime::block_on(cmd_undo_op_snapshot(repo_str, dirty_undo_plan))
        .expect("undo dirty restore");
    assert_eq!(
        std::fs::read_to_string(repo.join("tracked.txt")).unwrap(),
        "v3-local-dirty\n"
    );
}
