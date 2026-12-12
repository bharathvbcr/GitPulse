//! Generalized multi-forge and multi-tracker durable outbox and structured
//! task provenance (`work_external_sync` + `work_external_outbox`).
//!
//! Safety invariants:
//! - MCP tools may only enqueue unconfirmed proposals (`confirmed = 0`,
//!   `state = 'pending'`) and never trigger immediate remote delivery.
//! - Every outbound payload is scanned with `dc_redact::find_secret` before
//!   enqueue AND before delivery; detected secrets are refused without echoing
//!   the secret value.
//! - Delivery requires explicit human confirmation (`confirmed = 1`),
//!   `outbound_opt_in = 1`, repository trust verification, deterministic
//!   `idempotency_key` / `payload_digest`, startup `outcome_unknown` sweeping,
//!   idempotency reconciliation before retry, and three-way preflight conflict
//!   detection on issue updates.
//! - Autonomous PR merging, force-pushing, and repository permission changes
//!   are strictly forbidden and rejected by operation validation.

use super::{is_record_id, WorkbenchError, WorkbenchState};
use crate::github::forge::{
    bitbucket::BitbucketProvider, gitlab::GitLabProvider, trackers, ForgeKind, ForgeProvider,
    ForgeRepoRef,
};
use crate::github::{
    actions, discover_github_remote, execute_outbox_create_issue, execute_outbox_update_issue,
    find_issue_by_marker, outbox_marker, pr_action_argv, run_pr_action, view_issue,
    GhMutationOutcome, IssueContent,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

const ALLOWED_PROVIDERS: &[&str] = &["github", "gitlab", "bitbucket", "linear", "jira"];
const ALLOWED_SYNC_PROVIDERS: &[&str] =
    &["github", "gitlab", "bitbucket", "linear", "jira", "trello"];
const ALLOWED_OPS: &[&str] = &[
    "create_issue",
    "update_issue",
    "post_comment",
    "workflow_action",
];
const ALLOWED_WORKFLOW_ACTIONS: &[&str] = &["rerun", "cancel", "trigger"];
const DEFAULT_MAX_ATTEMPTS: i64 = 5;

const EXTERNAL_OUTBOX_DDL: &str = "
CREATE TABLE IF NOT EXISTS work_external_sync (
    id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL CHECK(revision > 0),
    task_id TEXT UNIQUE,
    provider TEXT NOT NULL CHECK(provider IN ('github','gitlab','bitbucket','linear','jira','trello')),
    external_id TEXT NOT NULL,
    external_key TEXT NOT NULL,
    external_url TEXT NOT NULL DEFAULT '',
    repo_slug TEXT NOT NULL DEFAULT '',
    outbound_opt_in INTEGER NOT NULL DEFAULT 0 CHECK(outbound_opt_in IN (0,1)),
    outbox_seed_json TEXT CHECK(outbox_seed_json IS NULL OR json_valid(outbox_seed_json)),
    last_seen_json TEXT CHECK(last_seen_json IS NULL OR json_valid(last_seen_json)),
    sync_state TEXT NOT NULL DEFAULT 'linked' CHECK(sync_state IN ('linked','pending_inbound','pending_outbound','conflict','synced')),
    updated_at INTEGER NOT NULL,
    body TEXT NOT NULL CHECK(json_valid(body))
);
CREATE UNIQUE INDEX IF NOT EXISTS work_external_sync_provider_key
    ON work_external_sync(provider, external_key) WHERE external_key <> '';
CREATE INDEX IF NOT EXISTS work_external_sync_task
    ON work_external_sync(task_id);

CREATE TABLE IF NOT EXISTS work_external_outbox (
    id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL CHECK(revision > 0),
    sync_id TEXT REFERENCES work_external_sync(id) ON DELETE SET NULL,
    task_id TEXT,
    provider TEXT NOT NULL CHECK(provider IN ('github','gitlab','bitbucket','linear','jira')),
    op TEXT NOT NULL CHECK(op IN ('create_issue','update_issue','post_comment','workflow_action')),
    state TEXT NOT NULL CHECK(state IN ('pending','delivering','outcome_unknown','conflict','delivered','failed','cancelled')),
    idempotency_key TEXT NOT NULL UNIQUE,
    payload_digest TEXT NOT NULL,
    confirmed INTEGER NOT NULL DEFAULT 0 CHECK(confirmed IN (0,1)),
    outbound_opt_in INTEGER NOT NULL DEFAULT 0 CHECK(outbound_opt_in IN (0,1)),
    repo_path TEXT NOT NULL DEFAULT '',
    repo_slug TEXT NOT NULL DEFAULT '',
    target_ref TEXT NOT NULL DEFAULT '',
    inbox_thread_key TEXT,
    attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts >= 0),
    max_attempts INTEGER NOT NULL DEFAULT 5 CHECK(max_attempts BETWEEN 1 AND 10),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    next_attempt_at INTEGER,
    last_error TEXT,
    body TEXT NOT NULL CHECK(json_valid(body))
);
CREATE INDEX IF NOT EXISTS work_external_outbox_state_due
    ON work_external_outbox(state, next_attempt_at, created_at, id);
CREATE INDEX IF NOT EXISTS work_external_outbox_task
    ON work_external_outbox(task_id, state);
";

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(1)
}

