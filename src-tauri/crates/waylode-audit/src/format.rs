//! Local audit export formatters: JSON, CSV, NDJSON, OCSF, and CEF.

use crate::chain::sha256_hex;
use crate::redact::RedactedAuditEvent;
use serde::{Deserialize, Serialize};

/// Supported local audit export formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditExportFormat {
    Json,
    Csv,
    Ndjson,
    Ocsf,
    Cef,
}

impl AuditExportFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Csv => "csv",
            Self::Ndjson => "ndjson",
            Self::Ocsf => "ocsf",
            Self::Cef => "cef",
        }
    }

    pub fn file_extension(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Csv => "csv",
            Self::Ndjson | Self::Ocsf => "ndjson",
            Self::Cef => "cef",
        }
    }

    pub fn parse_str(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "json" => Ok(Self::Json),
            "csv" => Ok(Self::Csv),
            "ndjson" | "jsonl" => Ok(Self::Ndjson),
            "ocsf" => Ok(Self::Ocsf),
            "cef" => Ok(Self::Cef),
            other => Err(format!(
                "unsupported audit export format '{other}' (expected json, csv, ndjson, ocsf, or cef)"
            )),
        }
    }
}

/// Request payload for generating a local audit export.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditExportRequest {
    pub repo_path: String,
    pub since_ts: Option<String>,
    pub limit: Option<u32>,
    pub format: AuditExportFormat,
}

/// Formatted local audit payload paired with its lowercase hex SHA-256 digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormattedAuditExport {
    pub content: String,
    pub sha256: String,
}

fn csv_cell(raw: &str) -> String {
    // Prefix leading formula characters (OWASP CSV injection) so spreadsheet
    // tools never execute cells.
    let neutralized = if raw.starts_with(['=', '+', '-', '@', '\t', '\r', '\n']) {
        format!("'{raw}")
    } else {
        raw.to_string()
    };
    let escaped = neutralized.replace('"', "\"\"");
    format!("\"{escaped}\"")
}

/// Formats redacted events as an RFC 4180 CSV document with OWASP formula neutralization.
pub fn format_csv(events: &[RedactedAuditEvent]) -> String {
    let mut out = String::from(
        "id,ulid,ts_utc,actor_kind,actor_id,session_id,task_id,action,object,argv_json,outcome,verdict_json,before_ref,after_ref,duration_ms,detail_json,chain_seq,prev_sha256,row_sha256\n",
    );
    for ev in events {
        let duration_str = ev.duration_ms.map(|d| d.to_string()).unwrap_or_default();
        let seq_str = ev.chain_seq.map(|s| s.to_string()).unwrap_or_default();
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
            csv_cell(&duration_str),
            csv_cell(ev.detail_json.as_deref().unwrap_or("")),
            csv_cell(&seq_str),
            csv_cell(ev.prev_sha256.as_deref().unwrap_or("")),
            csv_cell(ev.row_sha256.as_deref().unwrap_or("")),
        ];
        out.push_str(&row.join(","));
        out.push('\n');
    }
    out
}

/// Formats redacted events as a pretty-printed `gitpulse-audit-export/1` JSON envelope.
pub fn format_json<F: Serialize>(
    redacted_repo_path: &str,
    truncated: bool,
    freshness: &F,
    events: &[RedactedAuditEvent],
) -> Result<String, String> {
    serde_json::to_string_pretty(&serde_json::json!({
        "schema": "gitpulse-audit-export/1",
        "repo_path": redacted_repo_path,
        "event_count": events.len(),
        "truncated": truncated,
        "freshness": freshness,
        "events": events,
    }))
    .map_err(|e| format!("Could not encode audit export JSON: {e}"))
}

/// Formats redacted events as newline-delimited JSON (NDJSON).
pub fn format_ndjson(events: &[RedactedAuditEvent]) -> Result<String, String> {
    let mut out = String::new();
    for ev in events {
        let line =
            serde_json::to_string(ev).map_err(|e| format!("Could not encode audit NDJSON: {e}"))?;
        out.push_str(&line);
        out.push('\n');
    }
    Ok(out)
}

