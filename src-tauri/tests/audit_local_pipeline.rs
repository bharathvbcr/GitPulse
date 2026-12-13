//! Offline end-to-end integration tests for Waylode Primary:
//! - On-disk SHA-256 hash chain monotonicity and SQLite tamper detection
//! - Schema migration from v2 (legacy unchained rows) to v3 (genesis boundary)
//! - Offline local audit export in JSON, CSV, NDJSON, OCSF, and CEF with redaction
//! - `waylode audit export` and `waylode audit verify` CLI subcommands

mod common;

use std::ffi::OsString;
use waylode_lib::procguard::LockedSpawn;

#[path = "../src/cli/audit.rs"]
mod cli_audit;

use cli_audit::{parse_audit, run as run_audit_cli};
use waylode_lib::ledger::audit_export::{
    build_audit_export, verify_audit_chain, AuditExportFormat, AuditExportRequest,
};
use waylode_lib::ledger::{
    append, ledger_path, query_readonly_page, ActorKind, Draft, EventQuery, Outcome,
};

fn init_trusted_repo() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let status = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status_locked()
        .expect("git init");
    assert!(status.success(), "git init failed");
    let repo_str = dir
        .path()
        .canonicalize()
        .expect("canonicalize")
        .to_string_lossy()
        .into_owned();
    let view = waylode_lib::repository_trust::inspect(&repo_str).expect("inspect repo");
    waylode_lib::repository_trust::grant(&repo_str, &view.identity, false).expect("trust repo");
    (dir, repo_str)
}

#[test]
fn on_disk_hash_chain_is_monotonic_and_tamper_fails_cli_verify() {
    common::unmetered_spawns();
    let (_repo_dir, repo_str) = init_trusted_repo();

    for action in ["git.commit", "git.checkout", "git.push"] {
        append(Draft {
            repo_path: repo_str.clone(),
            action: action.into(),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("primary-agent".into()),
            session_id: Some("sess-primary-1".into()),
            task_id: Some("task-primary-1".into()),
            before_ref: Some("aaa111".into()),
            after_ref: Some("bbb222".into()),
            outcome: Some(Outcome::Ok),
            ..Default::default()
        })
        .expect("append event");
    }

    let page = query_readonly_page(
        &repo_str,
        &EventQuery {
            limit: 10,
            ..Default::default()
        },
        1024 * 1024,
    )
    .expect("query events")
    .expect("ledger exists");
    let events = page.events;
    assert_eq!(events.len(), 3);

    let mut ordered = events.clone();
    ordered.sort_by_key(|e| e.chain_seq.unwrap_or(0));
    for (idx, ev) in ordered.iter().enumerate() {
        assert_eq!(ev.chain_seq, Some((idx + 1) as i64));
        assert!(ev.row_sha256.as_ref().is_some_and(|h| h.len() == 64));
        if idx == 0 {
            assert_eq!(ev.prev_sha256.as_deref(), Some("0".repeat(64).as_str()));
        } else {
            assert_eq!(ev.prev_sha256, ordered[idx - 1].row_sha256);
        }
    }

    let ok_check = verify_audit_chain(&repo_str).expect("verify chain");
    assert!(ok_check.valid);
    assert_eq!(ok_check.verified_count, 3);
    assert_eq!(ok_check.head_seq, Some(3));

    let cli_ok = run_audit_cli(
        parse_audit(&[
            OsString::from("verify"),
            OsString::from("--repo"),
            OsString::from(&repo_str),
        ])
        .unwrap(),
    );
    assert_eq!(
        cli_ok, 0,
        "untampered chain must pass `waylode audit verify`"
    );

    // Tamper directly with row 2 in SQLite.
    let db_path = ledger_path(&repo_str);
    let conn = rusqlite::Connection::open(&db_path).expect("open sqlite");
    conn.execute(
        "UPDATE events SET action = 'git.commit.tampered' WHERE chain_seq = 2",
        [],
    )
    .expect("tamper row");
    drop(conn);

    let bad_check = verify_audit_chain(&repo_str).expect("verify tampered chain");
    assert!(!bad_check.valid, "tampered row must fail verification");
    assert!(bad_check.mismatch_reason.is_some());

    let cli_fail = run_audit_cli(
        parse_audit(&[
            OsString::from("verify"),
            OsString::from("--repo"),
            OsString::from(&repo_str),
        ])
        .unwrap(),
    );
    assert_ne!(
        cli_fail, 0,
        "tampered chain must fail `waylode audit verify`"
    );
}

