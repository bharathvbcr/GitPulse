//! Integration tests for append-only `event_chain` tamper detection and
//! offline local audit export (`json`, `csv`, `ocsf`, `cef`, `ndjson`).

mod common;

use std::process::Command;
use waylode_lib::ledger::audit_export::{
    build_audit_export, AuditExportFormat, AuditExportRequest,
};
use waylode_lib::ledger::event_chain::verify_event_chain;
use waylode_lib::ledger::{append, ActorKind, Draft, Outcome};

fn init_temp_repo() -> (tempfile::TempDir, String) {
    let repo = tempfile::tempdir().unwrap();
    let status = Command::new("git")
        .args(["init", "-q"])
        .current_dir(repo.path())
        .status()
        .unwrap();
    assert!(status.success(), "git init failed");
    common::trust_repo(repo.path());
    let repo_str = repo
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    (repo, repo_str)
}

#[test]
fn event_chain_tamper_detection_and_offline_audit_export() {
    let (_repo, repo_str) = init_temp_repo();
    let secret = format!("ghp_{}", "G1p2U3l4S5e6S7e8C9r0E1t2T3o4K5e6N7v8");

    for (action, before_ref, after_ref) in [
        ("git.commit", "aaa111", "bbb222"),
        ("git.push", "bbb222", "ccc333"),
    ] {
        append(Draft {
            repo_path: repo_str.clone(),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("agent-core".into()),
            session_id: Some("sess-core-1".into()),
            task_id: Some("task-core-7".into()),
            action: action.into(),
            object: Some("src/main.rs".into()),
            argv_json: Some(serde_json::json!(["git", "commit", "-m", secret]).to_string()),
            outcome: Some(Outcome::Ok),
            verdict_json: Some(serde_json::json!({"decision": "allow"}).to_string()),
            before_ref: Some(before_ref.into()),
            after_ref: Some(after_ref.into()),
            duration_ms: Some(45),
            ..Default::default()
        })
        .unwrap();
    }

    let ok = verify_event_chain(&repo_str).unwrap();
    assert!(ok.valid);
    assert_eq!(ok.verified_rows, 2);
    assert_eq!(ok.head_seq, 2);

    // Offline local audit export across all 5 formats with full attribution + redaction.
    for fmt in [
        AuditExportFormat::Json,
        AuditExportFormat::Csv,
        AuditExportFormat::Ocsf,
        AuditExportFormat::Cef,
        AuditExportFormat::Ndjson,
    ] {
        let report = build_audit_export(&AuditExportRequest {
            repo_path: repo_str.clone(),
            since_ts: None,
            limit: Some(50),
            format: fmt,
        })
        .unwrap();
        assert_eq!(report.event_count, 2);
        assert_eq!(report.sha256.len(), 64);
        assert!(
            !report.content.contains(&secret),
            "secret leaked in {fmt:?}"
        );
        assert!(
            report.content.contains("agent-core"),
            "actor_id missing in {fmt:?}"
        );
        assert!(
            report.content.contains("sess-core-1"),
            "session_id missing in {fmt:?}"
        );
        assert!(
            report.content.contains("task-core-7"),
            "task_id missing in {fmt:?}"
        );
        assert!(
            report.content.contains("aaa111"),
            "before_ref missing in {fmt:?}"
        );
        assert!(
            report.content.contains("bbb222"),
            "after_ref missing in {fmt:?}"
        );
    }

    // Tamper with one column in row 1 and verify deterministic failure.
    let db_path = std::path::Path::new(&repo_str)
        .join(".devcouncil")
        .join("ledger.sqlite");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute(
        "UPDATE events SET action = 'git.reset' WHERE id = (SELECT event_id FROM event_chain WHERE chain_seq = 1)",
        [],
    )
    .unwrap();
    drop(conn);

    let tampered = verify_event_chain(&repo_str).unwrap();
    assert!(!tampered.valid);
    assert_eq!(tampered.mismatch.unwrap().chain_seq, 1);
}