fn ocsf_status_id(outcome: &str) -> u32 {
    match outcome {
        "ok" => 1,
        "failed" | "blocked" => 2,
        _ => 0,
    }
}

fn ocsf_severity_id(outcome: &str) -> u32 {
    match outcome {
        "blocked" => 4,
        "failed" => 3,
        _ => 1,
    }
}

fn cef_severity(outcome: &str) -> u8 {
    match outcome {
        "blocked" => 7,
        "failed" => 5,
        _ => 2,
    }
}

/// Formats redacted events as OCSF 1.1.0 API Activity (class_uid 6003) NDJSON records.
pub fn format_ocsf(events: &[RedactedAuditEvent]) -> Result<String, String> {
    let mut out = String::new();
    for ev in events {
        let record = serde_json::json!({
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
                    "name": "Waylode",
                    "vendor_name": "GitPulse"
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
                    "message": ev.outcome
                }
            },
            "unmapped": {
                "id": ev.id,
                "repo_path": ev.repo_path,
                "worktree_path": ev.worktree_path,
                "task_id": ev.task_id,
                "object": ev.object,
                "argv_json": ev.argv_json,
                "verdict_json": ev.verdict_json,
                "before_ref": ev.before_ref,
                "after_ref": ev.after_ref,
                "duration_ms": ev.duration_ms,
                "detail_json": ev.detail_json,
                "chain_seq": ev.chain_seq,
                "prev_sha256": ev.prev_sha256,
                "row_sha256": ev.row_sha256
            }
        });
        let line = serde_json::to_string(&record)
            .map_err(|e| format!("Could not encode OCSF audit event: {e}"))?;
        out.push_str(&line);
        out.push('\n');
    }
    Ok(out)
}

fn cef_escape_header(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('|', "\\|")
        .replace(['\n', '\r'], " ")
}

