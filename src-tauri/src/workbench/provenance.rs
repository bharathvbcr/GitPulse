//! Structured external tracker provenance (`source_tracker`, `external_key`,
//! `external_id`, `external_url`) and read-only `work_issue_sync` linkage for
//! workbench tasks.
//!
//! Provenance is persisted in a host-owned SQLite table (`waylode_task_provenance`)
//! inside the shared `dc-store` profile so vendored `dc-store` remains untouched
//! while both the desktop UI (`items.put` / `items.get` / `items.list`) and
//! read-only `waylode-mcp` (`intake::list_tasks` / `intake::get_task`) observe
//! the exact same structured fields.
//!
//! All read helpers are strictly read-only (no DDL, no writes) and gracefully
//! return empty maps on profiles created before `waylode_task_provenance` or
//! `work_issue_sync` existed.

use super::WorkbenchError;
use dc_store::Store;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_TRACKER_LEN: usize = 64;
const MAX_KEY_LEN: usize = 128;
const MAX_EXTERNAL_ID_LEN: usize = 256;
const MAX_URL_LEN: usize = 2048;

const PROVENANCE_FIELDS: [&str; 4] = [
    "source_tracker",
    "external_key",
    "external_id",
    "external_url",
];

/// Structured external tracker metadata associated with an imported workbench task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TaskProvenance {
    pub source_tracker: String,
    pub external_key: String,
    pub external_id: String,
    pub external_url: String,
}

fn now_epoch_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn validate_optional_field(
    obj: &Map<String, Value>,
    key: &str,
    max_len: usize,
) -> Result<Option<String>, WorkbenchError> {
    let Some(val) = obj.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(raw) = val.as_str() else {
        return Err(WorkbenchError::new(
            "invalid_input",
            format!("{key} must be a string or null."),
        ));
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(WorkbenchError::new(
            "invalid_input",
            format!("{key} must not contain control characters."),
        ));
    }
    if trimmed.len() > max_len {
        return Err(WorkbenchError::new(
            "invalid_input",
            format!("{key} exceeds {max_len} bytes."),
        ));
    }
    Ok(Some(dc_redact::redact_secrets(trimmed)))
}

/// Extracts and validates optional tracker provenance fields from an `items.put`
/// payload, returning the JSON with those keys stripped so `dc-store`'s strict
/// field check accepts the write unchanged.
pub(crate) fn extract_and_strip(
    raw_input: &str,
) -> Result<(String, Option<TaskProvenance>), WorkbenchError> {
    let Ok(mut parsed) = serde_json::from_str::<Value>(raw_input) else {
        return Ok((raw_input.to_string(), None));
    };
    let Some(obj) = parsed.as_object_mut() else {
        return Ok((raw_input.to_string(), None));
    };
    if !PROVENANCE_FIELDS.iter().any(|k| obj.contains_key(*k)) {
        return Ok((raw_input.to_string(), None));
    }

    let source_tracker = validate_optional_field(obj, "source_tracker", MAX_TRACKER_LEN)?;
    let external_key = validate_optional_field(obj, "external_key", MAX_KEY_LEN)?;
    let external_id = validate_optional_field(obj, "external_id", MAX_EXTERNAL_ID_LEN)?;
    let external_url = validate_optional_field(obj, "external_url", MAX_URL_LEN)?;

    for key in PROVENANCE_FIELDS {
        obj.remove(key);
    }

    let stripped = serde_json::to_string(&parsed)
        .map_err(|e| WorkbenchError::new("invalid_input", e.to_string()))?;

    let prov = if source_tracker.is_some()
        || external_key.is_some()
        || external_id.is_some()
        || external_url.is_some()
    {
        Some(TaskProvenance {
            source_tracker: source_tracker.unwrap_or_default(),
            external_key: external_key.unwrap_or_default(),
            external_id: external_id.unwrap_or_default(),
            external_url: external_url.unwrap_or_default(),
        })
    } else {
        None
    };

    Ok((stripped, prov))
}

