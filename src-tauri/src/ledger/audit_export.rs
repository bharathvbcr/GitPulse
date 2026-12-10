//! Local ledger audit export (`audit_export`) for Waylode Primary.
//!
//! Runs completely offline on the Free tier (zero network I/O, zero sign-in).
//! Reads `.devcouncil/ledger.sqlite` strictly through [`crate::ledger::query_readonly_page`]
//! and [`crate::ledger::freshness_readonly`], re-redacts every string field through
//! [`crate::ledger::redact::text`] before formatting, and outputs JSON, CSV, OCSF,
//! CEF, or NDJSON with full attribution fields and a SHA-256 content digest.

use crate::ipc_error::CommandError;
use crate::ledger::event_chain::EventChainEntry;
use crate::ledger::{
    freshness_readonly, query_readonly_page, redact, EventQuery, Freshness, LedgerEvent,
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
    Ocsf,
    Cef,
    Ndjson,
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
pub struct RedactedAuditEvent {
    pub id: i64,
    pub ulid: String,
    pub ts_utc: String,
    pub schema_version: i64,
    pub repo_path: String,
    pub worktree_path: Option<String>,
    pub actor_kind: String,
    pub actor_id: Option<String>,
    pub session_id: Option<String>,
    pub task_id: Option<String>,
    pub action: String,
    pub object: Option<String>,
    pub argv_json: Option<String>,
    pub outcome: String,
    pub verdict_json: Option<String>,
    pub before_ref: Option<String>,
    pub after_ref: Option<String>,
    pub duration_ms: Option<i64>,
    pub detail_json: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chain_seq: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prev_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub row_sha256: Option<String>,
}

fn redact_opt(value: Option<&str>) -> Option<String> {
    value.map(redact::text)
}

pub fn redact_event_with_chain(
    ev: &LedgerEvent,
    chain: Option<&EventChainEntry>,
) -> RedactedAuditEvent {
    RedactedAuditEvent {
        id: ev.id,
        ulid: redact::text(&ev.ulid),
        ts_utc: redact::text(&ev.ts_utc),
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
        chain_seq: chain.map(|c| c.chain_seq),
        prev_sha256: chain.map(|c| c.prev_sha256.clone()),
        row_sha256: chain.map(|c| c.row_sha256.clone()),
    }
}

fn redact_event(ev: &LedgerEvent) -> RedactedAuditEvent {
    redact_event_with_chain(ev, None)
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
        "id,ulid,ts_utc,actor_kind,actor_id,session_id,task_id,action,object,argv_json,outcome,verdict_json,before_ref,after_ref,duration_ms,detail_json\n",
    );
    for ev in events {
        let duration = ev.duration_ms.map(|ms| ms.to_string()).unwrap_or_default();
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
            csv_cell(ev.argv_json.as_deref().unwrap_or("")),
            csv_cell(&ev.outcome),
            csv_cell(ev.verdict_json.as_deref().unwrap_or("")),
            csv_cell(ev.before_ref.as_deref().unwrap_or("")),
            csv_cell(ev.after_ref.as_deref().unwrap_or("")),
            duration,
            csv_cell(ev.detail_json.as_deref().unwrap_or("")),
        ];
        out.push_str(&row.join(","));
        out.push('\n');
    }
    out
}

/// Formats one redacted event as an OCSF v1.1.0 API Activity JSON object.
pub fn format_ocsf_event(ev: &RedactedAuditEvent) -> serde_json::Value {
    let (severity_id, status_id) = match ev.outcome.as_str() {
        "ok" => (1, 1),
        "failed" => (3, 2),
        "blocked" => (4, 2),
        _ => (0, 0),
    };
    serde_json::json!({
        "class_uid": 6003,
        "class_name": "API Activity",
        "category_uid": 6,
        "category_name": "Application Activity",
        "activity_id": 99,
        "activity_name": ev.action,
        "severity_id": severity_id,
        "status_id": status_id,
        "status": ev.outcome,
        "time": ev.ts_utc,
        "duration": ev.duration_ms,
        "metadata": {
            "version": "1.1.0",
            "product": {
                "name": "Waylode",
                "vendor_name": "GitPulse",
            },
            "uid": ev.ulid,
            "log_name": "waylode.ledger",
        },
        "actor": {
            "user": {
                "uid": ev.actor_id,
                "type": ev.actor_kind,
            },
            "session": {
                "uid": ev.session_id,
            },
        },
        "api": {
            "operation": ev.action,
            "request": {
                "data": ev.argv_json,
            },
        },
        "resources": [{
            "name": ev.object,
            "uid": ev.repo_path,
        }],
        "unmapped": {
            "event_id": ev.id,
            "repo_path": ev.repo_path,
            "worktree_path": ev.worktree_path,
            "actor_id": ev.actor_id,
            "session_id": ev.session_id,
            "task_id": ev.task_id,
            "verdict_json": ev.verdict_json,
            "before_ref": ev.before_ref,
            "after_ref": ev.after_ref,
            "argv_json": ev.argv_json,
            "duration_ms": ev.duration_ms,
            "detail_json": ev.detail_json,
            "chain_seq": ev.chain_seq,
            "prev_sha256": ev.prev_sha256,
            "row_sha256": ev.row_sha256,
        },
    })
}

/// Formats redacted events as OCSF NDJSON (one JSON object per line).
pub fn format_ocsf_ndjson(events: &[RedactedAuditEvent]) -> Result<String, CommandError> {
    let mut out = String::new();
    for ev in events {
        let line = serde_json::to_string(&format_ocsf_event(ev))
            .map_err(|e| CommandError::plain(format!("Could not encode OCSF event: {e}")))?;
        out.push_str(&line);
        out.push('\n');
    }
    Ok(out)
}

