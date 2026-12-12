//! Local offline ledger audit export (`audit_export`) for Waylode Primary.
//!
//! Runs strictly offline without sign-in or network calls:
//! - Reads `.devcouncil/ledger.sqlite` strictly through
//!   [`crate::ledger::query_readonly_page`] and [`crate::ledger::freshness_readonly`].
//! - Re-redacts every exported string field through [`crate::ledger::redact::text`]
//!   before formatting JSON, CSV, NDJSON, OCSF, or CEF.
//! - Includes per-event SHA-256 hash chain proofs (`chain_seq`, `prev_sha256`, `row_sha256`).
//! - Neutralizes leading CSV formula characters (`=`, `+`, `-`, `@`, `\t`, `\r`, `\n`)
//!   to prevent spreadsheet formula injection.
//! - Paired with [`crate::commands::export::ExportKind::AuditExport`] and
//!   [`crate::commands::export::ExportKind::AuditExportCsv`] so the webview never
//!   picks an arbitrary filesystem write path.

use crate::ipc_error::CommandError;
use crate::ledger::{
    freshness_readonly, query_readonly_page, redact, verify_local_chain, EventQuery, Freshness,
    LedgerEvent, LocalChainVerification,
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

fn redact_event(ev: &LedgerEvent) -> RedactedAuditEvent {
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
        chain_seq: ev.chain_seq,
        prev_sha256: ev.prev_sha256.clone(),
        row_sha256: ev.row_sha256.clone(),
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
        "id,ulid,ts_utc,repo_path,worktree_path,actor_kind,actor_id,session_id,task_id,action,object,argv_json,outcome,verdict_json,before_ref,after_ref,duration_ms,detail_json,chain_seq,prev_sha256,row_sha256\n",
    );
    for ev in events {
        let duration_str = ev.duration_ms.map(|d| d.to_string()).unwrap_or_default();
        let seq_str = ev.chain_seq.map(|s| s.to_string()).unwrap_or_default();
        let row = [
            ev.id.to_string(),
            csv_cell(&ev.ulid),
            csv_cell(&ev.ts_utc),
            csv_cell(&ev.repo_path),
            csv_cell(ev.worktree_path.as_deref().unwrap_or("")),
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

fn format_ndjson(events: &[RedactedAuditEvent]) -> Result<String, CommandError> {
    let mut out = String::new();
    for ev in events {
        let line = serde_json::to_string(ev)
            .map_err(|e| CommandError::plain(format!("Could not encode audit NDJSON: {e}")))?;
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

fn format_ocsf(events: &[RedactedAuditEvent]) -> Result<String, CommandError> {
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
            .map_err(|e| CommandError::plain(format!("Could not encode OCSF audit event: {e}")))?;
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

fn format_cef(events: &[RedactedAuditEvent]) -> String {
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
        push_cef_ext(&mut exts, "filePath", Some(&ev.repo_path));
        push_cef_ext(&mut exts, "oldFilePath", ev.worktree_path.as_deref());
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

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Builds a redacted, offline local audit export in JSON, CSV, NDJSON, OCSF, or CEF.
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
        AuditExportFormat::Ndjson => format_ndjson(&events)?,
        AuditExportFormat::Ocsf => format_ocsf(&events)?,
        AuditExportFormat::Cef => format_cef(&events),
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

/// Offline verification of a repository's local SQLite hash chain.
pub fn verify_audit_chain(repo_path: &str) -> Result<LocalChainVerification, CommandError> {
    let resolved = crate::engine::git_cli::validate_repo(repo_path)?;
    let repo_str = resolved.to_string_lossy().into_owned();
    verify_local_chain(&repo_str)
        .map_err(|e| CommandError::plain(format!("Could not verify local audit chain: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::{append, ledger_path, ActorKind, Draft, Outcome};
    use crate::procguard::LockedSpawn;

    #[test]
    fn primary_local_audit_export_supports_all_siem_formats_and_verifies_hash_chain() {
        let repo = tempfile::tempdir().unwrap();
        crate::test_support::git_in(repo.path(), &["init", "-q"]);
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo
            .path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();

        let secret = format!("ghp_{}", "P9o8N7m6L5k4J3i2H1g0F9e8D7c6B5a4Z3y2");
        append(Draft {
            repo_path: repo_str.clone(),
            action: "git.push".into(),
            actor_kind: Some(ActorKind::Human),
            actor_id: Some("alice".into()),
            session_id: Some("sess_primary_1".into()),
            task_id: Some("task_primary_1".into()),
            object: Some(format!("https://{secret}@github.com/org/repo.git")),
            argv_json: Some(serde_json::json!(["git", "push", "origin", "main"]).to_string()),
            outcome: Some(Outcome::Ok),
            verdict_json: Some(serde_json::json!({"status":"allowed","checked":true}).to_string()),
            before_ref: Some("aaa111".into()),
            after_ref: Some("bbb222".into()),
            duration_ms: Some(42),
            ..Default::default()
        })
        .unwrap();

        for fmt in [
            AuditExportFormat::Json,
            AuditExportFormat::Csv,
            AuditExportFormat::Ndjson,
            AuditExportFormat::Ocsf,
            AuditExportFormat::Cef,
        ] {
            let report = build_audit_export(&AuditExportRequest {
                repo_path: repo_str.clone(),
                since_ts: None,
                limit: Some(100),
                format: fmt,
            })
            .unwrap();
            assert_eq!(report.event_count, 1);
            assert!(
                !report.content.contains(&secret),
                "secret leaked in {fmt:?}"
            );
            assert!(
                report.content.contains("alice"),
                "actor_id missing in {fmt:?}"
            );
            assert!(
                report.content.contains("sess_primary_1"),
                "session_id missing in {fmt:?}"
            );
            assert!(
                report.content.contains("task_primary_1"),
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

        let verified = verify_audit_chain(&repo_str).unwrap();
        assert!(verified.valid);
        assert_eq!(verified.verified_count, 1);
        assert_eq!(verified.head_seq, Some(1));

        // Tamper with the stored row and confirm verification fails.
        let conn = rusqlite::Connection::open(ledger_path(&repo_str)).unwrap();
        conn.execute(
            "UPDATE events SET outcome = 'blocked' WHERE chain_seq = 1",
            [],
        )
        .unwrap();
        drop(conn);
        let tampered = verify_audit_chain(&repo_str).unwrap();
        assert!(!tampered.valid);
        assert!(tampered
            .mismatch_reason
            .as_deref()
            .unwrap_or("")
            .contains("tampered"));
    }

    fn init_temp_repo() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        let status = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(dir.path())
            .status_locked()
            .expect("git init");
        assert!(status.success());
        // Exporting is a repository command, so the repository must be trusted.
        crate::test_support::trust_repo(dir.path());
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        (dir, repo_str)
    }

    #[test]
    fn local_json_and_csv_export_work_offline_and_redact_secrets_and_formulas() {
        let (_dir, repo_str) = init_temp_repo();

        let secret = format!("ghp_{}", "1234567890abcdefghijklmnopqrstuvwxyz");
        append(Draft {
            repo_path: repo_str.clone(),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("=cmd|' /C calc'!A0".into()),
            action: "policy.check".into(),
            object: Some("src/main.rs".into()),
            outcome: Some(Outcome::Ok),
            detail_json: Some(
                serde_json::json!({
                    "note": secret,
                    "formula": "+SUM(A1:A2)"
                })
                .to_string(),
            ),
            ..Default::default()
        })
        .expect("append ledger event");

        let json_report = build_audit_export(&AuditExportRequest {
            repo_path: repo_str.clone(),
            since_ts: None,
            limit: Some(50),
            format: AuditExportFormat::Json,
        })
        .expect("json export");

        assert_eq!(json_report.event_count, 1);
        assert!(!json_report.truncated);
        assert_eq!(json_report.sha256.len(), 64);
        assert!(!json_report.content.contains(&secret));
        assert!(json_report.content.contains("gitpulse-audit-export/1"));

        let csv_report = build_audit_export(&AuditExportRequest {
            repo_path: repo_str,
            since_ts: None,
            limit: Some(50),
            format: AuditExportFormat::Csv,
        })
        .expect("csv export");

        assert_eq!(csv_report.event_count, 1);
        assert_eq!(csv_report.sha256.len(), 64);
        assert!(csv_report.content.starts_with(
            "id,ulid,ts_utc,repo_path,worktree_path,actor_kind,actor_id,session_id,task_id,action,object,argv_json,outcome,verdict_json,before_ref,after_ref,duration_ms,detail_json,chain_seq,prev_sha256,row_sha256\n"
        ));
        // Formula cell must be neutralized with a leading apostrophe.
        assert!(
            csv_report.content.contains("\"'=cmd|' /C calc'!A0\""),
            "CSV formula was not neutralized: {}",
            csv_report.content
        );
        assert!(!csv_report.content.contains(&secret));
    }

    #[test]
    fn csv_cell_neutralizes_all_owasp_formula_prefixes() {
        for prefix in ["=1+1", "+1+1", "-1+1", "@SUM(1,2)", "\t=1", "\r=1", "\n=1"] {
            let cell = csv_cell(prefix);
            assert!(
                cell.starts_with("\"'"),
                "expected neutralized cell for {prefix:?}, got {cell}"
            );
        }
        assert_eq!(csv_cell("normal\"val"), "\"normal\"\"val\"");
    }
}
