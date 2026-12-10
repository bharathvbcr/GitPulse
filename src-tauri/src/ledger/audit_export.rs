//! Offline local ledger audit export (`audit_export`) for Primary GitPulse.
//!
//! Zero-network, zero-sign-in local export supporting JSON, CSV, NDJSON, and
//! OCSF v1.1.0 with on-disk hash-chain fields (`chain_seq`, `prev_sha256`,
//! `row_sha256`), secret redaction via [`crate::ledger::redact::text`], and
//! SHA-256 report digests.

use crate::ipc_error::CommandError;
use crate::ledger::{
    freshness_readonly, query_event_chain_map_readonly, query_readonly_page, redact,
    EventChainRecord, EventQuery, Freshness, LedgerEvent,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const DEFAULT_EXPORT_LIMIT: u32 = 1000;
const MAX_EXPORT_LIMIT: u32 = 5000;
const MAX_EXPORT_READ_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditExportFormat {
    Json,
    Csv,
    Ndjson,
    Ocsf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditExportRequest {
    pub repo_path: String,
    pub since_ts: Option<String>,
    pub limit: Option<u32>,
    pub format: AuditExportFormat,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditExportReport {
    pub repo_path: String,
    pub event_count: usize,
    pub truncated: bool,
    pub freshness: Freshness,
    pub sha256: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize)]
struct RedactedAuditEvent {
    id: i64,
    ulid: String,
    ts_utc: String,
    schema_version: i64,
    repo_path: String,
    worktree_path: Option<String>,
    actor_kind: String,
    actor_id: Option<String>,
    session_id: Option<String>,
    task_id: Option<String>,
    action: String,
    object: Option<String>,
    argv_json: Option<String>,
    outcome: String,
    verdict_json: Option<String>,
    before_ref: Option<String>,
    after_ref: Option<String>,
    duration_ms: Option<i64>,
    detail_json: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    chain_seq: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prev_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    row_sha256: Option<String>,
}

fn redact_opt(value: Option<&str>) -> Option<String> {
    value.map(redact::text)
}

fn redact_event(ev: &LedgerEvent, chain: Option<&EventChainRecord>) -> RedactedAuditEvent {
    RedactedAuditEvent {
        id: ev.id,
        ulid: ev.ulid.clone(),
        ts_utc: ev.ts_utc.clone(),
        schema_version: ev.schema_version,
        repo_path: redact::text(&ev.repo_path),
        worktree_path: redact_opt(ev.worktree_path.as_deref()),
        actor_kind: redact::text(&ev.actor_kind),
        actor_id: redact_opt(ev.actor_id.as_deref()),
        session_id: redact_opt(ev.session_id.as_deref()),
        task_id: redact_opt(ev.task_id.as_deref()),
        action: redact::text(&ev.action),
        object: redact_opt(ev.object.as_deref()),
        argv_json: redact_opt(ev.argv_json.as_deref()),
        outcome: redact::text(&ev.outcome),
        verdict_json: redact_opt(ev.verdict_json.as_deref()),
        before_ref: redact_opt(ev.before_ref.as_deref()),
        after_ref: redact_opt(ev.after_ref.as_deref()),
        duration_ms: ev.duration_ms,
        detail_json: redact_opt(ev.detail_json.as_deref()),
        chain_seq: chain.and_then(|c| c.chain_seq),
        prev_sha256: chain.and_then(|c| c.prev_sha256.clone()),
        row_sha256: chain.and_then(|c| c.row_sha256.clone()),
    }
}

fn csv_cell(raw: &str) -> String {
    let neutralized = if raw.starts_with(['=', '+', '-', '@', '\t', '\r', '\n']) {
        format!("'{raw}")
    } else {
        raw.to_string()
    };
    let escaped = neutralized.replace('"', "\"\"");
    format!("\"{escaped}\"")
}

fn format_csv(events: &[RedactedAuditEvent]) -> String {
    let mut out = String::from(
        "id,ulid,ts_utc,actor_kind,actor_id,session_id,task_id,action,object,outcome,detail_json,chain_seq,prev_sha256,row_sha256\n",
    );
    for ev in events {
        let chain_seq_str = ev.chain_seq.map(|n| n.to_string()).unwrap_or_default();
        let row = [
            ev.id.to_string(),
            csv_cell(&ev.ulid),
            csv_cell(&ev.ts_utc),
            csv_cell(&ev.actor_kind),
            csv_cell(ev.actor_id.as_deref().unwrap_or("")),
            csv_cell(ev.session_id.as_deref().unwrap_or("")),
            csv_cell(ev.task_id.as_deref().unwrap_or("")),
            csv_cell(&ev.action),
            csv_cell(ev.object.as_deref().unwrap_or("")),
            csv_cell(&ev.outcome),
            csv_cell(ev.detail_json.as_deref().unwrap_or("")),
            csv_cell(&chain_seq_str),
            csv_cell(ev.prev_sha256.as_deref().unwrap_or("")),
            csv_cell(ev.row_sha256.as_deref().unwrap_or("")),
        ];
        out.push_str(&row.join(","));
        out.push('\n');
    }
    out
}

fn format_ndjson(events: &[RedactedAuditEvent]) -> Result<String, CommandError> {
    let mut out = String::new();
    for ev in events {
        let line = serde_json::to_string(ev)
            .map_err(|e| CommandError::plain(format!("Could not encode NDJSON audit event: {e}")))?;
        out.push_str(&line);
        out.push('\n');
    }
    Ok(out)
}

fn ocsf_status_id(outcome: &str) -> u8 {
    match outcome {
        "ok" => 1,      // Success
        "failed" => 2,  // Failure
        "blocked" => 2, // Failure / Denied
        _ => 0,         // Unknown
    }
}

fn ocsf_severity_id(outcome: &str) -> u8 {
    match outcome {
        "ok" => 1,      // Informational
        "failed" => 3,  // Medium
        "blocked" => 4, // High
        _ => 0,         // Unknown
    }
}

fn format_ocsf_record(ev: &RedactedAuditEvent) -> serde_json::Value {
    serde_json::json!({
        "class_uid": 6003,
        "class_name": "API Activity",
        "category_uid": 6,
        "category_name": "Application Activity",
        "activity_id": 99,
        "activity_name": ev.action,
        "type_uid": 600399,
        "severity_id": ocsf_severity_id(&ev.outcome),
        "status_id": ocsf_status_id(&ev.outcome),
        "status": ev.outcome,
        "time": ev.ts_utc,
        "metadata": {
            "version": "1.1.0",
            "uid": ev.ulid,
            "product": {
                "name": "GitPulse",
                "vendor_name": "Waylode"
            }
        },
        "actor": {
            "user": {
                "uid": ev.actor_id,
                "type": ev.actor_kind
            },
            "session": {
                "uid": ev.session_id
            }
        },
        "api": {
            "operation": ev.action,
            "response": {
                "message": ev.verdict_json
            }
        },
        "unmapped": {
            "repo_path": ev.repo_path,
            "worktree_path": ev.worktree_path,
            "task_id": ev.task_id,
            "object": ev.object,
            "before_ref": ev.before_ref,
            "after_ref": ev.after_ref,
            "duration_ms": ev.duration_ms,
            "chain_seq": ev.chain_seq,
            "prev_sha256": ev.prev_sha256,
            "row_sha256": ev.row_sha256
        }
    })
}

fn format_ocsf_ndjson(events: &[RedactedAuditEvent]) -> Result<String, CommandError> {
    let mut out = String::new();
    for ev in events {
        let line = serde_json::to_string(&format_ocsf_record(ev))
            .map_err(|e| CommandError::plain(format!("Could not encode OCSF audit event: {e}")))?;
        out.push_str(&line);
        out.push('\n');
    }
    Ok(out)
}

pub fn build_audit_export(req: &AuditExportRequest) -> Result<AuditExportReport, CommandError> {
    let resolved = crate::engine::git_cli::validate_repo(&req.repo_path)?;
    let repo_str = resolved.to_string_lossy().into_owned();

    let limit = req
        .limit
        .unwrap_or(DEFAULT_EXPORT_LIMIT)
        .clamp(1, MAX_EXPORT_LIMIT);
    let query = EventQuery {
        since_ts: req.since_ts.clone(),
        limit,
        descending: false,
        ..Default::default()
    };

    let page = query_readonly_page(&repo_str, &query, MAX_EXPORT_READ_BYTES)
        .map_err(|e| CommandError::plain(format!("Could not read ledger for audit export: {e}")))?;
    let freshness = freshness_readonly(&repo_str);

    let (events, truncated) = match page {
        Some(p) => {
            let ids: Vec<i64> = p.events.iter().map(|e| e.id).collect();
            let chain_map = query_event_chain_map_readonly(&repo_str, &ids).map_err(|e| {
                CommandError::plain(format!("Could not read ledger hash chain: {e}"))
            })?;
            (
                p.events
                    .iter()
                    .map(|ev| redact_event(ev, chain_map.get(&ev.id)))
                    .collect::<Vec<_>>(),
                p.more || p.byte_capped,
            )
        }
        None => (Vec::new(), false),
    };

    let content = match req.format {
        AuditExportFormat::Json => serde_json::to_string_pretty(&serde_json::json!({
            "schema": "gitpulse-audit-export/1",
            "repo_path": redact::text(&repo_str),
            "event_count": events.len(),
            "truncated": truncated,
            "freshness": freshness,
            "events": events,
        }))
        .map_err(|e| CommandError::plain(format!("Could not encode audit export JSON: {e}")))?,
        AuditExportFormat::Csv => format_csv(&events),
        AuditExportFormat::Ndjson => format_ndjson(&events)?,
        AuditExportFormat::Ocsf => format_ocsf_ndjson(&events)?,
    };

    let digest = Sha256::digest(content.as_bytes());
    let sha256 = hex_encode(&digest);

    Ok(AuditExportReport {
        repo_path: repo_str,
        event_count: events.len(),
        truncated,
        freshness,
        sha256,
        content,
    })
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::{append, verify_local_chain_readonly, ActorKind, Draft, Outcome};

    #[test]
    fn primary_offline_local_hash_chained_export_supports_json_csv_ndjson_and_ocsf() {
        let repo = tempfile::tempdir().unwrap();
        crate::test_support::git_in(repo.path(), &["init", "-q"]);
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo
            .path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();

        let secret = format!("ghp_{}", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8");
        append(Draft {
            repo_path: repo_str.clone(),
            action: "git.commit".into(),
            actor_kind: Some(ActorKind::Human),
            actor_id: Some("alice".into()),
            session_id: Some("sess_1".into()),
            task_id: Some("task_42".into()),
            object: Some(format!("https://{secret}@github.com/org/repo.git")),
            outcome: Some(Outcome::Ok),
            before_ref: Some("aaa111".into()),
            after_ref: Some("bbb222".into()),
            detail_json: Some(serde_json::json!({ "token": secret }).to_string()),
            ..Default::default()
        })
        .unwrap();
        append(Draft {
            repo_path: repo_str.clone(),
            action: "git.push".into(),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("claude-code".into()),
            outcome: Some(Outcome::Blocked),
            ..Default::default()
        })
        .unwrap();

        let (verified_count, head_seq, head_hash) = verify_local_chain_readonly(&repo_str).unwrap();
        assert_eq!(verified_count, 2);
        assert_eq!(head_seq, 2);
        assert_eq!(head_hash.len(), 64);

        let json_report = build_audit_export(&AuditExportRequest {
            repo_path: repo_str.clone(),
            since_ts: None,
            limit: Some(100),
            format: AuditExportFormat::Json,
        })
        .unwrap();
        assert_eq!(json_report.event_count, 2);
        assert!(!json_report.content.contains(&secret));
        let parsed: serde_json::Value = serde_json::from_str(&json_report.content).unwrap();
        assert_eq!(parsed["events"][0]["chain_seq"], 1);
        assert_eq!(parsed["events"][1]["chain_seq"], 2);
        assert_eq!(
            parsed["events"][1]["prev_sha256"],
            parsed["events"][0]["row_sha256"]
        );

        let ocsf_report = build_audit_export(&AuditExportRequest {
            repo_path: repo_str.clone(),
            since_ts: None,
            limit: Some(100),
            format: AuditExportFormat::Ocsf,
        })
        .unwrap();
        assert_eq!(ocsf_report.event_count, 2);
        assert!(!ocsf_report.content.contains(&secret));
        let ocsf_lines: Vec<serde_json::Value> = ocsf_report
            .content
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(ocsf_lines.len(), 2);
        assert_eq!(ocsf_lines[0]["class_uid"], 6003);
        assert_eq!(ocsf_lines[0]["metadata"]["version"], "1.1.0");
        assert_eq!(ocsf_lines[0]["unmapped"]["chain_seq"], 1);
        assert_eq!(ocsf_lines[1]["severity_id"], 4);

        let ndjson_report = build_audit_export(&AuditExportRequest {
            repo_path: repo_str.clone(),
            since_ts: None,
            limit: Some(100),
            format: AuditExportFormat::Ndjson,
        })
        .unwrap();
        assert_eq!(ndjson_report.content.lines().count(), 2);

        let csv_report = build_audit_export(&AuditExportRequest {
            repo_path: repo_str,
            since_ts: None,
            limit: Some(100),
            format: AuditExportFormat::Csv,
        })
        .unwrap();
        assert!(csv_report
            .content
            .starts_with("id,ulid,ts_utc,actor_kind,actor_id,session_id,task_id,action,object,outcome,detail_json,chain_seq,prev_sha256,row_sha256\n"));
        assert!(!csv_report.content.contains(&secret));
    }
}
