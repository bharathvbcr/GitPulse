//! Redaction helpers shared across local audit exports and SIEM projections.

use crate::chain::AuditEventRow;
use serde::{Deserialize, Serialize};

/// A redacted audit event ready for local export formatting (JSON, CSV, NDJSON, OCSF, CEF).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chain_seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row_sha256: Option<String>,
}

/// Redacts vendor-shaped secrets using the shared `dc-redact` pattern table.
pub fn redact_text(input: &str) -> String {
    dc_redact::redact_secrets(input)
}

/// Redacts an optional string slice using a caller-provided redactor.
pub fn redact_opt<F>(value: Option<&str>, redactor: &mut F) -> Option<String>
where
    F: FnMut(&str) -> String,
{
    value.map(redactor)
}

/// Redacts every text field of an [`AuditEventRow`] using the default `dc-redact` redactor.
pub fn redact_event(ev: &AuditEventRow) -> RedactedAuditEvent {
    redact_event_with(ev, redact_text)
}

/// Redacts every text field of an [`AuditEventRow`] using a custom redactor function
/// (e.g. `crate::ledger::redact::text`, which layers contextual credential rules over `dc-redact`).
pub fn redact_event_with<F>(ev: &AuditEventRow, mut redactor: F) -> RedactedAuditEvent
where
    F: FnMut(&str) -> String,
{
    RedactedAuditEvent {
        id: ev.id,
        ulid: ev.ulid.clone(),
        ts_utc: ev.ts_utc.clone(),
        schema_version: ev.schema_version,
        repo_path: redactor(&ev.repo_path),
        worktree_path: redact_opt(ev.worktree_path.as_deref(), &mut redactor),
        actor_kind: redactor(&ev.actor_kind),
        actor_id: redact_opt(ev.actor_id.as_deref(), &mut redactor),
        session_id: redact_opt(ev.session_id.as_deref(), &mut redactor),
        task_id: redact_opt(ev.task_id.as_deref(), &mut redactor),
        action: redactor(&ev.action),
        object: redact_opt(ev.object.as_deref(), &mut redactor),
        argv_json: redact_opt(ev.argv_json.as_deref(), &mut redactor),
        outcome: redactor(&ev.outcome),
        verdict_json: redact_opt(ev.verdict_json.as_deref(), &mut redactor),
        before_ref: redact_opt(ev.before_ref.as_deref(), &mut redactor),
        after_ref: redact_opt(ev.after_ref.as_deref(), &mut redactor),
        duration_ms: ev.duration_ms,
        detail_json: redact_opt(ev.detail_json.as_deref(), &mut redactor),
        chain_seq: ev.chain_seq,
        prev_sha256: ev.prev_sha256.clone(),
        row_sha256: ev.row_sha256.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_github_token_in_audit_event_fields() {
        let mut row = AuditEventRow {
            id: 1,
            ulid: "01TEST".into(),
            ts_utc: "2026-12-13T18:00:00.000Z".into(),
            schema_version: 1,
            repo_path: "/tmp/repo".into(),
            worktree_path: None,
            actor_kind: "agent".into(),
            actor_id: None,
            session_id: None,
            task_id: None,
            action: "git.push".into(),
            object: Some("ghp_1234567890abcdefghijklmnopqrstuvwxyz1234".into()),
            argv_json: None,
            outcome: "ok".into(),
            verdict_json: None,
            before_ref: None,
            after_ref: None,
            duration_ms: None,
            detail_json: None,
            chain_seq: Some(1),
            prev_sha256: Some("0".repeat(64)),
            row_sha256: Some("a".repeat(64)),
        };
        let redacted = redact_event(&row);
        assert!(
            !redacted
                .object
                .as_deref()
                .unwrap()
                .contains("ghp_1234567890"),
            "secret token must be redacted"
        );
        row.detail_json = Some("clean".into());
        let custom = redact_event_with(&row, |s| s.replace("clean", "scrubbed"));
        assert_eq!(custom.detail_json.as_deref(), Some("scrubbed"));
    }
}
