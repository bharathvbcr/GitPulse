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
fn turn_checkpoint_settings_commands_default_off_and_persist() {
    let dir = tempfile::tempdir().expect("tempdir");
    let tools_json = dir.path().join("tools.json");
    let serial = crate::test_support::env::env_serial();
    let _env = crate::test_support::env::bind_env(&serial)
        .set(crate::tool_config::TOOL_CONFIG_ENV, &tools_json)
        .remove(crate::tool_config::LEGACY_TOOL_CONFIG_ENV)
        .invalidating(crate::tool_config::invalidate_cache);

    let initial = tauri::async_runtime::block_on(cmd_turn_checkpoint_settings())
        .expect("cmd_turn_checkpoint_settings");
    assert!(
        !initial.enabled,
        "turn checkpoints must stay opt-in by default"
    );

    let enabled = tauri::async_runtime::block_on(cmd_set_turn_checkpoint_settings(
        crate::tool_config::TurnCheckpointSettings { enabled: true },
    ))
    .expect("enable turn checkpoints");
    assert!(enabled.enabled);

    let reread = tauri::async_runtime::block_on(cmd_turn_checkpoint_settings())
        .expect("re-read enabled setting");
    assert!(reread.enabled);

    let disabled = tauri::async_runtime::block_on(cmd_set_turn_checkpoint_settings(
        crate::tool_config::TurnCheckpointSettings { enabled: false },
    ))
    .expect("disable turn checkpoints");
    assert!(!disabled.enabled);
}

#[test]
fn fork_turn_checkpoint_creates_branch_and_worktree_without_mutating_active_tree() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    crate::test_support::git_in(&repo, &["init", "-b", "main", "."]);
    crate::test_support::git_in(&repo, &["config", "user.name", "Tester"]);
    crate::test_support::git_in(&repo, &["config", "user.email", "test@example.com"]);
    std::fs::write(repo.join("tracked.txt"), "v1\n").unwrap();
    crate::test_support::git_in(&repo, &["add", "tracked.txt"]);
    crate::test_support::git_in(&repo, &["commit", "-m", "init"]);
    crate::test_support::trust_repo(&repo);

    // Capture a checkpoint with v2-turn.
    std::fs::write(repo.join("tracked.txt"), "v2-turn\n").unwrap();
    let repo_str = repo.to_str().unwrap().to_string();
    let capture = crate::engine::turn_checkpoint::capture_turn_checkpoint(
        &repo_str,
        &crate::engine::turn_checkpoint::CaptureRequest {
            event: crate::engine::turn_checkpoint::TurnEvent::TurnEnd,
            session_id: Some("sess-fork"),
            label: Some("turn before branch"),
        },
        &crate::engine::turn_checkpoint::CaptureConfig::production(),
    );
    let cp_ref = capture.ref_name.expect("checkpoint ref created");
    let cp_commit = capture.commit.expect("checkpoint commit created");

    // Mutate active working tree to verify fork never touches it.
    std::fs::write(repo.join("tracked.txt"), "v3-active-dirty\n").unwrap();

    // Reject non-turn refs and invalid branch names.
    assert!(tauri::async_runtime::block_on(cmd_fork_turn_checkpoint(
        repo_str.clone(),
        "refs/heads/main".into(),
        "fork/bad-ref".into(),
        None,
    ))
    .is_err());
    assert!(tauri::async_runtime::block_on(cmd_fork_turn_checkpoint(
        repo_str.clone(),
        cp_ref.clone(),
        "--bad-flag".into(),
        None,
    ))
    .is_err());

    // Branch-only fork.
    let branch_fork = tauri::async_runtime::block_on(cmd_fork_turn_checkpoint(
        repo_str.clone(),
        cp_ref.clone(),
        "fork/turn-branch".into(),
        None,
    ))
    .expect("branch fork succeeds");
    assert_eq!(branch_fork.checkpoint_ref, cp_ref);
    assert_eq!(branch_fork.commit, cp_commit);
    assert_eq!(branch_fork.branch_name, "fork/turn-branch");
    assert_eq!(branch_fork.worktree_path, None);

    let forked_tip =
        crate::engine::git_cli::git_text(&repo, &["rev-parse", "refs/heads/fork/turn-branch"])
            .unwrap()
            .trim()
            .to_string();
    assert_eq!(forked_tip, cp_commit);
    assert_eq!(
        std::fs::read_to_string(repo.join("tracked.txt")).unwrap(),
        "v3-active-dirty\n"
    );

    // Linked worktree fork.
    let wt_target = dir.path().join("fork-wt");
    let wt_fork = tauri::async_runtime::block_on(cmd_fork_turn_checkpoint(
        repo_str,
        cp_ref.clone(),
        "fork/turn-worktree".into(),
        Some(wt_target.to_str().unwrap().to_string()),
    ))
    .expect("worktree fork succeeds");
    assert_eq!(wt_fork.checkpoint_ref, cp_ref);
    assert_eq!(wt_fork.commit, cp_commit);
    assert_eq!(wt_fork.branch_name, "fork/turn-worktree");
    assert!(wt_fork.worktree_path.is_some());
    assert_eq!(
        std::fs::read_to_string(wt_target.join("tracked.txt")).unwrap(),
        "v2-turn\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("tracked.txt")).unwrap(),
        "v3-active-dirty\n"
    );
}