fn invalid(msg: impl Into<String>) -> WorkbenchError {
    WorkbenchError::new("invalid_input", msg)
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [name],
        |r| r.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

/// Ensures host-owned multi-forge/multi-tracker tables exist in the workbench
/// SQLite database without modifying vendored `dc-store` tables or `work_meta`.
pub(crate) fn ensure_schema(conn: &Connection) -> Result<(), WorkbenchError> {
    conn.execute_batch(EXTERNAL_OUTBOX_DDL)
        .map_err(|e| WorkbenchError::new("storage_error", format!("external outbox DDL failed: {e}")))
}

/// Recursively scans every string in `value` with `dc_redact::find_secret`.
/// Refuses immediately on the first hit without echoing the secret value.
pub(crate) fn scan_value_for_secrets(value: &Value, context: &str) -> Result<(), WorkbenchError> {
    match value {
        Value::String(s) => {
            if let Some(kind) = dc_redact::find_secret(s) {
                return Err(WorkbenchError::new(
                    "secret_detected",
                    format!(
                        "Refused outbound payload in {context}: potential secret detected ({}). Remove credentials before proposing or delivering.",
                        kind.name
                    ),
                ));
            }
            Ok(())
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                scan_value_for_secrets(item, &format!("{context}[{idx}]"))?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for (key, val) in map {
                scan_value_for_secrets(val, &format!("{context}.{key}"))?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Canonicalizes a JSON value with lexicographically sorted object keys so
/// SHA-256 digests are deterministic regardless of key insertion order.
fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<&String, Value> = map
                .iter()
                .map(|(k, v)| (k, canonicalize_json(v)))
                .collect();
            let mut out = Map::new();
            for (k, v) in sorted {
                out.insert(k.clone(), v);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

/// Computes lowercase hex SHA-256 of canonical JSON payload.
pub(crate) fn canonical_payload_digest(payload: &Value) -> String {
    let canonical = canonicalize_json(payload).to_string();
    let mut hasher = Sha256::new();
    hasher.update(canonical.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn sanitize_slug(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':') {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "target".to_string()
    } else {
        trimmed.chars().take(64).collect()
    }
}

pub(crate) fn deterministic_idempotency_key(
    provider: &str,
    op: &str,
    target_ref: &str,
    payload_digest: &str,
) -> String {
    let target = sanitize_slug(target_ref);
    let prefix = &payload_digest[..16.min(payload_digest.len())];
    format!("ext:{provider}:{op}:{target}:{prefix}")
}

/// Structured external provenance persisted in `work_external_sync`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ExternalSyncUpsert {
    pub task_id: String,
    pub provider: String,
    pub external_id: String,
    pub external_key: String,
    #[serde(default)]
    pub external_url: String,
    #[serde(default)]
    pub repo_slug: String,
    #[serde(default)]
    pub outbound_opt_in: bool,
    #[serde(default)]
    pub outbox_seed: Option<Value>,
    #[serde(default)]
    pub last_seen: Option<Value>,
    #[serde(default)]
    pub sync_state: Option<String>,
    #[serde(default)]
    pub updated_at_remote: Option<String>,
}

/// Persists structured external provenance for a board task in `work_external_sync`.
pub(crate) fn upsert_external_sync(
    conn: &Connection,
    req: &ExternalSyncUpsert,
) -> Result<Value, WorkbenchError> {
    ensure_schema(conn)?;
    let provider = req.provider.trim().to_ascii_lowercase();
    if !ALLOWED_SYNC_PROVIDERS.contains(&provider.as_str()) {
        return Err(invalid(format!("unsupported sync provider {provider:?}")));
    }
    if !is_record_id(&req.task_id) {
        return Err(invalid("invalid task_id"));
    }
    let ext_id = req.external_id.trim();
    let ext_key = req.external_key.trim();
    if ext_id.is_empty() && ext_key.is_empty() {
        return Err(invalid("external_id or external_key is required"));
    }
    let sync_state = req.sync_state.as_deref().unwrap_or("linked");
    let now = now_secs();
    let outbox_seed_str = req.outbox_seed.as_ref().map(|v| v.to_string());
    let last_seen_str = req.last_seen.as_ref().map(|v| v.to_string());

    let existing: Option<(String, i64)> = conn
        .query_row(
            "SELECT id, revision FROM work_external_sync WHERE task_id = ?1",
            [&req.task_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| WorkbenchError::new("storage_error", e.to_string()))?;

    let (id, revision) = match existing {
        Some((id, rev)) => (id, rev + 1),
        None => {
            let slug = sanitize_slug(if ext_key.is_empty() { ext_id } else { ext_key })
                .replace(['/', ':', '.'], "-");
            let raw_id = format!("esync-{provider}-{slug}");
            let id: String = raw_id.chars().take(120).collect();
            (id, 1)
        }
    };

    let body = json!({
        "id": id,
        "revision": revision,
        "task_id": req.task_id,
        "provider": provider,
        "source_tracker": provider,
        "external_id": ext_id,
        "external_key": ext_key,
        "external_url": req.external_url.trim(),
        "repo_slug": req.repo_slug.trim(),
        "outbound_opt_in": req.outbound_opt_in,
        "outbox_seed": req.outbox_seed,
        "last_seen": req.last_seen,
        "sync_state": sync_state,
        "updated_at": now,
        "updated_at_remote": req.updated_at_remote,
    });

    if revision == 1 {
        conn.execute(
            "INSERT INTO work_external_sync(
                id, revision, task_id, provider, external_id, external_key, external_url,
                repo_slug, outbound_opt_in, outbox_seed_json, last_seen_json, sync_state,
                updated_at, body
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                id,
                revision,
                req.task_id,
                provider,
                ext_id,
                ext_key,
                req.external_url.trim(),
                req.repo_slug.trim(),
                i64::from(req.outbound_opt_in),
                outbox_seed_str,
                last_seen_str,
                sync_state,
                now,
                body.to_string(),
            ],
        )
        .map_err(|e| WorkbenchError::new("storage_error", e.to_string()))?;
    } else {
        conn.execute(
            "UPDATE work_external_sync
             SET revision=?2, provider=?3, external_id=?4, external_key=?5, external_url=?6,
                 repo_slug=?7, outbound_opt_in=?8, outbox_seed_json=?9, last_seen_json=?10,
                 sync_state=?11, updated_at=?12, body=?13
             WHERE id=?1",
            params![
                id,
                revision,
                provider,
                ext_id,
                ext_key,
                req.external_url.trim(),
                req.repo_slug.trim(),
                i64::from(req.outbound_opt_in),
                outbox_seed_str,
                last_seen_str,
                sync_state,
                now,
                body.to_string(),
            ],
        )
        .map_err(|e| WorkbenchError::new("storage_error", e.to_string()))?;
    }

    Ok(body)
}

/// Reads structured external provenance and sync state for a single task from
/// `work_external_sync` (multi-tracker/multi-forge) or `work_issue_sync` (GitHub).
/// Safe to call on read-only SQLite connections (never creates tables).
pub(crate) fn read_task_external_provenance(conn: &Connection, task_id: &str) -> Option<Value> {
    if table_exists(conn, "work_external_sync") {
        let row: Option<String> = conn
            .query_row(
                "SELECT body FROM work_external_sync WHERE task_id = ?1",
                [task_id],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        if let Some(raw) = row {
            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                return Some(val);
            }
        }
    }
    if table_exists(conn, "work_issue_sync") {
        let row: Option<String> = conn
            .query_row(
                "SELECT body FROM work_issue_sync WHERE task_id = ?1",
                [task_id],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        if let Some(raw) = row {
            if let Ok(sync) = serde_json::from_str::<Value>(&raw) {
                let issue_num = sync["issue_number"].as_u64().unwrap_or(0);
                let repo_slug = sync["repo_slug"].as_str().unwrap_or_default();
                let sync_state = if sync["pending_proposal"].is_object() {
                    "pending_inbound"
                } else {
                    "synced"
                };
                return Some(json!({
                    "id": sync["id"],
                    "revision": sync["revision"],
                    "task_id": task_id,
                    "provider": "github",
                    "source_tracker": "github",
                    "external_id": issue_num.to_string(),
                    "external_key": format!("{repo_slug}#{issue_num}"),
                    "external_url": sync["issue_url"],
                    "repo_slug": repo_slug,
                    "outbound_opt_in": sync["outbound_opt_in"].as_bool().unwrap_or(false),
                    "last_seen": sync["last_seen"],
                    "pending_proposal": sync["pending_proposal"],
                    "sync_state": sync_state,
                }));
            }
        }
    }
    None
}

/// Request to enqueue a new unconfirmed external write proposal into `work_external_outbox`.
#[derive(Debug, Clone)]
pub(crate) struct OutboxProposalRequest {
    pub sync_id: Option<String>,
    pub task_id: Option<String>,
    pub provider: String,
    pub op: String,
    pub repo_path: String,
    pub repo_slug: String,
    pub target_ref: String,
    pub payload: Value,
    pub idempotency_key: Option<String>,
    pub inbox_thread_key: Option<String>,
}

/// Enqueues a durable `state = 'pending'`, `confirmed = false` proposal into
/// `work_external_outbox`. Never triggers remote delivery.
pub(crate) fn propose(
    conn: &Connection,
    req: &OutboxProposalRequest,
) -> Result<Value, WorkbenchError> {
    ensure_schema(conn)?;
    let provider = req.provider.trim().to_ascii_lowercase();
    if !ALLOWED_PROVIDERS.contains(&provider.as_str()) {
        return Err(invalid(format!("unsupported outbox provider {provider:?}")));
    }
    let op = req.op.trim().to_ascii_lowercase();
    if !ALLOWED_OPS.contains(&op.as_str()) {
        return Err(invalid(format!("unsupported outbox operation {op:?}")));
    }
    if op == "workflow_action" {
        let action = req
            .payload
            .get("action")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if !ALLOWED_WORKFLOW_ACTIONS.contains(&action) {
            return Err(invalid(format!(
                "unsupported workflow action {action:?}; allowed: rerun, cancel, trigger"
            )));
        }
    }

    // Secret-redaction check BEFORE storing anything.
    scan_value_for_secrets(&req.payload, &format!("{provider}.{op}"))?;

    let payload_digest = canonical_payload_digest(&req.payload);
    let idempotency_key = req
        .idempotency_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| {
            deterministic_idempotency_key(&provider, &op, &req.target_ref, &payload_digest)
        });

    // Idempotent replay when the exact idempotency_key already exists.
    if let Some(existing_body) = conn
        .query_row(
            "SELECT body FROM work_external_outbox WHERE idempotency_key = ?1",
            [&idempotency_key],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(|e| WorkbenchError::new("storage_error", e.to_string()))?
    {
        if let Ok(mut parsed) = serde_json::from_str::<Value>(&existing_body) {
            if let Some(obj) = parsed.as_object_mut() {
                obj.insert("replayed".into(), json!(true));
            }
            return Ok(parsed);
        }
    }

    let now = now_secs();
    let id = format!("extob-{}", &payload_digest[..16]);
    let inbox_thread_key = req
        .inbox_thread_key
        .clone()
        .unwrap_or_else(|| format!("outbox:{id}"));

    let body = json!({
        "id": id,
        "revision": 1,
        "sync_id": req.sync_id,
        "task_id": req.task_id,
        "provider": provider,
        "op": op,
        "state": "pending",
        "idempotency_key": idempotency_key,
        "payload_digest": payload_digest,
        "confirmed": false,
        "outbound_opt_in": false,
        "repo_path": req.repo_path,
        "repo_slug": req.repo_slug,
        "target_ref": req.target_ref,
        "inbox_thread_key": inbox_thread_key,
        "attempts": 0,
        "max_attempts": DEFAULT_MAX_ATTEMPTS,
        "created_at": now,
        "updated_at": now,
        "next_attempt_at": null,
        "last_error": null,
        "payload": req.payload,
        "receipt": null,
        "conflict": null,
    });

    conn.execute(
        "INSERT INTO work_external_outbox(
            id, revision, sync_id, task_id, provider, op, state, idempotency_key,
            payload_digest, confirmed, outbound_opt_in, repo_path, repo_slug,
            target_ref, inbox_thread_key, attempts, max_attempts, created_at,
            updated_at, next_attempt_at, last_error, body
        ) VALUES (
            ?1, 1, ?2, ?3, ?4, ?5, 'pending', ?6,
            ?7, 0, 0, ?8, ?9,
            ?10, ?11, 0, ?12, ?13,
            ?13, NULL, NULL, ?14
        )",
        params![
            id,
            req.sync_id,
            req.task_id,
            provider,
            op,
            idempotency_key,
            payload_digest,
            req.repo_path,
            req.repo_slug,
            req.target_ref,
            inbox_thread_key,
            DEFAULT_MAX_ATTEMPTS,
            now,
            body.to_string(),
        ],
    )
    .map_err(|e| WorkbenchError::new("storage_error", e.to_string()))?;

    Ok(body)
}

/// Reads one entry from `work_external_outbox`.
pub(crate) fn get_outbox(conn: &Connection, id: &str) -> Result<Value, WorkbenchError> {
    if !is_record_id(id) {
        return Err(invalid("invalid outbox id"));
    }
    if !table_exists(conn, "work_external_outbox") {
        return Err(WorkbenchError::new(
            "not_found",
            format!("no external outbox entry {id:?}"),
        ));
    }
    let raw: String = conn
        .query_row(
            "SELECT body FROM work_external_outbox WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| WorkbenchError::new("storage_error", e.to_string()))?
        .ok_or_else(|| WorkbenchError::new("not_found", format!("no external outbox entry {id:?}")))?;
    serde_json::from_str(&raw)
        .map_err(|e| WorkbenchError::new("protocol_error", format!("corrupt outbox body: {e}")))
}

/// Lists entries from `work_external_outbox` with optional filters.
pub(crate) fn list_outbox(
    conn: &Connection,
    state_filter: Option<&str>,
    provider_filter: Option<&str>,
    task_id_filter: Option<&str>,
    limit: usize,
) -> Result<Value, WorkbenchError> {
    if !table_exists(conn, "work_external_outbox") {
        return Ok(json!({ "items": [], "total": 0 }));
    }
    let cap = limit.clamp(1, 200) as i64;
    let mut stmt = conn
        .prepare(
            "SELECT body FROM work_external_outbox
             WHERE (?1 IS NULL OR state = ?1)
               AND (?2 IS NULL OR provider = ?2)
               AND (?3 IS NULL OR task_id = ?3)
             ORDER BY created_at DESC, id ASC
             LIMIT ?4",
        )
        .map_err(|e| WorkbenchError::new("storage_error", e.to_string()))?;
    let rows = stmt
        .query_map(
            params![state_filter, provider_filter, task_id_filter, cap],
            |r| r.get::<_, String>(0),
        )
        .map_err(|e| WorkbenchError::new("storage_error", e.to_string()))?;
    let mut items = Vec::new();
    for row in rows {
        let raw = row.map_err(|e| WorkbenchError::new("storage_error", e.to_string()))?;
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            items.push(val);
        }
    }
    Ok(json!({ "items": items, "total": items.len() }))
}

/// Desktop-host explicit human confirmation (`confirmed = 0 -> 1`).
/// Never exposed to MCP tools.
pub(crate) fn confirm_entry(
    conn: &Connection,
    id: &str,
    expected_revision: i64,
    outbound_opt_in: bool,
) -> Result<Value, WorkbenchError> {
    ensure_schema(conn)?;
    let mut item = get_outbox(conn, id)?;
    let rev = item["revision"].as_i64().unwrap_or(0);
    if rev != expected_revision {
        return Err(WorkbenchError::new(
            "revision_conflict",
            format!("expected revision {expected_revision}, found {rev}"),
        ));
    }
    let state = item["state"].as_str().unwrap_or_default();
    if state != "pending" {
        return Err(WorkbenchError::new(
            "invalid_state",
            format!("cannot confirm outbox entry in state {state}"),
        ));
    }
    let next_rev = rev + 1;
    let now = now_secs();
    item["revision"] = json!(next_rev);
    item["confirmed"] = json!(true);
    item["outbound_opt_in"] = json!(outbound_opt_in);
    item["updated_at"] = json!(now);

    conn.execute(
        "UPDATE work_external_outbox
         SET revision=?2, confirmed=1, outbound_opt_in=?3, updated_at=?4, body=?5
         WHERE id=?1 AND revision=?6",
        params![
            id,
            next_rev,
            i64::from(outbound_opt_in),
            now,
            item.to_string(),
            expected_revision
        ],
    )
    .map_err(|e| WorkbenchError::new("storage_error", e.to_string()))?;

    Ok(json!({ "item": item }))
}

/// Cancels a pending, conflicted, or outcome_unknown outbox entry.
pub(crate) fn cancel_entry(
    conn: &Connection,
    id: &str,
    expected_revision: i64,
) -> Result<Value, WorkbenchError> {
    ensure_schema(conn)?;
    let mut item = get_outbox(conn, id)?;
    let rev = item["revision"].as_i64().unwrap_or(0);
    if rev != expected_revision {
        return Err(WorkbenchError::new(
            "revision_conflict",
            format!("expected revision {expected_revision}, found {rev}"),
        ));
    }
    let state = item["state"].as_str().unwrap_or_default();
    if !matches!(state, "pending" | "conflict" | "outcome_unknown") {
        return Err(WorkbenchError::new(
            "invalid_state",
            format!("cannot cancel outbox entry in state {state}"),
        ));
    }
    let next_rev = rev + 1;
    let now = now_secs();
    item["revision"] = json!(next_rev);
    item["state"] = json!("cancelled");
    item["updated_at"] = json!(now);

    conn.execute(
        "UPDATE work_external_outbox
         SET revision=?2, state='cancelled', updated_at=?3, body=?4
         WHERE id=?1 AND revision=?5",
        params![id, next_rev, now, item.to_string(), expected_revision],
    )
    .map_err(|e| WorkbenchError::new("storage_error", e.to_string()))?;

    Ok(json!({ "item": item }))
}

/// Startup reconciliation: moves any interrupted `delivering` rows in
/// `work_external_outbox` into `outcome_unknown` so delivery reconciles remote
/// state by `idempotency_key` before retrying.
pub(crate) fn sweep_delivering_on_conn(conn: &Connection) -> usize {
    if !table_exists(conn, "work_external_outbox") {
        return 0;
    }
    let mut stmt = match conn.prepare(
        "SELECT id, revision, body FROM work_external_outbox WHERE state = 'delivering'",
    ) {
        Ok(s) => s,
        Err(_) => return 0,
    };
    let rows: Vec<(String, i64, String)> = match stmt.query_map([], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    }) {
        Ok(iter) => iter.filter_map(Result::ok).collect(),
        Err(_) => return 0,
    };
    let now = now_secs();
    let mut transitioned = 0;
    for (id, rev, raw) in rows {
        let Ok(mut item) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let next_rev = rev + 1;
        item["revision"] = json!(next_rev);
        item["state"] = json!("outcome_unknown");
        item["updated_at"] = json!(now);
        item["last_error"] = json!("interrupted during delivery; swept to outcome_unknown on startup");
        let updated = conn.execute(
            "UPDATE work_external_outbox
             SET revision=?2, state='outcome_unknown', updated_at=?3, last_error=?4, body=?5
             WHERE id=?1 AND revision=?6 AND state='delivering'",
            params![
                id,
                next_rev,
                now,
                "interrupted during delivery; swept to outcome_unknown on startup",
                item.to_string(),
                rev
            ],
        );
        if matches!(updated, Ok(1)) {
            transitioned += 1;
        }
    }
    transitioned
}

pub(crate) fn sweep_delivering_on_startup(state: &WorkbenchState) -> usize {
    state
        .with_store(|store| Ok(sweep_delivering_on_conn(store.connection())))
        .unwrap_or(0)
}

/// Remote issue snapshot used for three-way preflight conflict detection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RemoteIssueSnapshot {
    pub title: String,
    pub body: String,
    pub state: String,
    pub labels: Vec<String>,
    pub url: Option<String>,
    pub updated_at: Option<String>,
}

/// Outcome of executing a confirmed external outbox mutation.
#[derive(Debug, Clone)]
pub(crate) enum ExternalDeliveryOutcome {
    Applied {
        receipt: Value,
        remote_snapshot: Option<RemoteIssueSnapshot>,
    },
    Uncertain {
        message: String,
    },
    DefinitiveFailure {
        message: String,
        retryable: bool,
    },
}

/// Transport abstraction for multi-forge and multi-tracker outbox delivery.
pub(crate) trait ExternalOutboxTransport {
    /// Checks whether a mutation with `idempotency_key` already landed remotely.
    fn reconcile_by_idempotency_key(
        &self,
        entry: &Value,
    ) -> Result<Option<Value>, WorkbenchError>;

    /// Reads the current remote issue snapshot for three-way conflict detection.
    fn fetch_remote_issue(
        &self,
        entry: &Value,
    ) -> Result<Option<RemoteIssueSnapshot>, WorkbenchError>;

    /// Executes the confirmed mutation remotely.
    fn execute(&self, entry: &Value) -> ExternalDeliveryOutcome;
}

/// Detects three-way conflicts between `base` (`last_seen`), `remote` (current
/// remote state), and `desired` (the fields this outbox entry wants to write).
fn detect_three_way_conflicts(
    base: Option<&Value>,
    remote: &RemoteIssueSnapshot,
    desired: &Value,
) -> Vec<String> {
    let Some(base_obj) = base.and_then(Value::as_object) else {
        return Vec::new();
    };
    let Some(desired_obj) = desired.as_object() else {
        return Vec::new();
    };
    let mut conflicts = Vec::new();

    if let Some(desired_title) = desired_obj.get("title").and_then(Value::as_str) {
        if let Some(base_title) = base_obj.get("title").and_then(Value::as_str) {
            if remote.title != base_title && remote.title != desired_title {
                conflicts.push("title".to_string());
            }
        }
    }
    if let Some(desired_body) = desired_obj.get("body").and_then(Value::as_str) {
        if let Some(base_body) = base_obj.get("body").and_then(Value::as_str) {
            if remote.body != base_body && remote.body != desired_body {
                conflicts.push("body".to_string());
            }
        }
    }
    if let Some(desired_state) = desired_obj.get("state").and_then(Value::as_str) {
        if let Some(base_state) = base_obj.get("state").and_then(Value::as_str) {
            if !remote.state.eq_ignore_ascii_case(base_state)
                && !remote.state.eq_ignore_ascii_case(desired_state)
            {
                conflicts.push("state".to_string());
            }
        }
    }
    if let Some(desired_labels) = desired_obj.get("labels").and_then(Value::as_array) {
        if let Some(base_labels) = base_obj.get("labels").and_then(Value::as_array) {
            let mut base_vec: Vec<String> = base_labels
                .iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect();
            let mut desired_vec: Vec<String> = desired_labels
                .iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect();
            let mut remote_vec = remote.labels.clone();
            base_vec.sort();
            desired_vec.sort();
            remote_vec.sort();
            if remote_vec != base_vec && remote_vec != desired_vec {
                conflicts.push("labels".to_string());
            }
        }
    }
    conflicts
}

struct LiveExternalOutboxTransport;

impl ExternalOutboxTransport for LiveExternalOutboxTransport {
    fn reconcile_by_idempotency_key(
        &self,
        entry: &Value,
    ) -> Result<Option<Value>, WorkbenchError> {
        let provider = entry["provider"].as_str().unwrap_or_default();
        let op = entry["op"].as_str().unwrap_or_default();
        let repo_path = entry["repo_path"].as_str().unwrap_or_default();
        let idempotency_key = entry["idempotency_key"].as_str().unwrap_or_default();
        if provider == "github" && op == "create_issue" && !repo_path.is_empty() {
            if let Ok(Some(remote)) = discover_github_remote(repo_path) {
                if let Ok(Some(found)) = find_issue_by_marker(repo_path, &remote, idempotency_key) {
                    return Ok(Some(json!({
                        "matched_by": "idempotency_key",
                        "issue_number": found.number,
                        "url": found.url,
                    })));
                }
            }
        }
        Ok(None)
    }

    fn fetch_remote_issue(
        &self,
        entry: &Value,
    ) -> Result<Option<RemoteIssueSnapshot>, WorkbenchError> {
        let provider = entry["provider"].as_str().unwrap_or_default();
        let repo_path = entry["repo_path"].as_str().unwrap_or_default();
        if provider == "github" && !repo_path.is_empty() {
            if let Some(num) = entry["payload"]["issue_number"].as_u64() {
                if let Ok(Some(remote)) = discover_github_remote(repo_path) {
                    if let Ok(detail) = view_issue(repo_path, &remote, num) {
                        return Ok(Some(RemoteIssueSnapshot {
                            title: detail.title,
                            body: detail.body,
                            state: detail.state,
                            labels: detail.labels,
                            url: Some(detail.url),
                            updated_at: Some(detail.updated_at),
                        }));
                    }
                }
            }
        }
        Ok(None)
    }

    fn execute(&self, entry: &Value) -> ExternalDeliveryOutcome {
        let provider = entry["provider"].as_str().unwrap_or_default();
        let op = entry["op"].as_str().unwrap_or_default();
        let repo_path = entry["repo_path"].as_str().unwrap_or_default();
        let idempotency_key = entry["idempotency_key"].as_str().unwrap_or_default();
        let payload = &entry["payload"];

        match (provider, op) {
            ("github", "post_comment") => {
                let number = match payload["number"].as_u64() {
                    Some(n) if n >= 1 => n,
                    _ => {
                        return ExternalDeliveryOutcome::DefinitiveFailure {
                            message: "GitHub comment requires valid PR/issue number".into(),
                            retryable: false,
                        }
                    }
                };
                let raw_body = payload["body"].as_str().unwrap_or_default();
                let marked_body = format!("{raw_body}\n\n{}", outbox_marker(idempotency_key));
                let remote = match discover_github_remote(repo_path) {
                    Ok(Some(r)) => r,
                    Ok(None) => {
                        return ExternalDeliveryOutcome::DefinitiveFailure {
                            message: "No GitHub remote configured".into(),
                            retryable: false,
                        }
                    }
                    Err(e) => {
                        return ExternalDeliveryOutcome::DefinitiveFailure {
                            message: e.into_message(),
                            retryable: true,
                        }
                    }
                };
                let action = crate::github::PrAction::Review {
                    number,
                    verdict: crate::github::PrReviewVerdict::Comment,
                    body: marked_body,
                };
                match pr_action_argv(&remote, &action, None) {
                    Ok(argv) => match run_pr_action(repo_path, &argv) {
                        Ok(out) => ExternalDeliveryOutcome::Applied {
                            receipt: json!({ "provider": "github", "number": number, "output": out }),
                            remote_snapshot: None,
                        },
                        Err(e) => ExternalDeliveryOutcome::Uncertain {
                            message: e.into_message(),
                        },
                    },
                    Err(e) => ExternalDeliveryOutcome::DefinitiveFailure {
                        message: e.into_message(),
                        retryable: false,
                    },
                }
            }
            ("gitlab", "post_comment") | ("bitbucket", "post_comment") => {
                let number = match payload["number"].as_u64() {
                    Some(n) if n >= 1 => n,
                    _ => {
                        return ExternalDeliveryOutcome::DefinitiveFailure {
                            message: "Comment requires valid PR/MR number".into(),
                            retryable: false,
                        }
                    }
                };
                let raw_body = payload["body"].as_str().unwrap_or_default();
                let marked_body = format!("{raw_body}\n\n{}", outbox_marker(idempotency_key));
                let Ok(repo_ref) = serde_json::from_value::<ForgeRepoRef>(payload["repo"].clone())
                else {
                    return ExternalDeliveryOutcome::DefinitiveFailure {
                        message: "Missing forge repo metadata in payload".into(),
                        retryable: false,
                    };
                };
                let res = match repo_ref.kind {
                    ForgeKind::GitLab => {
                        GitLabProvider::new().post_note(&repo_ref, number, &marked_body)
                    }
                    ForgeKind::Bitbucket => {
                        BitbucketProvider::new().post_note(&repo_ref, number, &marked_body)
                    }
                    ForgeKind::GitHub => unreachable!(),
                };
                match res {
                    Ok(receipt) => ExternalDeliveryOutcome::Applied {
                        receipt: json!(receipt),
                        remote_snapshot: None,
                    },
                    Err(e) => ExternalDeliveryOutcome::Uncertain {
                        message: e.into_message(),
                    },
                }
            }
            ("github", "workflow_action") => {
                let action = payload["action"].as_str().unwrap_or_default();
                let remote = match discover_github_remote(repo_path) {
                    Ok(Some(r)) => r,
                    Ok(None) => {
                        return ExternalDeliveryOutcome::DefinitiveFailure {
                            message: "No GitHub remote configured".into(),
                            retryable: false,
                        }
                    }
                    Err(e) => {
                        return ExternalDeliveryOutcome::DefinitiveFailure {
                            message: e.into_message(),
                            retryable: true,
                        }
                    }
                };
                let res = match action {
                    "rerun" => payload["run_id"]
                        .as_u64()
                        .ok_or_else(|| crate::ipc_error::CommandError::from("missing run_id"))
                        .and_then(|id| actions::rerun_workflow_run(repo_path, &remote, id)),
                    "cancel" => payload["run_id"]
                        .as_u64()
                        .ok_or_else(|| crate::ipc_error::CommandError::from("missing run_id"))
                        .and_then(|id| actions::cancel_workflow_run(repo_path, &remote, id)),
                    "trigger" => {
                        let wf = payload["workflow"].as_str().unwrap_or_default();
                        let git_ref = payload["git_ref"].as_str().unwrap_or_default();
                        actions::trigger_workflow(repo_path, &remote, wf, git_ref)
                    }
                    other => Err(crate::ipc_error::CommandError::from(format!(
                        "unsupported action {other}"
                    ))),
                };
                match res {
                    Ok(out) => ExternalDeliveryOutcome::Applied {
                        receipt: json!({ "provider": "github", "action": action, "output": out }),
                        remote_snapshot: None,
                    },
                    Err(e) => ExternalDeliveryOutcome::Uncertain {
                        message: e.into_message(),
                    },
                }
            }
            ("gitlab", "workflow_action") => {
                let action = payload["action"].as_str().unwrap_or_default();
                let run_id = payload["run_id"].as_u64().unwrap_or(0);
                let Ok(repo_ref) = serde_json::from_value::<ForgeRepoRef>(payload["repo"].clone())
                else {
                    return ExternalDeliveryOutcome::DefinitiveFailure {
                        message: "Missing GitLab repo metadata in payload".into(),
                        retryable: false,
                    };
                };
                match GitLabProvider::new().pipeline_action(&repo_ref, run_id, action) {
                    Ok(receipt) => ExternalDeliveryOutcome::Applied {
                        receipt,
                        remote_snapshot: None,
                    },
                    Err(e) => ExternalDeliveryOutcome::Uncertain {
                        message: e.into_message(),
                    },
                }
            }
            ("bitbucket", "workflow_action") => {
                let action = payload["action"].as_str().unwrap_or_default();
                let pipeline_uuid = payload["pipeline_uuid"].as_str();
                let git_ref = payload["git_ref"].as_str();
                let Ok(repo_ref) = serde_json::from_value::<ForgeRepoRef>(payload["repo"].clone())
                else {
                    return ExternalDeliveryOutcome::DefinitiveFailure {
                        message: "Missing Bitbucket repo metadata in payload".into(),
                        retryable: false,
                    };
                };
                match BitbucketProvider::new().pipeline_action(
                    &repo_ref,
                    action,
                    pipeline_uuid,
                    git_ref,
                ) {
                    Ok(receipt) => ExternalDeliveryOutcome::Applied {
                        receipt,
                        remote_snapshot: None,
                    },
                    Err(e) => ExternalDeliveryOutcome::Uncertain {
                        message: e.into_message(),
                    },
                }
            }
            ("github", "create_issue") | ("github", "update_issue") => {
                let remote = match discover_github_remote(repo_path) {
                    Ok(Some(r)) => r,
                    Ok(None) => {
                        return ExternalDeliveryOutcome::DefinitiveFailure {
                            message: "No GitHub remote configured".into(),
                            retryable: false,
                        }
                    }
                    Err(e) => {
                        return ExternalDeliveryOutcome::DefinitiveFailure {
                            message: e.into_message(),
                            retryable: true,
                        }
                    }
                };
                let title = payload["title"].as_str().unwrap_or_default();
                let body = payload["body"].as_str().unwrap_or_default();
                let state = payload["state"].as_str().unwrap_or("open");
                let labels: Vec<String> = payload["labels"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect();
                let fields: Vec<String> = payload["fields"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect();
                let content = IssueContent {
                    title,
                    body,
                    state,
                    labels: &labels,
                };
                let gh_outcome = if op == "create_issue" {
                    execute_outbox_create_issue(repo_path, &remote, content, idempotency_key)
                } else {
                    let num = payload["issue_number"].as_u64().unwrap_or(0);
                    execute_outbox_update_issue(repo_path, &remote, num, &fields, content, None)
                };
                match gh_outcome {
                    GhMutationOutcome::Applied(detail) => ExternalDeliveryOutcome::Applied {
                        receipt: json!({
                            "provider": "github",
                            "issue_number": detail.number,
                            "url": detail.url,
                        }),
                        remote_snapshot: Some(RemoteIssueSnapshot {
                            title: detail.title,
                            body: detail.body,
                            state: detail.state,
                            labels: detail.labels,
                            url: Some(detail.url),
                            updated_at: Some(detail.updated_at),
                        }),
                    },
                    GhMutationOutcome::Uncertain { message } => {
                        ExternalDeliveryOutcome::Uncertain { message }
                    }
                    GhMutationOutcome::DefinitiveFailure { message, retryable } => {
                        ExternalDeliveryOutcome::DefinitiveFailure { message, retryable }
                    }
                }
            }
            ("linear", "update_issue") => {
                let external_id = payload["external_id"].as_str().unwrap_or_default();
                let title = payload["title"].as_str();
                let body = payload["body"].as_str();
                match trackers::update_linear_issue(external_id, title, body) {
                    Ok(receipt) => ExternalDeliveryOutcome::Applied {
                        receipt,
                        remote_snapshot: None,
                    },
                    Err(e) => ExternalDeliveryOutcome::Uncertain {
                        message: e.into_message(),
                    },
                }
            }
            ("jira", "update_issue") => {
                let site_base_url = payload["site_base_url"].as_str().unwrap_or_default();
                let email = payload["email"].as_str();
                let external_key = payload["external_key"].as_str().unwrap_or_default();
                let title = payload["title"].as_str();
                let body = payload["body"].as_str();
                let labels: Option<Vec<String>> = payload["labels"].as_array().map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToOwned::to_owned)
                        .collect()
                });
                match trackers::update_jira_issue(
                    site_base_url,
                    email,
                    external_key,
                    title,
                    body,
                    labels.as_deref(),
                ) {
                    Ok(receipt) => ExternalDeliveryOutcome::Applied {
                        receipt,
                        remote_snapshot: None,
                    },
                    Err(e) => ExternalDeliveryOutcome::Uncertain {
                        message: e.into_message(),
                    },
                }
            }
            (p, o) => ExternalDeliveryOutcome::DefinitiveFailure {
                message: format!("unsupported external outbox delivery ({p}, {o})"),
                retryable: false,
            },
        }
    }
}

/// Host coordinator for `external_outbox.deliver`.
pub(crate) fn deliver(state: &WorkbenchState, raw_input: &str) -> Result<Value, WorkbenchError> {
    deliver_with(state, raw_input, &LiveExternalOutboxTransport, true)
}

pub(crate) fn deliver_with(
    state: &WorkbenchState,
    raw_input: &str,
    transport: &dyn ExternalOutboxTransport,
    require_repo_trust: bool,
) -> Result<Value, WorkbenchError> {
    let top: Value =
        serde_json::from_str(raw_input).map_err(|e| invalid(format!("invalid JSON: {e}")))?;
    let id = top
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("external_outbox.deliver requires id"))?;

    let entry = state.with_store(|store| {
        ensure_schema(store.connection())?;
        get_outbox(store.connection(), id)
    })?;

    if entry["outbound_opt_in"].as_bool() != Some(true) {
        return Err(WorkbenchError::new(
            "outbound_disabled",
            "outbound external writes require explicit outbound_opt_in",
        ));
    }
    if entry["confirmed"].as_bool() != Some(true) {
        return Err(WorkbenchError::new(
            "confirmation_required",
            "outbound external write requires explicit human confirmation (confirmed = 1)",
        ));
    }
    if entry["payload_digest"]
        .as_str()
        .map(str::trim)
        .is_none_or(str::is_empty)
    {
        return Err(WorkbenchError::new(
            "invalid_state",
            "outbox entry is missing payload_digest",
        ));
    }

    // Re-scan payload for secrets right before delivery.
    scan_value_for_secrets(&entry["payload"], "external_outbox.deliver")?;

    // Repository trust check before remote delivery.
    let repo_path = entry["repo_path"].as_str().unwrap_or_default();
    if require_repo_trust && !repo_path.is_empty() {
        crate::repository_trust::require(std::path::Path::new(repo_path))
            .map_err(|e| WorkbenchError::new("untrusted_repository", e.into_message()))?;
    }

    let current_state = entry["state"].as_str().unwrap_or_default();
    match current_state {
        "delivered" => return Ok(json!({ "item": entry })),
        "conflict" => {
            return Err(WorkbenchError::new(
                "conflict",
                "outbox entry has an unresolved three-way conflict",
            ))
        }
        "delivering" => {
            return Err(WorkbenchError::new(
                "in_flight",
                "outbox entry is already delivering; startup sweep must run first",
            ))
        }
        "pending" | "outcome_unknown" => {}
        other => {
            return Err(WorkbenchError::new(
                "invalid_state",
                format!("cannot deliver outbox entry in state {other}"),
            ))
        }
    }

    let mut revision = entry["revision"].as_i64().unwrap_or(1);
    let attempts = entry["attempts"].as_i64().unwrap_or(0);
    let max_attempts = entry["max_attempts"].as_i64().unwrap_or(DEFAULT_MAX_ATTEMPTS);
    let op = entry["op"].as_str().unwrap_or_default();

    // 1. Reconcile by idempotency_key on outcome_unknown or retry before mutating.
    if current_state == "outcome_unknown" || attempts > 0 {
        if let Some(receipt) = transport.reconcile_by_idempotency_key(&entry)? {
            return state.with_store(|store| {
                mark_delivered(store.connection(), id, revision, receipt, None)
            });
        }
    }

    // 2. Three-way preflight conflict detection for update_issue.
    if op == "update_issue" {
        if let Some(remote_snap) = transport.fetch_remote_issue(&entry)? {
            let base = entry["task_id"]
                .as_str()
                .and_then(|tid| {
                    state
                        .with_store(|store| Ok(read_task_external_provenance(store.connection(), tid)))
                        .ok()
                        .flatten()
                })
                .and_then(|prov| prov.get("last_seen").cloned());
            let conflicts =
                detect_three_way_conflicts(base.as_ref(), &remote_snap, &entry["payload"]);
            if !conflicts.is_empty() {
                return state.with_store(|store| {
                    mark_conflict(store.connection(), id, revision, &conflicts, &remote_snap)
                });
            }
        }
    }

    // 3. Durable claim: pending / outcome_unknown -> delivering.
    let claimed = state.with_store(|store| claim_for_delivery(store.connection(), id, revision))?;
    revision = claimed["revision"].as_i64().unwrap_or(revision + 1);
    let next_attempts = claimed["attempts"].as_i64().unwrap_or(attempts + 1);

    // 4. Execute remote mutation.
    match transport.execute(&claimed) {
        ExternalDeliveryOutcome::Applied {
            receipt,
            remote_snapshot,
        } => state.with_store(|store| {
            mark_delivered(store.connection(), id, revision, receipt, remote_snapshot.as_ref())
        }),
        ExternalDeliveryOutcome::Uncertain { message } => {
            state.with_store(|store| mark_outcome_unknown(store.connection(), id, revision, &message))
        }
        ExternalDeliveryOutcome::DefinitiveFailure { message, retryable } => {
            state.with_store(|store| {
                mark_failed_or_retry(
                    store.connection(),
                    id,
                    revision,
                    &message,
                    retryable && next_attempts < max_attempts,
                    next_attempts,
                )
            })
        }
    }
}

fn claim_for_delivery(
    conn: &Connection,
    id: &str,
    expected_revision: i64,
) -> Result<Value, WorkbenchError> {
    let mut item = get_outbox(conn, id)?;
    let next_rev = expected_revision + 1;
    let next_attempts = item["attempts"].as_i64().unwrap_or(0) + 1;
    let now = now_secs();
    item["revision"] = json!(next_rev);
    item["state"] = json!("delivering");
    item["attempts"] = json!(next_attempts);
    item["updated_at"] = json!(now);

    let updated = conn
        .execute(
            "UPDATE work_external_outbox
             SET revision=?2, state='delivering', attempts=?3, updated_at=?4, body=?5
             WHERE id=?1 AND revision=?6",
            params![id, next_rev, next_attempts, now, item.to_string(), expected_revision],
        )
        .map_err(|e| WorkbenchError::new("storage_error", e.to_string()))?;
    if updated != 1 {
        return Err(WorkbenchError::new(
            "revision_conflict",
            "outbox entry changed concurrently during claim",
        ));
    }
    Ok(item)
}

fn mark_delivered(
    conn: &Connection,
    id: &str,
    expected_revision: i64,
    receipt: Value,
    remote_snapshot: Option<&RemoteIssueSnapshot>,
) -> Result<Value, WorkbenchError> {
    let mut item = get_outbox(conn, id)?;
    let next_rev = expected_revision + 1;
    let now = now_secs();
    item["revision"] = json!(next_rev);
    item["state"] = json!("delivered");
    item["receipt"] = receipt;
    item["last_error"] = Value::Null;
    item["conflict"] = Value::Null;
    item["updated_at"] = json!(now);

    conn.execute(
        "UPDATE work_external_outbox
         SET revision=?2, state='delivered', last_error=NULL, next_attempt_at=NULL, updated_at=?3, body=?4
         WHERE id=?1 AND revision=?5",
        params![id, next_rev, now, item.to_string(), expected_revision],
    )
    .map_err(|e| WorkbenchError::new("storage_error", e.to_string()))?;

    if let (Some(snap), Some(task_id)) = (remote_snapshot, item["task_id"].as_str()) {
        if table_exists(conn, "work_external_sync") {
            let snap_json = json!(snap).to_string();
            let _ = conn.execute(
                "UPDATE work_external_sync
                 SET last_seen_json=?2, sync_state='synced', updated_at=?3,
                     body=json_set(body, '$.last_seen', json(?2), '$.sync_state', 'synced', '$.updated_at', ?3)
                 WHERE task_id=?1",
                params![task_id, snap_json, now],
            );
        }
    }

    Ok(json!({ "item": item }))
}

fn mark_conflict(
    conn: &Connection,
    id: &str,
    expected_revision: i64,
    fields: &[String],
    remote_snapshot: &RemoteIssueSnapshot,
) -> Result<Value, WorkbenchError> {
    let mut item = get_outbox(conn, id)?;
    let next_rev = expected_revision + 1;
    let now = now_secs();
    item["revision"] = json!(next_rev);
    item["state"] = json!("conflict");
    item["conflict"] = json!({
        "fields": fields,
        "remote": remote_snapshot,
    });
    item["updated_at"] = json!(now);

    conn.execute(
        "UPDATE work_external_outbox
         SET revision=?2, state='conflict', updated_at=?3, body=?4
         WHERE id=?1 AND revision=?5",
        params![id, next_rev, now, item.to_string(), expected_revision],
    )
    .map_err(|e| WorkbenchError::new("storage_error", e.to_string()))?;

    Ok(json!({ "item": item }))
}

fn mark_outcome_unknown(
    conn: &Connection,
    id: &str,
    expected_revision: i64,
    reason: &str,
) -> Result<Value, WorkbenchError> {
    let mut item = get_outbox(conn, id)?;
    let next_rev = expected_revision + 1;
    let now = now_secs();
    item["revision"] = json!(next_rev);
    item["state"] = json!("outcome_unknown");
    item["last_error"] = json!(reason);
    item["updated_at"] = json!(now);

    conn.execute(
        "UPDATE work_external_outbox
         SET revision=?2, state='outcome_unknown', last_error=?3, updated_at=?4, body=?5
         WHERE id=?1 AND revision=?6",
        params![id, next_rev, reason, now, item.to_string(), expected_revision],
    )
    .map_err(|e| WorkbenchError::new("storage_error", e.to_string()))?;

    Ok(json!({ "item": item }))
}

fn mark_failed_or_retry(
    conn: &Connection,
    id: &str,
    expected_revision: i64,
    error: &str,
    schedule_retry: bool,
    attempts: i64,
) -> Result<Value, WorkbenchError> {
    let mut item = get_outbox(conn, id)?;
    let next_rev = expected_revision + 1;
    let now = now_secs();
    let (next_state, next_attempt_at) = if schedule_retry {
        let backoff = 15i64.saturating_mul(1i64 << attempts.clamp(0, 6));
        ("pending", Some(now + backoff))
    } else {
        ("failed", None)
    };
    item["revision"] = json!(next_rev);
    item["state"] = json!(next_state);
    item["last_error"] = json!(error);
    item["next_attempt_at"] = json!(next_attempt_at);
    item["updated_at"] = json!(now);

    conn.execute(
        "UPDATE work_external_outbox
         SET revision=?2, state=?3, last_error=?4, next_attempt_at=?5, updated_at=?6, body=?7
         WHERE id=?1 AND revision=?8",
        params![
            id,
            next_rev,
            next_state,
            error,
            next_attempt_at,
            now,
            item.to_string(),
            expected_revision
        ],
    )
    .map_err(|e| WorkbenchError::new("storage_error", e.to_string()))?;

    Ok(json!({ "item": item }))
}

/// Host RPC dispatch for `external_outbox.*` and `external_sync.*`.
pub(crate) fn handle_host_method(
    state: &WorkbenchState,
    method: &str,
    raw_input: &str,
) -> Result<Value, WorkbenchError> {
    let input: Value = if raw_input.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(raw_input).map_err(|e| invalid(format!("invalid JSON: {e}")))?
    };
    match method {
        "external_outbox.list" => state.with_store(|store| {
            list_outbox(
                store.connection(),
                input["state"].as_str(),
                input["provider"].as_str(),
                input["task_id"].as_str(),
                input["limit"].as_u64().unwrap_or(50) as usize,
            )
        }),
        "external_outbox.get" => {
            let id = input["id"]
                .as_str()
                .ok_or_else(|| invalid("external_outbox.get requires id"))?;
            state.with_store(|store| Ok(json!({ "item": get_outbox(store.connection(), id)? })))
        }
        "external_outbox.confirm" => {
            let id = input["id"]
                .as_str()
                .ok_or_else(|| invalid("external_outbox.confirm requires id"))?;
            let expected_revision = input["expected_revision"]
                .as_i64()
                .ok_or_else(|| invalid("external_outbox.confirm requires expected_revision"))?;
            let outbound_opt_in = input["outbound_opt_in"].as_bool().unwrap_or(true);
            state.with_store(|store| {
                confirm_entry(store.connection(), id, expected_revision, outbound_opt_in)
            })
        }
        "external_outbox.cancel" => {
            let id = input["id"]
                .as_str()
                .ok_or_else(|| invalid("external_outbox.cancel requires id"))?;
            let expected_revision = input["expected_revision"]
                .as_i64()
                .ok_or_else(|| invalid("external_outbox.cancel requires expected_revision"))?;
            state.with_store(|store| cancel_entry(store.connection(), id, expected_revision))
        }
        "external_outbox.deliver" => deliver(state, raw_input),
        "external_sync.get" => {
            let task_id = input["task_id"]
                .as_str()
                .ok_or_else(|| invalid("external_sync.get requires task_id"))?;
            state.with_store(|store| {
                Ok(json!({
                    "item": read_task_external_provenance(store.connection(), task_id)
                }))
            })
        }
        "external_sync.upsert" => {
            let req: ExternalSyncUpsert = serde_json::from_value(input)
                .map_err(|e| invalid(format!("invalid external_sync.upsert: {e}")))?;
            state.with_store(|store| {
                Ok(json!({ "item": upsert_external_sync(store.connection(), &req)? }))
            })
        }
        other => Err(invalid(format!("unknown external outbox method {other}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::super::Inner;
    use super::*;
    use std::cell::RefCell;
    use std::path::Path;
    use std::sync::Arc;

    fn host_state(profile_path: &Path) -> WorkbenchState {
        WorkbenchState(Arc::new(Inner {
            path: Some(profile_path.to_path_buf()),
            ..Inner::default()
        }))
    }

    fn seed_task(state: &WorkbenchState, task_id: &str) {
        state
            .request(
                "repositories.put",
                &json!({
                    "id": "repo-1",
                    "request_id": "put-repo-1",
                    "expected_revision": 0,
                    "name": "repo",
                    "identity_key": "local:/tmp/repo",
                })
                .to_string(),
            )
            .unwrap();
        state
            .request(
                "items.put",
                &json!({
                    "id": task_id,
                    "request_id": format!("put-{task_id}"),
                    "expected_revision": 0,
                    "title": "[ENG-42] Fix CI",
                    "description": "Initial description",
                    "status": "ready",
                    "labels": ["tracker:linear"],
                    "repository_ids": ["repo-1"],
                    "primary_repository_id": "repo-1",
                })
                .to_string(),
            )
            .unwrap();
    }

    struct MockExternalTransport {
        reconcile_hit: RefCell<Option<Value>>,
        remote_issue: RefCell<Option<RemoteIssueSnapshot>>,
        outcomes: RefCell<Vec<ExternalDeliveryOutcome>>,
        execute_calls: RefCell<usize>,
    }

    impl MockExternalTransport {
        fn new() -> Self {
            Self {
                reconcile_hit: RefCell::new(None),
                remote_issue: RefCell::new(None),
                outcomes: RefCell::new(Vec::new()),
                execute_calls: RefCell::new(0),
            }
        }
    }

    impl ExternalOutboxTransport for MockExternalTransport {
        fn reconcile_by_idempotency_key(
            &self,
            _entry: &Value,
        ) -> Result<Option<Value>, WorkbenchError> {
            Ok(self.reconcile_hit.borrow().clone())
        }

        fn fetch_remote_issue(
            &self,
            _entry: &Value,
        ) -> Result<Option<RemoteIssueSnapshot>, WorkbenchError> {
            Ok(self.remote_issue.borrow().clone())
        }

        fn execute(&self, _entry: &Value) -> ExternalDeliveryOutcome {
            *self.execute_calls.borrow_mut() += 1;
            self.outcomes.borrow_mut().remove(0)
        }
    }

    #[test]
    fn secret_redaction_blocks_enqueue_and_never_echoes_secret() {
        let dir = tempfile::tempdir().unwrap();
        let state = host_state(&dir.path().join("profile.sqlite"));
        let fake_secret = format!("ghp_{}", "a1b2c3d4e5f6g7h8i9j0k1l2m3n4o5p6q7r8");
        let err = state
            .with_store(|store| {
                propose(
                    store.connection(),
                    &OutboxProposalRequest {
                        sync_id: None,
                        task_id: None,
                        provider: "github".into(),
                        op: "post_comment".into(),
                        repo_path: "/tmp/repo".into(),
                        repo_slug: "acme/app".into(),
                        target_ref: "pr:12".into(),
                        payload: json!({ "number": 12, "body": format!("Token: {fake_secret}") }),
                        idempotency_key: None,
                        inbox_thread_key: None,
                    },
                )
            })
            .unwrap_err();
        assert_eq!(err.code, "secret_detected");
        assert!(
            !err.message.contains(&fake_secret),
            "error must never echo secret value"
        );
    }

    #[test]
    fn unconfirmed_proposal_refuses_delivery_until_human_confirms() {
        let dir = tempfile::tempdir().unwrap();
        let state = host_state(&dir.path().join("profile.sqlite"));
        let entry = state
            .with_store(|store| {
                propose(
                    store.connection(),
                    &OutboxProposalRequest {
                        sync_id: None,
                        task_id: None,
                        provider: "gitlab".into(),
                        op: "post_comment".into(),
                        repo_path: "/tmp/repo".into(),
                        repo_slug: "acme/app".into(),
                        target_ref: "mr:7".into(),
                        payload: json!({ "number": 7, "body": "CI root cause identified." }),
                        idempotency_key: None,
                        inbox_thread_key: None,
                    },
                )
            })
            .unwrap();
        assert_eq!(entry["state"], "pending");
        assert_eq!(entry["confirmed"], false);
        let id = entry["id"].as_str().unwrap();

        let transport = MockExternalTransport::new();
        let err = deliver_with(&state, &json!({ "id": id }).to_string(), &transport, false)
            .unwrap_err();
        assert_eq!(err.code, "outbound_disabled");
        assert_eq!(*transport.execute_calls.borrow(), 0);

        // Confirm with outbound_opt_in = true (desktop host action).
        let confirmed = state
            .with_store(|store| confirm_entry(store.connection(), id, 1, true))
            .unwrap();
        assert_eq!(confirmed["item"]["confirmed"], true);

        transport
            .outcomes
            .borrow_mut()
            .push(ExternalDeliveryOutcome::Applied {
                receipt: json!({ "id": "note-99", "url": "https://gitlab.com/acme/app/-/merge_requests/7#note_99" }),
                remote_snapshot: None,
            });
        let delivered =
            deliver_with(&state, &json!({ "id": id }).to_string(), &transport, false).unwrap();
        assert_eq!(delivered["item"]["state"], "delivered");
        assert_eq!(*transport.execute_calls.borrow(), 1);
    }

    #[test]
    fn startup_sweep_moves_interrupted_delivering_to_outcome_unknown_and_reconciles() {
        let dir = tempfile::tempdir().unwrap();
        let state = host_state(&dir.path().join("profile.sqlite"));
        let entry = state
            .with_store(|store| {
                propose(
                    store.connection(),
                    &OutboxProposalRequest {
                        sync_id: None,
                        task_id: None,
                        provider: "bitbucket".into(),
                        op: "workflow_action".into(),
                        repo_path: "/tmp/repo".into(),
                        repo_slug: "acme/app".into(),
                        target_ref: "pipeline:trigger:main".into(),
                        payload: json!({ "action": "trigger", "git_ref": "main" }),
                        idempotency_key: None,
                        inbox_thread_key: None,
                    },
                )
            })
            .unwrap();
        let id = entry["id"].as_str().unwrap();
        state
            .with_store(|store| confirm_entry(store.connection(), id, 1, true))
            .unwrap();
        // Simulate crash mid-delivery.
        state
            .with_store(|store| claim_for_delivery(store.connection(), id, 2))
            .unwrap();

        let swept = sweep_delivering_on_startup(&state);
        assert_eq!(swept, 1);
        let after_sweep = state
            .with_store(|store| get_outbox(store.connection(), id))
            .unwrap();
        assert_eq!(after_sweep["state"], "outcome_unknown");

        // Reconciling by idempotency_key marks delivered without calling execute again.
        let transport = MockExternalTransport::new();
        *transport.reconcile_hit.borrow_mut() = Some(json!({ "matched_by": "idempotency_key" }));
        let reconciled =
            deliver_with(&state, &json!({ "id": id }).to_string(), &transport, false).unwrap();
        assert_eq!(reconciled["item"]["state"], "delivered");
        assert_eq!(*transport.execute_calls.borrow(), 0);
    }

    #[test]
    fn three_way_preflight_detects_remote_conflict_without_mutating() {
        let dir = tempfile::tempdir().unwrap();
        let state = host_state(&dir.path().join("profile.sqlite"));
        seed_task(&state, "ext-linear-eng-42");

        state
            .with_store(|store| {
                upsert_external_sync(
                    store.connection(),
                    &ExternalSyncUpsert {
                        task_id: "ext-linear-eng-42".into(),
                        provider: "linear".into(),
                        external_id: "lin-uuid-42".into(),
                        external_key: "ENG-42".into(),
                        external_url: "https://linear.app/acme/issue/ENG-42".into(),
                        repo_slug: String::new(),
                        outbound_opt_in: true,
                        outbox_seed: None,
                        last_seen: Some(json!({
                            "title": "Fix CI",
                            "body": "Original body",
                            "state": "open",
                            "labels": ["tracker:linear"]
                        })),
                        sync_state: Some("linked".into()),
                        updated_at_remote: None,
                    },
                )
            })
            .unwrap();

        let entry = state
            .with_store(|store| {
                propose(
                    store.connection(),
                    &OutboxProposalRequest {
                        sync_id: None,
                        task_id: Some("ext-linear-eng-42".into()),
                        provider: "linear".into(),
                        op: "update_issue".into(),
                        repo_path: "/tmp/repo".into(),
                        repo_slug: String::new(),
                        target_ref: "ENG-42".into(),
                        payload: json!({
                            "external_id": "lin-uuid-42",
                            "external_key": "ENG-42",
                            "title": "Fix CI (agent update)",
                            "state": "closed"
                        }),
                        idempotency_key: None,
                        inbox_thread_key: None,
                    },
                )
            })
            .unwrap();
        let id = entry["id"].as_str().unwrap();
        state
            .with_store(|store| confirm_entry(store.connection(), id, 1, true))
            .unwrap();

        let transport = MockExternalTransport::new();
        *transport.remote_issue.borrow_mut() = Some(RemoteIssueSnapshot {
            title: "Fix CI (human edited remotely)".into(),
            body: "Original body".into(),
            state: "open".into(),
            labels: vec!["tracker:linear".into()],
            url: Some("https://linear.app/acme/issue/ENG-42".into()),
            updated_at: Some("2026-12-09T12:00:00Z".into()),
        });

        let res =
            deliver_with(&state, &json!({ "id": id }).to_string(), &transport, false).unwrap();
        assert_eq!(res["item"]["state"], "conflict");
        assert_eq!(res["item"]["conflict"]["fields"], json!(["title"]));
        assert_eq!(*transport.execute_calls.borrow(), 0);
    }

    #[test]
    fn forbidden_workflow_actions_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let state = host_state(&dir.path().join("profile.sqlite"));
        for forbidden in ["merge", "force_push", "set_permissions"] {
            let err = state
                .with_store(|store| {
                    propose(
                        store.connection(),
                        &OutboxProposalRequest {
                            sync_id: None,
                            task_id: None,
                            provider: "github".into(),
                            op: "workflow_action".into(),
                            repo_path: "/tmp/repo".into(),
                            repo_slug: "acme/app".into(),
                            target_ref: "wf:1".into(),
                            payload: json!({ "action": forbidden }),
                            idempotency_key: None,
                            inbox_thread_key: None,
                        },
                    )
                })
                .unwrap_err();
            assert_eq!(err.code, "invalid_input", "{forbidden}");
        }
    }
}
