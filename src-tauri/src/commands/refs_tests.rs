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

    // Selective file restore restores only requested paths and leaves other edits intact.
    std::fs::write(repo.join("keep.txt"), "keep-v1\n").unwrap();
    std::fs::write(repo.join("revert.txt"), "revert-v1\n").unwrap();
    crate::test_support::git_in(repo, &["add", "keep.txt", "revert.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "add two files"]);
    std::fs::write(repo.join("keep.txt"), "keep-v2\n").unwrap();
    std::fs::write(repo.join("revert.txt"), "revert-v2\n").unwrap();
    let selective_cap = crate::engine::turn_checkpoint::capture_turn_checkpoint(
        repo.to_str().unwrap(),
        &crate::engine::turn_checkpoint::CaptureRequest {
            event: crate::engine::turn_checkpoint::TurnEvent::TurnEnd,
            session_id: Some("sess-sel"),
            label: Some("selective turn"),
        },
        &crate::engine::turn_checkpoint::CaptureConfig::production(),
    );
    let selective_ref = selective_cap.ref_name.expect("selective checkpoint ref");
    std::fs::write(repo.join("keep.txt"), "keep-v3-keep-this\n").unwrap();
    std::fs::write(repo.join("revert.txt"), "revert-v3-broken\n").unwrap();

    let sel_res = tauri::async_runtime::block_on(cmd_restore_turn_checkpoint_files(
        repo.to_str().unwrap().to_string(),
        None,
        selective_ref.clone(),
        vec!["revert.txt".into()],
        Some(true),
    ))
    .expect("cmd_restore_turn_checkpoint_files");
    assert_eq!(sel_res.restored_paths, vec!["revert.txt"]);
    assert!(sel_res.op_snapshot_ref.starts_with("refs/gitpulse/ops/"));
    assert_eq!(
        std::fs::read_to_string(repo.join("revert.txt")).unwrap(),
        "revert-v2\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("keep.txt")).unwrap(),
        "keep-v3-keep-this\n"
    );
}

#[test]
fn turn_checkpoint_settings_commands_persist_toggle() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_path = dir.path().join("tools.json");
    let serial = crate::test_support::env::env_serial();
    let _env = crate::test_support::env::bind_env(&serial)
        .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg_path);

    let initial = tauri::async_runtime::block_on(crate::commands::cmd_turn_checkpoint_settings())
        .expect("read default turn checkpoint settings");
    assert!(!initial.enabled);

    let enabled =
        tauri::async_runtime::block_on(crate::commands::cmd_turn_checkpoint_settings_save(
            crate::tool_config::TurnCheckpointSettings {
                enabled: true,
                ..Default::default()
            },
        ))
        .expect("save enabled=true");
    assert!(enabled.enabled);

    let reloaded = tauri::async_runtime::block_on(crate::commands::cmd_turn_checkpoint_settings())
        .expect("reload enabled=true");
    assert!(reloaded.enabled);
    assert!(
        crate::tool_config::turn_checkpoint_settings_in(dir.path()).enabled,
        "tools.json should persist enabled=true"
    );

    let disabled =
        tauri::async_runtime::block_on(crate::commands::cmd_turn_checkpoint_settings_save(
            crate::tool_config::TurnCheckpointSettings {
                enabled: false,
                ..Default::default()
            },
        ))
        .expect("save enabled=false");
    assert!(!disabled.enabled);

    let reloaded_off =
        tauri::async_runtime::block_on(crate::commands::cmd_turn_checkpoint_settings())
            .expect("reload enabled=false");
    assert!(!reloaded_off.enabled);
    assert!(!crate::tool_config::turn_checkpoint_settings_in(dir.path()).enabled);
}