/// Persists structured tracker provenance for `task_id` in the host-owned
/// `waylode_task_provenance` table. Only called on writable store handles.
pub(crate) fn upsert_provenance(
    store: &Store,
    task_id: &str,
    prov: &TaskProvenance,
) -> Result<(), WorkbenchError> {
    let conn = store.connection();
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS waylode_task_provenance (
            task_id TEXT PRIMARY KEY NOT NULL,
            source_tracker TEXT NOT NULL,
            external_key TEXT NOT NULL,
            external_id TEXT NOT NULL,
            external_url TEXT NOT NULL,
            updated_at INTEGER NOT NULL
        );",
    )
    .map_err(|e| {
        WorkbenchError::new("store_error", format!("create task provenance table: {e}"))
    })?;

    conn.execute(
        "INSERT INTO waylode_task_provenance
            (task_id, source_tracker, external_key, external_id, external_url, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(task_id) DO UPDATE SET
            source_tracker = CASE WHEN excluded.source_tracker <> '' THEN excluded.source_tracker ELSE waylode_task_provenance.source_tracker END,
            external_key   = CASE WHEN excluded.external_key   <> '' THEN excluded.external_key   ELSE waylode_task_provenance.external_key   END,
            external_id    = CASE WHEN excluded.external_id    <> '' THEN excluded.external_id    ELSE waylode_task_provenance.external_id    END,
            external_url   = CASE WHEN excluded.external_url   <> '' THEN excluded.external_url   ELSE waylode_task_provenance.external_url   END,
            updated_at     = excluded.updated_at",
        params![
            task_id,
            prov.source_tracker,
            prov.external_key,
            prov.external_id,
            prov.external_url,
            now_epoch_s(),
        ],
    )
    .map_err(|e| WorkbenchError::new("store_error", format!("upsert task provenance: {e}")))?;

    Ok(())
}

fn table_exists(store: &Store, table_name: &str) -> bool {
    store
        .connection()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            [table_name],
            |r| r.get::<_, bool>(0),
        )
        .unwrap_or(false)
}

/// Read-only batch lookup of persisted tracker provenance for `task_ids`.
pub(crate) fn read_provenance_batch(
    store: &Store,
    task_ids: &[&str],
) -> HashMap<String, TaskProvenance> {
    let mut out = HashMap::new();
    if task_ids.is_empty() || !table_exists(store, "waylode_task_provenance") {
        return out;
    }
    let Ok(ids_json) = serde_json::to_string(task_ids) else {
        return out;
    };
    let Ok(mut stmt) = store.connection().prepare(
        "SELECT task_id, source_tracker, external_key, external_id, external_url
           FROM waylode_task_provenance
          WHERE task_id IN (SELECT value FROM json_each(?1))",
    ) else {
        return out;
    };
    let Ok(rows) = stmt.query_map([ids_json], |row| {
        Ok((
            row.get::<_, String>(0)?,
            TaskProvenance {
                source_tracker: row.get(1)?,
                external_key: row.get(2)?,
                external_id: row.get(3)?,
                external_url: row.get(4)?,
            },
        ))
    }) else {
        return out;
    };
    for row in rows.flatten() {
        out.insert(row.0, row.1);
    }
    out
}

/// Attaches structured tracker provenance fields onto a serialized task object.
pub(crate) fn attach_provenance(obj: &mut Map<String, Value>, prov: &TaskProvenance) {
    if !prov.source_tracker.is_empty() {
        obj.insert("source_tracker".to_string(), json!(prov.source_tracker));
    }
    if !prov.external_key.is_empty() {
        obj.insert("external_key".to_string(), json!(prov.external_key));
    }
    if !prov.external_id.is_empty() {
        obj.insert("external_id".to_string(), json!(prov.external_id));
    }
    if !prov.external_url.is_empty() {
        obj.insert("external_url".to_string(), json!(prov.external_url));
    }
}

/// Enriches a single `items.get` / `items.put` response (`{ ok, item }`) with
/// persisted tracker provenance when present.
pub(crate) fn enrich_item_response(store: &Store, payload: &mut Value) {
    let Some(id) = payload["item"]["id"].as_str().map(str::to_owned) else {
        return;
    };
    let map = read_provenance_batch(store, &[id.as_str()]);
    if let Some(prov) = map.get(&id) {
        if let Some(obj) = payload["item"].as_object_mut() {
            attach_provenance(obj, prov);
        }
    }
}