#[test]
fn legacy_v2_database_migrates_to_v3_with_genesis_boundary() {
    common::unmetered_spawns();
    let (_repo_dir, repo_str) = init_trusted_repo();
    let db_path = ledger_path(&repo_str);
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "
            PRAGMA user_version = 2;
            CREATE TABLE events (
                id             INTEGER PRIMARY KEY AUTOINCREMENT,
                ulid           TEXT    NOT NULL UNIQUE,
                ts_utc         TEXT    NOT NULL,
                schema_version INTEGER NOT NULL,
                repo_path      TEXT    NOT NULL,
                worktree_path  TEXT,
                actor_kind     TEXT    NOT NULL,
                actor_id       TEXT,
                session_id     TEXT,
                task_id        TEXT,
                action         TEXT    NOT NULL,
                object         TEXT,
                argv_json      TEXT,
                outcome        TEXT    NOT NULL CHECK (outcome IN ('ok','failed','blocked')),
                verdict_json   TEXT,
                before_ref     TEXT,
                after_ref      TEXT,
                duration_ms    INTEGER,
                detail_json    TEXT
            );
            INSERT INTO events (ulid, ts_utc, schema_version, repo_path, actor_kind, action, outcome)
            VALUES ('01JLEGACY00000000000000001', '2026-01-01T00:00:00.000Z', 1, '/legacy', 'human', 'git.commit', 'ok');
            ",
        )
        .unwrap();
    }

    append(Draft {
        repo_path: repo_str.clone(),
        action: "git.push".into(),
        actor_kind: Some(ActorKind::Human),
        actor_id: Some("dev".into()),
        outcome: Some(Outcome::Ok),
        ..Default::default()
    })
    .expect("append after migration");

    let check = verify_audit_chain(&repo_str).expect("verify migrated chain");
    assert!(check.valid);
    assert_eq!(check.legacy_unchained_count, 1);
    assert_eq!(check.verified_count, 1);
    assert_eq!(check.head_seq, Some(1));
    assert!(check.genesis_event_id.is_some());
}

