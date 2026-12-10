//! Local-only ledger audit export (`audit_export`) for Waylode Primary.
//!
//! - Runs completely offline with zero sign-in and zero network calls.
//! - Reads `.devcouncil/ledger.sqlite` strictly through
//!   [`crate::ledger::query_readonly_page`] and [`crate::ledger::freshness_readonly`].
//! - Re-redacts every exported string field through [`crate::ledger::redact::text`]
//!   (`dc_redact::redact_secrets`) before formatting JSON or CSV.
//! - Neutralizes leading CSV formula characters (`=`, `+`, `-`, `@`, `\t`, `\r`, `\n`)
//!   to prevent spreadsheet formula injection.
//! - Paired with [`crate::commands::export::ExportKind::AuditExport`] and
//!   [`crate::commands::export::ExportKind::AuditExportCsv`] so the webview never
//!   picks an arbitrary filesystem write path.

use crate::ipc_error::CommandError;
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
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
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
    }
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

fn format_csv(events: &[RedactedAuditEvent]) -> String {
    let mut out = String::from(
        "id,ulid,ts_utc,actor_kind,actor_id,session_id,task_id,action,object,outcome,detail_json\n",
    );
    for ev in events {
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
        ];
        out.push_str(&row.join(","));
        out.push('\n');
    }
    out
}

/// Generates a local redacted JSON or CSV audit export with a SHA-256 digest.
/// Works completely offline in Waylode Primary without sign-in or network I/O.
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::{append, ActorKind, Draft, Outcome};
    use crate::procguard::LockedSpawn;

    fn init_temp_repo() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        let status = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(dir.path())
            .status_locked()
            .expect("git init");
        assert!(status.success());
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
            "id,ulid,ts_utc,actor_kind,actor_id,session_id,task_id,action,object,outcome,detail_json\n"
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