#[test]
fn preview_turn_checkpoint_restore_is_read_only_and_undo_reverts_restore() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
    crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
    crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
    std::fs::write(repo.join("auth.ts"), "export const v = 1;\n").unwrap();
    std::fs::write(repo.join("session.ts"), "export const s = 1;\n").unwrap();
    crate::test_support::git_in(repo, &["add", "auth.ts", "session.ts"]);
    crate::test_support::git_in(repo, &["commit", "-m", "init"]);
    crate::test_support::trust_repo(repo);

    // Create a checkpoint with auth.ts modified and an omitted .env file.
    std::fs::write(repo.join("auth.ts"), "export const v = 2;\n").unwrap();
    std::fs::write(repo.join(".env"), "SECRET_KEY=demo\n").unwrap();
    let repo_str = repo.to_str().unwrap().to_string();
    let capture = crate::engine::turn_checkpoint::capture_turn_checkpoint(
        &repo_str,
        &crate::engine::turn_checkpoint::CaptureRequest {
            event: crate::engine::turn_checkpoint::TurnEvent::TurnEnd,
            session_id: Some("sess-preview"),
            label: Some("Refactor auth"),
        },
        &crate::engine::turn_checkpoint::CaptureConfig::production(),
    );
    let cp_ref = capture.ref_name.expect("checkpoint ref created");
    std::fs::remove_file(repo.join(".env")).unwrap();

    // Dirty both tracked files relative to the checkpoint and HEAD.
    std::fs::write(repo.join("auth.ts"), "export const v = 3;\n").unwrap();
    std::fs::write(repo.join("session.ts"), "export const s = 2;\n").unwrap();

    let ops_before =
        tauri::async_runtime::block_on(cmd_list_op_snapshots(repo_str.clone(), Some(50), None))
            .expect("list ops before preview");

    let preview = tauri::async_runtime::block_on(cmd_preview_turn_checkpoint_restore(
        repo_str.clone(),
        None,
        cp_ref.clone(),
    ))
    .expect("preview restore");

    assert_eq!(preview.checkpoint_ref, cp_ref);
    assert!(preview.dirty);
    assert!(preview.parked_op.is_none());
    assert_eq!(preview.tracked_revert_count, 2);
    assert_eq!(preview.overwritten_count, 2);
    assert!(preview.overwritten_files.contains(&"auth.ts".to_string()));
    assert!(preview
        .overwritten_files
        .contains(&"session.ts".to_string()));
    assert_eq!(preview.omissions.env_files, 1);

    // Verify preview was strictly read-only: files untouched and no op snapshot created.
    assert_eq!(
        std::fs::read_to_string(repo.join("auth.ts")).unwrap(),
        "export const v = 3;\n"
    );
    let ops_after_preview =
        tauri::async_runtime::block_on(cmd_list_op_snapshots(repo_str.clone(), Some(50), None))
            .expect("list ops after preview");
    assert_eq!(
        ops_before.entries.len(),
        ops_after_preview.entries.len(),
        "preview must not create an op snapshot"
    );

    // Apply rewind with force=true, then undo via cmd_undo_op_snapshot using op_snapshot_ref/seq.
    let restored = tauri::async_runtime::block_on(cmd_restore_turn_checkpoint(
        repo_str.clone(),
        None,
        cp_ref.clone(),
        Some(true),
    ))
    .expect("restore with force");
    assert_eq!(
        std::fs::read_to_string(repo.join("auth.ts")).unwrap(),
        "export const v = 2;\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("session.ts")).unwrap(),
        "export const s = 1;\n"
    );

    let ops_after_restore =
        tauri::async_runtime::block_on(cmd_list_op_snapshots(repo_str.clone(), Some(50), None))
            .expect("list ops after restore");
    let snap = ops_after_restore
        .entries
        .iter()
        .find(|s| s.op_ref == restored.op_snapshot_ref && s.seq == restored.op_snapshot_seq)
        .expect("pre-restore op snapshot must be listed");
    let plan = crate::engine::OpUndoPlan {
        seq: snap.seq,
        expected_refs: snap
            .refs
            .iter()
            .map(|r| crate::engine::OpUndoExpectation {
                refname: r.refname.clone(),
                expected_oid: r.current_oid.clone(),
            })
            .collect(),
        confirm_dirty: true,
    };
    let undo_res =
        tauri::async_runtime::block_on(cmd_undo_op_snapshot(repo_str, plan)).expect("undo rewind");
    assert_eq!(undo_res.output.seq, restored.op_snapshot_seq);
    assert_eq!(
        std::fs::read_to_string(repo.join("auth.ts")).unwrap(),
        "export const v = 3;\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("session.ts")).unwrap(),
        "export const s = 2;\n"
    );
}
