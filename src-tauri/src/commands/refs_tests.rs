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
    assert_eq!(
        refused
            .expect_err("dirty restore without force should fail")
            .kind,
        crate::ipc_error::IpcErrorKind::DirtyWorkingTree
    );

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
fn fork_turn_checkpoint_command_creates_branch_worktree_and_ledger_events() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
    crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
    crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
    std::fs::write(repo.join("tracked.txt"), "v1\n").unwrap();
    crate::test_support::git_in(repo, &["add", "tracked.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "init"]);
    crate::test_support::trust_repo(repo);

    std::fs::write(repo.join("tracked.txt"), "v2-forkable\n").unwrap();
    let repo_str = repo.to_str().unwrap().to_string();
    let capture = crate::engine::turn_checkpoint::capture_turn_checkpoint(
        &repo_str,
        &crate::engine::turn_checkpoint::CaptureRequest {
            event: crate::engine::turn_checkpoint::TurnEvent::TurnEnd,
            session_id: Some("sess-fork"),
            label: Some("forkable turn"),
        },
        &crate::engine::turn_checkpoint::CaptureConfig::production(),
    );
    let cp_ref = capture.ref_name.expect("checkpoint ref created");

    // Dirty the working tree to ensure fork leaves it intact.
    std::fs::write(repo.join("tracked.txt"), "v3-uncommitted\n").unwrap();

    // Fork into a branch.
    let branch_fork = tauri::async_runtime::block_on(cmd_fork_turn_checkpoint(
        repo_str.clone(),
        cp_ref.clone(),
        "feat/forked-branch".to_string(),
        crate::engine::turn_checkpoint::TurnCheckpointForkMode::Branch,
        None,
    ))
    .expect("cmd_fork_turn_checkpoint branch");
    assert_eq!(branch_fork.branch, "feat/forked-branch");
    assert_eq!(
        branch_fork.mode,
        crate::engine::turn_checkpoint::TurnCheckpointForkMode::Branch
    );
    assert!(branch_fork.worktree_path.is_none());

    // Fork into a linked worktree.
    let wt_parent = tempfile::tempdir().expect("wt parent");
    let wt_path = wt_parent.path().join("fork-wt");
    let wt_fork = tauri::async_runtime::block_on(cmd_fork_turn_checkpoint(
        repo_str.clone(),
        cp_ref.clone(),
        "feat/forked-wt".to_string(),
        crate::engine::turn_checkpoint::TurnCheckpointForkMode::Worktree,
        Some(wt_path.to_str().unwrap().to_string()),
    ))
    .expect("cmd_fork_turn_checkpoint worktree");
    assert_eq!(wt_fork.branch, "feat/forked-wt");
    assert_eq!(
        wt_fork.mode,
        crate::engine::turn_checkpoint::TurnCheckpointForkMode::Worktree
    );
    assert_eq!(wt_fork.worktree_path.as_deref(), wt_path.to_str());
    assert_eq!(
        std::fs::read_to_string(wt_path.join("tracked.txt")).unwrap(),
        "v2-forkable\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("tracked.txt")).unwrap(),
        "v3-uncommitted\n"
    );

    let ledger_path = crate::ledger::ledger_path(&repo_str);
    let conn = rusqlite::Connection::open(ledger_path).expect("open ledger");
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM events WHERE action = ?1 AND object = ?2",
            rusqlite::params![crate::ledger::TURN_CHECKPOINT_FORK_ACTION, cp_ref],
            |row| row.get(0),
        )
        .expect("query turn.checkpoint.fork event");
    assert_eq!(count, 2, "expected two turn.checkpoint.fork ledger events");
}

#[test]
fn turn_checkpoint_settings_commands_round_trip() {
    let serial = crate::test_support::env::env_serial();
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_path = dir.path().join("tools.json");
    let _env = crate::test_support::env::bind_env(&serial)
        .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg_path)
        .invalidating(crate::tool_config::invalidate_cache);

    let initial = tauri::async_runtime::block_on(cmd_turn_checkpoint_settings())
        .expect("initial turn checkpoint settings");
    assert!(!initial.enabled, "turn checkpoints must default to off");

    let saved = tauri::async_runtime::block_on(cmd_set_turn_checkpoint_settings(
        crate::tool_config::TurnCheckpointSettings { enabled: true },
    ))
    .expect("enable turn checkpoints");
    assert!(saved.enabled);

    let reread = tauri::async_runtime::block_on(cmd_turn_checkpoint_settings())
        .expect("reread turn checkpoint settings");
    assert!(reread.enabled);
    let disk = std::fs::read_to_string(&cfg_path).expect("read tools.json");
    assert!(disk.contains("turn_checkpoints"), "{disk}");
}