fn cef_escape_ext(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('=', "\\=")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

fn push_cef_ext(exts: &mut Vec<String>, key: &str, value: Option<&str>) {
    if let Some(val) = value {
        if !val.is_empty() {
            exts.push(format!("{key}={}", cef_escape_ext(val)));
        }
    }
}

/// Formats redacted events as Common Event Format (CEF:0) lines.
pub fn format_cef(events: &[RedactedAuditEvent]) -> String {
    let mut out = String::new();
    for ev in events {
        let sig = cef_escape_header(&ev.action);
        let sev = cef_severity(&ev.outcome);
        let mut exts = Vec::new();
        push_cef_ext(&mut exts, "externalId", Some(&ev.ulid));
        push_cef_ext(&mut exts, "rt", Some(&ev.ts_utc));
        push_cef_ext(&mut exts, "suid", Some(&ev.actor_kind));
        push_cef_ext(&mut exts, "suser", ev.actor_id.as_deref());
        push_cef_ext(&mut exts, "outcome", Some(&ev.outcome));
        push_cef_ext(&mut exts, "fname", ev.object.as_deref());
        push_cef_ext(&mut exts, "msg", ev.argv_json.as_deref());
        if ev.session_id.is_some() {
            push_cef_ext(&mut exts, "cs1Label", Some("session_id"));
            push_cef_ext(&mut exts, "cs1", ev.session_id.as_deref());
        }
        if ev.task_id.is_some() {
            push_cef_ext(&mut exts, "cs2Label", Some("task_id"));
            push_cef_ext(&mut exts, "cs2", ev.task_id.as_deref());
        }
        if ev.verdict_json.is_some() {
            push_cef_ext(&mut exts, "cs3Label", Some("verdict_json"));
            push_cef_ext(&mut exts, "cs3", ev.verdict_json.as_deref());
        }
        if ev.before_ref.is_some() {
            push_cef_ext(&mut exts, "cs4Label", Some("before_ref"));
            push_cef_ext(&mut exts, "cs4", ev.before_ref.as_deref());
        }
        if ev.after_ref.is_some() {
            push_cef_ext(&mut exts, "cs5Label", Some("after_ref"));
            push_cef_ext(&mut exts, "cs5", ev.after_ref.as_deref());
        }
        if ev.row_sha256.is_some() {
            push_cef_ext(&mut exts, "cs6Label", Some("row_sha256"));
            push_cef_ext(&mut exts, "cs6", ev.row_sha256.as_deref());
        }
        push_cef_ext(&mut exts, "fileHash", ev.prev_sha256.as_deref());
        if let Some(dur) = ev.duration_ms {
            let s = dur.to_string();
            push_cef_ext(&mut exts, "cn1Label", Some("duration_ms"));
            push_cef_ext(&mut exts, "cn1", Some(&s));
        }
        if let Some(seq) = ev.chain_seq {
            let s = seq.to_string();
            push_cef_ext(&mut exts, "cn2Label", Some("chain_seq"));
            push_cef_ext(&mut exts, "cn2", Some(&s));
        }
        out.push_str(&format!(
            "CEF:0|Waylode|GitPulse|1.0|{sig}|{sig}|{sev}|{}\n",
            exts.join(" ")
        ));
    }
    out
}

/// Formats redacted events into the requested [`AuditExportFormat`] and computes the SHA-256 digest.
pub fn format_export<F: Serialize>(
    format: AuditExportFormat,
    redacted_repo_path: &str,
    truncated: bool,
    freshness: &F,
    events: &[RedactedAuditEvent],
) -> Result<FormattedAuditExport, String> {
    let content = match format {
        AuditExportFormat::Json => format_json(redacted_repo_path, truncated, freshness, events)?,
        AuditExportFormat::Csv => format_csv(events),
        AuditExportFormat::Ndjson => format_ndjson(events)?,
        AuditExportFormat::Ocsf => format_ocsf(events)?,
        AuditExportFormat::Cef => format_cef(events),
    };
    let sha256 = sha256_hex(content.as_bytes());
    Ok(FormattedAuditExport { content, sha256 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_redacted() -> RedactedAuditEvent {
        RedactedAuditEvent {
            id: 7,
            ulid: "01TESTULID".into(),
            ts_utc: "2026-12-13T18:00:00.000Z".into(),
            schema_version: 1,
            repo_path: "/tmp/repo".into(),
            worktree_path: None,
            actor_kind: "agent".into(),
            actor_id: Some("waylode-mcp".into()),
            session_id: Some("sess-1".into()),
            task_id: None,
            action: "mcp.waylode_status".into(),
            object: Some("=CMD()".into()),
            argv_json: None,
            outcome: "blocked".into(),
            verdict_json: None,
            before_ref: None,
            after_ref: None,
            duration_ms: Some(42),
            detail_json: None,
            chain_seq: Some(1),
            prev_sha256: Some("0".repeat(64)),
            row_sha256: Some("f".repeat(64)),
        }
    }

    #[test]
    fn formats_all_five_local_formats_with_valid_sha256() {
        let ev = sample_redacted();
        let freshness = serde_json::json!({ "stale": false });

        for fmt in [
            AuditExportFormat::Json,
            AuditExportFormat::Csv,
            AuditExportFormat::Ndjson,
            AuditExportFormat::Ocsf,
            AuditExportFormat::Cef,
        ] {
            let out = format_export(fmt, "/tmp/repo", false, &freshness, &[ev.clone()])
                .expect("format succeeds");
            assert_eq!(out.sha256.len(), 64);
            assert_eq!(out.sha256, sha256_hex(out.content.as_bytes()));
            assert!(!out.content.is_empty());
        }

        let csv = format_csv(&[ev.clone()]);
        assert!(
            csv.contains("\"'=CMD()\""),
            "CSV must neutralize leading formula characters"
        );
        let cef = format_cef(&[ev]);
        assert!(cef.starts_with("CEF:0|Waylode|GitPulse|1.0|mcp.waylode_status|"));
        assert!(cef.contains("cn2=1"));
    }
}