#[test]
fn local_audit_export_supports_all_five_formats_offline_with_redaction() {
    common::unmetered_spawns();
    let (repo_dir, repo_str) = init_trusted_repo();
    let fake_token = ["ghp_", "123456789012345678901234567890123456"].concat();
    let argv = serde_json::to_string(&["git", "push", fake_token.as_str()]).unwrap();
    let worktree_str = format!("{repo_str}/wt-feature");

    append(Draft {
        repo_path: repo_str.clone(),
        worktree_path: Some(worktree_str.clone()),
        action: "policy.eval".into(),
        actor_kind: Some(ActorKind::Agent),
        actor_id: Some("offline-dev".into()),
        session_id: Some("sess-offline-1".into()),
        task_id: Some("task-offline-1".into()),
        before_ref: Some("deadbeef1".into()),
        after_ref: Some("cafebabe2".into()),
        argv_json: Some(argv),
        verdict_json: Some(r#"{"decision":"allow","rule_id":"r-local"}"#.into()),
        duration_ms: Some(42),
        outcome: Some(Outcome::Ok),
        ..Default::default()
    })
    .expect("append");

    for format in [
        AuditExportFormat::Json,
        AuditExportFormat::Csv,
        AuditExportFormat::Ndjson,
        AuditExportFormat::Ocsf,
        AuditExportFormat::Cef,
    ] {
        let report = build_audit_export(&AuditExportRequest {
            repo_path: repo_str.clone(),
            since_ts: None,
            limit: Some(50),
            format,
        })
        .expect("offline export succeeds");

        assert_eq!(report.event_count, 1);
        assert!(
            !report.content.contains(&fake_token),
            "secret must be redacted in {format:?}"
        );
        assert!(
            report.content.contains("offline-dev")
                && report.content.contains("sess-offline-1")
                && report.content.contains("task-offline-1")
                && report.content.contains("deadbeef1")
                && report.content.contains("cafebabe2")
                && report.content.contains(&worktree_str),
            "attribution fields must be present in {format:?}"
        );

        if format == AuditExportFormat::Csv {
            let header = report.content.lines().next().unwrap();
            for col in [
                "repo_path",
                "worktree_path",
                "verdict_json",
                "before_ref",
                "after_ref",
                "argv_json",
                "duration_ms",
                "chain_seq",
                "prev_sha256",
                "row_sha256",
            ] {
                assert!(header.contains(col), "CSV header missing {col}: {header}");
            }
        }
    }

    // Verify `waylode audit export --format ocsf` CLI works offline.
    let out_file = repo_dir.path().join("primary-export.ocsf.ndjson");
    let export_cmd = parse_audit(&[
        OsString::from("export"),
        OsString::from("--repo"),
        OsString::from(&repo_str),
        OsString::from("--format"),
        OsString::from("ocsf"),
        OsString::from("--output"),
        out_file.as_os_str().to_os_string(),
    ])
    .unwrap();
    assert_eq!(run_audit_cli(export_cmd), 0);
    let exported = std::fs::read_to_string(&out_file).unwrap();
    assert!(exported.contains("\"class_uid\":6003"));
    assert!(exported.contains("offline-dev"));

    // Verify `--output` pointing to the repository ledger itself is rejected without corrupting it.
    let db_path = ledger_path(&repo_str);
    let bad_export_cmd = parse_audit(&[
        OsString::from("export"),
        OsString::from("--repo"),
        OsString::from(&repo_str),
        OsString::from("--format"),
        OsString::from("json"),
        OsString::from("--output"),
        db_path.as_os_str().to_os_string(),
    ])
    .unwrap();
    assert_ne!(
        run_audit_cli(bad_export_cmd),
        0,
        "export must refuse to overwrite its own ledger"
    );
    assert!(
        verify_audit_chain(&repo_str).unwrap().valid,
        "ledger must remain intact after rejected overwrite"
    );
}

#[test]
fn damaged_v3_ledger_missing_chain_columns_fails_verification() {
    common::unmetered_spawns();
    let (_repo_dir, repo_str) = init_trusted_repo();
    let db_path = ledger_path(&repo_str);
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "
            PRAGMA user_version = 3;
            CREATE TABLE events (
                id             INTEGER PRIMARY KEY AUTOINCREMENT,
                ulid           TEXT    NOT NULL UNIQUE,
                ts_utc         TEXT    NOT NULL,
                schema_version INTEGER NOT NULL,
                repo_path      TEXT    NOT NULL,
                worktree_path  TEXT,
                actor_kind     TEXT    NOT NULL,
                actor_id       TEXT,
                session_id     TEXT,
                task_id        TEXT,
                action         TEXT    NOT NULL,
                object         TEXT,
                argv_json      TEXT,
                outcome        TEXT    NOT NULL CHECK (outcome IN ('ok','failed','blocked')),
                verdict_json   TEXT,
                before_ref     TEXT,
                after_ref      TEXT,
                duration_ms    INTEGER,
                detail_json    TEXT
            );
            ",
        )
        .unwrap();
    }

    let check = verify_audit_chain(&repo_str).expect("verify damaged v3 ledger");
    assert!(
        !check.valid,
        "v3 ledger missing hash chain columns must fail verification"
    );
    assert!(check
        .mismatch_reason
        .as_deref()
        .unwrap_or("")
        .contains("missing required hash chain columns"));
}
