//! Local ledger audit export (`audit_export`), backed strictly by the local-only
//! feature set of `waylode-audit` (zero network, zero SIEM transport dependencies).

use crate::ipc_error::CommandError;
use crate::ledger::{freshness_readonly, query_readonly_page, redact, EventQuery, Freshness};
use serde::{Deserialize, Serialize};
pub use waylode_audit::{AuditExportFormat, AuditExportRequest};

const DEFAULT_EXPORT_LIMIT: u32 = 1000;
const MAX_EXPORT_LIMIT: u32 = 5000;
const MAX_EXPORT_READ_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditExportReport {
    pub repo_path: String,
    pub event_count: usize,
    pub truncated: bool,
    pub freshness: Freshness,
    pub sha256: String,
    pub content: String,
}

/// Generates a redacted, hash-chained local audit export payload in JSON, CSV, NDJSON, OCSF,
/// or CEF format with a SHA-256 digest over the rendered content.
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
            p.events
                .iter()
                .map(|ev| waylode_audit::redact_event_with(&ev.to_audit_row(), redact::text))
                .collect::<Vec<_>>(),
            p.more || p.byte_capped,
        ),
        None => (Vec::new(), false),
    };

    let formatted = waylode_audit::format_export(
        req.format,
        &redact::text(&repo_str),
        truncated,
        &freshness,
        &events,
    )
    .map_err(CommandError::plain)?;

    Ok(AuditExportReport {
        repo_path: repo_str,
        event_count: events.len(),
        truncated,
        freshness,
        sha256: formatted.sha256,
        content: formatted.content,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::{append, ActorKind, Draft, Outcome};
    use crate::procguard::LockedSpawn;

    #[test]
    fn exports_all_five_local_formats_with_hash_chain_and_valid_sha256() {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(dir.path())
            .status_locked()
            .unwrap();
        assert!(status.success());
        let repo = dir.path().to_str().unwrap().to_string();

        append(Draft {
            repo_path: repo.clone(),
            action: "git.commit".into(),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("waylode-mcp".into()),
            object: Some("refs/heads/main".into()),
            outcome: Some(Outcome::Ok),
            ..Default::default()
        })
        .expect("append chained event");

        for format in [
            AuditExportFormat::Json,
            AuditExportFormat::Csv,
            AuditExportFormat::Ndjson,
            AuditExportFormat::Ocsf,
            AuditExportFormat::Cef,
        ] {
            let report = build_audit_export(&AuditExportRequest {
                repo_path: repo.clone(),
                since_ts: None,
                limit: Some(50),
                format,
            })
            .expect("build_audit_export");
            assert_eq!(report.event_count, 1);
            assert_eq!(report.sha256.len(), 64);
            assert_eq!(
                report.sha256,
                waylode_audit::sha256_hex(report.content.as_bytes())
            );
            assert!(
                report.content.contains("git.commit"),
                "expected event action in {:?} export",
                format
            );
        }
    }
}