/// Enriches an `items.list` response (`{ ok, items: [...] }`) with persisted
/// tracker provenance when present.
pub(crate) fn enrich_list_response(store: &Store, payload: &mut Value) {
    let Some(items) = payload["items"].as_array() else {
        return;
    };
    let ids: Vec<String> = items
        .iter()
        .filter_map(|item| item["id"].as_str().map(str::to_owned))
        .collect();
    if ids.is_empty() {
        return;
    }
    let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let map = read_provenance_batch(store, &id_refs);
    if map.is_empty() {
        return;
    }
    if let Some(items_mut) = payload["items"].as_array_mut() {
        for item in items_mut {
            if let Some(id) = item["id"].as_str().map(str::to_owned) {
                if let Some(prov) = map.get(&id) {
                    if let Some(obj) = item.as_object_mut() {
                        attach_provenance(obj, prov);
                    }
                }
            }
        }
    }
}

/// Read-only batch lookup of `work_issue_sync` records for `task_ids`.
///
/// Returns a map from `task_id` to the parsed `work_issue_sync.body` JSON
/// augmented with `has_pending_proposal: bool`. Never runs DDL or writes.
pub(crate) fn read_issue_sync_batch(store: &Store, task_ids: &[&str]) -> HashMap<String, Value> {
    let mut out = HashMap::new();
    if task_ids.is_empty() || !table_exists(store, "work_issue_sync") {
        return out;
    }
    let Ok(ids_json) = serde_json::to_string(task_ids) else {
        return out;
    };
    let Ok(mut stmt) = store.connection().prepare(
        "SELECT task_id, body
           FROM work_issue_sync
          WHERE task_id IN (SELECT value FROM json_each(?1))",
    ) else {
        return out;
    };
    let Ok(rows) = stmt.query_map([ids_json], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    }) else {
        return out;
    };
    for (task_id, raw_body) in rows.flatten() {
        if let Ok(mut parsed) = serde_json::from_str::<Value>(&raw_body) {
            if let Some(obj) = parsed.as_object_mut() {
                let has_pending = obj.get("pending_proposal").is_some_and(Value::is_object);
                obj.insert("has_pending_proposal".to_string(), json!(has_pending));
            }
            out.insert(task_id, parsed);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use crate::workbench::{intake, WorkbenchState};

    fn init_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("repo dir");
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(dir.path())
            .status_locked()
            .expect("git init");
        assert!(status.success());
        crate::test_support::trust_repo(dir.path());
        dir
    }

    #[test]
    fn items_put_persists_provenance_and_readonly_intake_returns_provenance_and_issue_sync() {
        let repo_dir = init_repo();
        let repo_path = repo_dir.path().to_str().unwrap();
        let profile_dir = tempfile::tempdir().expect("profile dir");
        let db_path = profile_dir.path().join("workbench.sqlite");

        let host = WorkbenchState::for_profile(&db_path);
        let local = crate::workbench::intake::resolve_for_agent(repo_path).expect("resolve repo");
        host.request(
            "repositories.put",
            &json!({
                "id": "repo-1",
                "request_id": "req-repo-1",
                "expected_revision": 0,
                "name": "waylode",
                "identity_key": local.identity,
            })
            .to_string(),
        )
        .expect("register repo");

        // 1. Imported task with structured tracker provenance.
        let put_imported = host
            .request(
                "items.put",
                &json!({
                    "id": "ext-linear-eng-42",
                    "request_id": "req-imp-1",
                    "expected_revision": 0,
                    "title": "[ENG-42] Bridge forge snapshots",
                    "description": "Imported from Linear",
                    "status": "ready",
                    "priority": 1,
                    "repository_ids": ["repo-1"],
                    "primary_repository_id": "repo-1",
                    "source_tracker": "linear",
                    "external_key": "ENG-42",
                    "external_id": "lin-uuid-42",
                    "external_url": "https://linear.app/acme/issue/ENG-42",
                })
                .to_string(),
            )
            .expect("put imported task");
        assert_eq!(put_imported["item"]["source_tracker"], "linear");
        assert_eq!(put_imported["item"]["external_key"], "ENG-42");
        assert_eq!(put_imported["item"]["external_id"], "lin-uuid-42");
        assert_eq!(
            put_imported["item"]["external_url"],
            "https://linear.app/acme/issue/ENG-42"
        );

        // Subsequent edit omitting provenance preserves persisted provenance.
        let edited = host
            .request(
                "items.put",
                &json!({
                    "id": "ext-linear-eng-42",
                    "request_id": "req-imp-2",
                    "expected_revision": 1,
                    "title": "[ENG-42] Bridge forge snapshots (updated)",
                    "description": "Imported from Linear",
                    "status": "in_progress",
                    "priority": 1,
                    "repository_ids": ["repo-1"],
                    "primary_repository_id": "repo-1",
                })
                .to_string(),
            )
            .expect("edit imported task");
        assert_eq!(edited["item"]["source_tracker"], "linear");
        assert_eq!(edited["item"]["external_key"], "ENG-42");

        // 2. Local-only task (no provenance, no issue_sync).
        let put_local = host
            .request(
                "items.put",
                &json!({
                    "id": "local-task-1",
                    "request_id": "req-local-1",
                    "expected_revision": 0,
                    "title": "Local cleanup",
                    "description": "Purely local task",
                    "status": "ready",
                    "priority": 2,
                    "repository_ids": ["repo-1"],
                    "primary_repository_id": "repo-1",
                })
                .to_string(),
            )
            .expect("put local task");
        assert!(put_local["item"].get("source_tracker").is_none());

        // 3. Link a GitHub issue via work_issue_sync on the imported task.
        host.request(
            "github_sync.link",
            &json!({
                "id": "sync-42",
                "request_id": "req-sync-42",
                "expected_revision": 0,
                "task_id": "ext-linear-eng-42",
                "repo_slug": "acme/waylode",
                "issue_number": 42,
                "issue_url": "https://github.com/acme/waylode/issues/42",
                "outbound_opt_in": false,
            })
            .to_string(),
        )
        .expect("link issue sync");

        // 4. Open dc-store READ-ONLY (exact waylode-mcp contract) and call intake::list_tasks & get_task.
        let mut ro_store = Store::open_readonly(&db_path).expect("open readonly");
        ro_store.refuse_workbench_upgrades();

        let listed = intake::list_tasks(&ro_store, repo_path, None, false, 50, None)
            .expect("list_tasks readonly");
        let tasks = listed["tasks"].as_array().expect("tasks array");
        assert_eq!(tasks.len(), 2);

        let imported_row = tasks
            .iter()
            .find(|t| t["item_id"] == "ext-linear-eng-42")
            .expect("imported row");
        assert_eq!(imported_row["source_tracker"], "linear");
        assert_eq!(imported_row["external_key"], "ENG-42");
        assert_eq!(imported_row["external_id"], "lin-uuid-42");
        assert_eq!(
            imported_row["external_url"],
            "https://linear.app/acme/issue/ENG-42"
        );
        assert_eq!(imported_row["issue_sync"]["repo_slug"], "acme/waylode");
        assert_eq!(imported_row["issue_sync"]["issue_number"], 42);
        assert_eq!(imported_row["issue_sync"]["has_pending_proposal"], false);

        let local_row = tasks
            .iter()
            .find(|t| t["item_id"] == "local-task-1")
            .expect("local row");
        assert!(local_row.get("source_tracker").is_none());
        assert!(local_row.get("issue_sync").is_none());

        let got_imported =
            intake::get_task(&ro_store, repo_path, "ext-linear-eng-42").expect("get_task imported");
        assert_eq!(got_imported["task"]["source_tracker"], "linear");
        assert_eq!(got_imported["task"]["external_key"], "ENG-42");
        assert_eq!(got_imported["issue_sync"]["repo_slug"], "acme/waylode");
        assert_eq!(got_imported["issue_sync"]["issue_number"], 42);

        let got_local =
            intake::get_task(&ro_store, repo_path, "local-task-1").expect("get_task local");
        assert!(got_local["task"].get("source_tracker").is_none());
        assert!(got_local.get("issue_sync").is_none());
    }
}
