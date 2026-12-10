//! Offline zero-network integration tests for Primary Free local hash-chained
//! ledger rows and OCSF / NDJSON / CSV / JSON audit exports.

use sha2::{Digest, Sha256};
use waylode_lib::ledger::audit_export::{
    build_audit_export, AuditExportFormat, AuditExportRequest,
};
use waylode_lib::ledger::{
    append, verify_local_chain_readonly, ActorKind, Draft, Outcome,
};

#[test]
fn primary_offline_local_hash_chained_ocsf_ndjson_csv_and_json_export() {
    let repo = tempfile::tempdir().unwrap();
    let status = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(repo.path())
        .status()
        .unwrap();
    assert!(status.success());
    let repo_str = repo
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let preview = waylode_lib::repository_trust::inspect(&repo_str).unwrap();
    waylode_lib::repository_trust::grant(&repo_str, &preview.identity, false).unwrap();

    let secret = format!("ghp_{}", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8");
    append(Draft {
        repo_path: repo_str.clone(),
        action: "git.commit".into(),
        actor_kind: Some(ActorKind::Human),
        actor_id: Some("alice".into()),
        task_id: Some("TASK-1".into()),
        object: Some(format!("https://{secret}@github.com/org/repo.git")),
        outcome: Some(Outcome::Ok),
        ..Default::default()
    })
    .unwrap();
    append(Draft {
        repo_path: repo_str.clone(),
        action: "git.push".into(),
        actor_kind: Some(ActorKind::Agent),
        actor_id: Some("claude".into()),
        task_id: Some("TASK-2".into()),
        outcome: Some(Outcome::Ok),
        ..Default::default()
    })
    .unwrap();

    // On-disk SQLite hash chain verifies cleanly.
    let (verified_count, head_seq, _head_sha) = verify_local_chain_readonly(&repo_str).unwrap();
    assert_eq!(verified_count, 2);
    assert_eq!(head_seq, 2);

    // JSON export includes chain_seq, prev_sha256, row_sha256, redacts secrets, and has valid SHA-256 digest.
    let json_report = build_audit_export(&AuditExportRequest {
        repo_path: repo_str.clone(),
        since_ts: None,
        limit: Some(100),
        format: AuditExportFormat::Json,
    })
    .unwrap();
    assert_eq!(json_report.event_count, 2);
    assert!(!json_report.content.contains(&secret));
    let expected_sha = hex_lower(&Sha256::digest(json_report.content.as_bytes()));
    assert_eq!(json_report.sha256, expected_sha);
    let parsed: serde_json::Value = serde_json::from_str(&json_report.content).unwrap();
    assert_eq!(parsed["events"][0]["chain_seq"], 1);
    assert_eq!(parsed["events"][1]["chain_seq"], 2);
    assert_eq!(
        parsed["events"][1]["prev_sha256"],
        parsed["events"][0]["row_sha256"]
    );

    // OCSF v1.1.0 export.
    let ocsf_report = build_audit_export(&AuditExportRequest {
        repo_path: repo_str.clone(),
        since_ts: None,
        limit: Some(100),
        format: AuditExportFormat::Ocsf,
    })
    .unwrap();
    let ocsf_lines: Vec<serde_json::Value> = ocsf_report
        .content
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(ocsf_lines.len(), 2);
    assert_eq!(ocsf_lines[0]["metadata"]["version"], "1.1.0");
    assert_eq!(ocsf_lines[0]["class_uid"], 6003);
    assert_eq!(ocsf_lines[0]["unmapped"]["chain_seq"], 1);
    assert!(!ocsf_report.content.contains(&secret));

    // NDJSON export.
    let ndjson_report = build_audit_export(&AuditExportRequest {
        repo_path: repo_str.clone(),
        since_ts: None,
        limit: Some(100),
        format: AuditExportFormat::Ndjson,
    })
    .unwrap();
    assert_eq!(ndjson_report.content.lines().count(), 2);
    assert!(!ndjson_report.content.contains(&secret));

    // CSV export.
    let csv_report = build_audit_export(&AuditExportRequest {
        repo_path: repo_str,
        since_ts: None,
        limit: Some(100),
        format: AuditExportFormat::Csv,
    })
    .unwrap();
    assert!(csv_report.content.starts_with("id,ulid,ts_utc,"));
    assert!(!csv_report.content.contains(&secret));
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}
