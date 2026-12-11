use super::*;

#[test]
fn dismiss_ledger_row_with_computes_view_once_and_emits_same_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();

    let ledger = crate::terminal::SessionLedger::open(
        dir.path()
            .join(crate::terminal::session_ledger::SESSION_LEDGER_FILE),
    );
    ledger.record_spawn(crate::terminal::session_ledger::NewSessionRow {
        terminal_id: "term-dismiss-1".into(),
        launcher: "claude".into(),
        native_id: Some("99999999-9999-4999-8999-999999999999".into()),
        repo_path: repo.to_string_lossy().into_owned(),
        start_dir: Some(repo.to_string_lossy().into_owned()),
        cwd: repo.to_string_lossy().into_owned(),
        mode: Some("edit".into()),
        reopen_row_id: None,
        parent_row_id: None,
    });
    assert!(ledger.record_exit(
        "term-dismiss-1",
        crate::terminal::session_ledger::ExitFacts::reaped(false, None, Some("SIGKILL")),
    ));
    let row_id = ledger.row_id_for_terminal("term-dismiss-1").unwrap();

    let mut view_calls = 0usize;
    let mut emitted = Vec::new();
    let returned = dismiss_ledger_row_with(
        &ledger,
        &row_id,
        |l| {
            view_calls += 1;
            l.view_with(|_, _| crate::workbench::conversation::Transcript::Found)
        },
        |snapshot| {
            emitted.push(serde_json::to_value(snapshot).unwrap());
        },
    );
    assert_eq!(view_calls, 1, "dismiss must invoke view() exactly once");
    assert_eq!(emitted.len(), 1, "dismiss must emit the computed snapshot");
    assert_eq!(emitted[0], serde_json::to_value(&returned).unwrap());
    assert!(returned.offers.is_empty());

    // Dismissing a missing/already-dismissed row still computes view once and emits nothing.
    let mut noop_view_calls = 0usize;
    let mut noop_emitted = 0usize;
    let _ = dismiss_ledger_row_with(
        &ledger,
        &row_id,
        |l| {
            noop_view_calls += 1;
            l.view_with(|_, _| crate::workbench::conversation::Transcript::Found)
        },
        |_| {
            noop_emitted += 1;
        },
    );
    assert_eq!(noop_view_calls, 1);
    assert_eq!(noop_emitted, 0);
}
