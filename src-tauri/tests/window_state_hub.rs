use std::sync::{Arc, Barrier};
use waylode_lib::window_state::{
    LegacyMigrationPayload, MaviStateSlice, TerminalSessionEntry, TerminalSlotOp,
    TerminalSlotResponse, ThemePreference, WindowStateHub,
};

fn sample_entry(key: &str, window_label: &str) -> TerminalSessionEntry {
    TerminalSessionEntry {
        key: key.to_string(),
        window_label: window_label.to_string(),
        repo_path: "/repos/app".to_string(),
        checkout: None,
        family: None,
        label: "Shell".to_string(),
        launcher: Some("shell".to_string()),
        status: "running".to_string(),
        session_id: None,
        title: None,
        parent_session_id: None,
        child_alias: None,
        is_active: None,
        split_slot: None,
        attention: None,
        isolation: None,
        task_run_id: None,
        continues_run_id: None,
    }
}

#[test]
fn concurrent_32nd_terminal_slot_allows_exactly_one_winner() {
    let hub = WindowStateHub::default();
    for i in 0..31 {
        let res = hub.apply_terminal_slot(
            "main".to_string(),
            TerminalSlotOp::Reserve {
                record: sample_entry(&format!("slot-{i}"), "main"),
            },
            32,
        );
        assert!(matches!(res, TerminalSlotResponse::Ok { .. }));
    }

    let barrier = Arc::new(Barrier::new(2));
    let h1 = hub.clone();
    let b1 = barrier.clone();
    let t1 = std::thread::spawn(move || {
        b1.wait();
        h1.apply_terminal_slot(
            "main".to_string(),
            TerminalSlotOp::Reserve {
                record: sample_entry("race-main", "main"),
            },
            32,
        )
    });

    let h2 = hub.clone();
    let b2 = barrier.clone();
    let t2 = std::thread::spawn(move || {
        b2.wait();
        h2.apply_terminal_slot(
            "waylode-popout-terminal-1".to_string(),
            TerminalSlotOp::Reserve {
                record: sample_entry("race-popout", "waylode-popout-terminal-1"),
            },
            32,
        )
    });

    let r1 = t1.join().unwrap();
    let r2 = t2.join().unwrap();

    let successes = [&r1, &r2]
        .iter()
        .filter(|r| matches!(r, TerminalSlotResponse::Ok { .. }))
        .count();
    let refused = [&r1, &r2]
        .iter()
        .filter(|r| matches!(r, TerminalSlotResponse::CapacityExceeded { limit: 32 }))
        .count();

    assert_eq!(successes, 1);
    assert_eq!(refused, 1);
    assert_eq!(hub.snapshot().terminal_sessions.len(), 32);
}

#[test]
fn window_destroyed_immediately_clears_popout_drafts_and_ephemeral_sessions() {
    let hub = WindowStateHub::default();
    hub.set_editor_drafts(
        "main".to_string(),
        "/repos/a".to_string(),
        "documents".to_string(),
        vec!["src/main.ts".to_string()],
    );
    hub.set_editor_drafts(
        "waylode-popout-diff-1".to_string(),
        "/repos/b".to_string(),
        "documents".to_string(),
        vec!["src/popout.ts".to_string()],
    );
    let _ = hub.apply_terminal_slot(
        "waylode-popout-diff-1".to_string(),
        TerminalSlotOp::Reserve {
            record: sample_entry("popout-term", "waylode-popout-diff-1"),
        },
        32,
    );
    let _ = hub.apply_terminal_slot(
        "main".to_string(),
        TerminalSlotOp::Reserve {
            record: sample_entry("main-term", "main"),
        },
        32,
    );

    let delta = hub
        .on_window_destroyed("waylode-popout-diff-1")
        .expect("destroying popout with drafts & sessions must emit a delta");

    assert!(delta.editor_drafts.is_some());
    assert!(delta.terminal_sessions.is_some());

    let snap = hub.snapshot();
    assert!(!snap.editor_drafts.contains_key("waylode-popout-diff-1"));
    assert!(snap.editor_drafts.contains_key("main"));
    assert_eq!(snap.terminal_sessions.len(), 1);
    assert_eq!(snap.terminal_sessions[0].key, "main-term");
    assert!(hub.on_window_destroyed("waylode-popout-diff-1").is_none());
}

#[test]
fn durable_persistence_and_one_time_legacy_migration_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("window-state-hub.v1.json");

    {
        let hub = WindowStateHub::new_with_path(Some(file.clone()));
        let (snap, delta) = hub.migrate_legacy(
            Some("main".to_string()),
            LegacyMigrationPayload {
                theme: Some(ThemePreference::Dark),
                keymap: Some(serde_json::json!({ "preset": "vim-triage" })),
                workspace: Some(serde_json::json!({
                    "version": 1,
                    "tabs": [{ "path": "/repos/one" }],
                    "activePath": "/repos/one"
                })),
                workspace_epoch: Some(3),
                mavi: Some(MaviStateSlice {
                    records: Some(serde_json::json!([{ "key": "t1" }])),
                    panes: Some(serde_json::json!({ "keys": ["t1"], "focused": 0 })),
                    unsent: Some(serde_json::json!({ "t1": "hello" })),
                }),
            },
        );
        assert!(snap.migrated_legacy);
        assert!(delta.is_some());
        assert_eq!(snap.workspace_epoch, 3);

        // Second migration call is ignored even with different data.
        let (snap2, delta2) = hub.migrate_legacy(
            Some("waylode-popout-diff-1".to_string()),
            LegacyMigrationPayload {
                theme: Some(ThemePreference::Light),
                ..Default::default()
            },
        );
        assert!(delta2.is_none());
        assert_eq!(snap2.theme, ThemePreference::Dark);

        // Workspace mutation advances epoch monotonically.
        let d = hub.update_workspace(
            Some("main".to_string()),
            serde_json::json!({ "version": 1, "tabs": [{ "path": "/repos/two" }] }),
            true,
        );
        assert_eq!(d.workspace_epoch, Some(4));
        assert!(d.revision > snap.revision);
    }

    let reloaded = WindowStateHub::new_with_path(Some(file));
    let snap = reloaded.snapshot();
    assert!(snap.migrated_legacy);
    assert_eq!(snap.theme, ThemePreference::Dark);
    assert_eq!(snap.workspace_epoch, 4);
    assert_eq!(
        snap.keymap.as_ref().and_then(|v| v.get("preset")),
        Some(&serde_json::json!("vim-triage"))
    );
    assert!(snap.mavi.records.is_some());
    assert!(snap.mavi.panes.is_some());
    assert!(snap.mavi.unsent.is_some());
}