fn cef_escape_header(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('|', "\\|")
        .replace(['\r', '\n'], " ")
}

fn cef_escape_ext(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('=', "\\=")
        .replace('\r', "\\r")
        .replace('\n', "\\n")
}

/// Formats one redacted event as a single CEF:0 line with full attribution fields.
pub fn format_cef_event(ev: &RedactedAuditEvent) -> String {
    let severity = match ev.outcome.as_str() {
        "ok" => 3,
        "failed" => 6,
        "blocked" => 8,
        _ => 1,
    };
    let mut ext = vec![
        format!("rt={}", cef_escape_ext(&ev.ts_utc)),
        format!("externalId={}", cef_escape_ext(&ev.ulid)),
        format!("outcome={}", cef_escape_ext(&ev.outcome)),
        format!("act={}", cef_escape_ext(&ev.action)),
        format!("cs1Label=actor_kind cs1={}", cef_escape_ext(&ev.actor_kind)),
        format!(
            "suser={}",
            cef_escape_ext(ev.actor_id.as_deref().unwrap_or(""))
        ),
        format!(
            "cs2Label=session_id cs2={}",
            cef_escape_ext(ev.session_id.as_deref().unwrap_or(""))
        ),
        format!(
            "cs3Label=task_id cs3={}",
            cef_escape_ext(ev.task_id.as_deref().unwrap_or(""))
        ),
        format!(
            "cs4Label=before_ref cs4={}",
            cef_escape_ext(ev.before_ref.as_deref().unwrap_or(""))
        ),
        format!(
            "cs5Label=after_ref cs5={}",
            cef_escape_ext(ev.after_ref.as_deref().unwrap_or(""))
        ),
        format!(
            "cs6Label=verdict_json cs6={}",
            cef_escape_ext(ev.verdict_json.as_deref().unwrap_or(""))
        ),
        format!(
            "flexString1Label=argv_json flexString1={}",
            cef_escape_ext(ev.argv_json.as_deref().unwrap_or(""))
        ),
        format!(
            "fname={}",
            cef_escape_ext(ev.object.as_deref().unwrap_or(""))
        ),
        format!(
            "deviceCustomString1Label=repo_path deviceCustomString1={}",
            cef_escape_ext(&ev.repo_path)
        ),
    ];
    if let Some(ms) = ev.duration_ms {
        ext.push(format!("cn1Label=duration_ms cn1={ms}"));
    }
    if let Some(seq) = ev.chain_seq {
        ext.push(format!("cn2Label=chain_seq cn2={seq}"));
    }
    if let Some(prev) = ev.prev_sha256.as_deref() {
        ext.push(format!("prevSha256={}", cef_escape_ext(prev)));
    }
    if let Some(row_sha) = ev.row_sha256.as_deref() {
        ext.push(format!("rowSha256={}", cef_escape_ext(row_sha)));
    }
    format!(
        "CEF:0|GitPulse|Waylode|1.0|{}|{}|{}|{}",
        cef_escape_header(&ev.action),
        cef_escape_header(&ev.action),
        severity,
        ext.join(" ")
    )
}

/// Formats redacted events as newline-delimited CEF:0 records.
pub fn format_cef(events: &[RedactedAuditEvent]) -> String {
    let mut out = String::new();
    for ev in events {
        out.push_str(&format_cef_event(ev));
        out.push('\n');
    }
    out
}

/// Formats redacted events as plain NDJSON (one JSON object per line).
pub fn format_ndjson(events: &[RedactedAuditEvent]) -> Result<String, CommandError> {
    let mut out = String::new();
    for ev in events {
        let line = serde_json::to_string(ev)
            .map_err(|e| CommandError::plain(format!("Could not encode NDJSON event: {e}")))?;
        out.push_str(&line);
        out.push('\n');
    }
    Ok(out)
}

/// Builds a redacted local audit export report in JSON, CSV, OCSF, CEF, or NDJSON.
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
        Some(p) => (
            p.events.iter().map(redact_event).collect::<Vec<_>>(),
            p.more || p.byte_capped,
        ),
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
        AuditExportFormat::Ocsf => format_ocsf_ndjson(&events)?,
        AuditExportFormat::Cef => format_cef(&events),
        AuditExportFormat::Ndjson => format_ndjson(&events)?,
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
    use crate::ledger::{append, ActorKind, Draft, Outcome};

    #[test]
    fn local_export_supports_ocsf_cef_ndjson_csv_and_redacts_secrets_with_full_attribution() {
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
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("agent-alice".into()),
            session_id: Some("sess-42".into()),
            task_id: Some("task-99".into()),
            action: "git.commit".into(),
            object: Some("src/lib.rs".into()),
            argv_json: Some(serde_json::json!(["git", "commit", "-m", secret]).to_string()),
            outcome: Some(Outcome::Ok),
            verdict_json: Some(serde_json::json!({"decision": "allow"}).to_string()),
            before_ref: Some("1111111".into()),
            after_ref: Some("2222222".into()),
            duration_ms: Some(123),
            ..Default::default()
        })
        .unwrap();

        for format in [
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
                format,
            })
            .unwrap();
            assert_eq!(report.event_count, 1);
            assert!(
                !report.content.contains(&secret),
                "{format:?} leaked secret"
            );
            for expected in [
                "agent-alice",
                "sess-42",
                "task-99",
                "allow",
                "1111111",
                "2222222",
                "123",
            ] {
                assert!(
                    report.content.contains(expected),
                    "{format:?} missing attribution field {expected}: {}",
                    report.content
                );
            }
        }
    }
}
