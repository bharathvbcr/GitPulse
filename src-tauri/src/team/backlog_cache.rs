//! Isolated SQLite cache (`space-backlog-cache.sqlite`) for indexing Space
//! backlogs from `refs/waylode/space/<space_id>/backlog`.
//!
//! # Isolation Invariant
//! This database is completely separate from single-user `workbench.sqlite`
//! tables. Space tasks are NEVER written to `workbench.sqlite`, and never
//! fall back to `items.first()` or auto-bind to an arbitrary local repository
//! or working branch.

use super::backlog_git::{backlog_ref_name, read_tree_snapshot, resolve_ref_oid};
use super::roster::{validate_assignee_against_roster, verify_roster_manifest, RosterVerification};
use super::state::unix_now_secs;
use super::types::{
    SpaceBacklogListResult, SpaceBacklogLocalBinding, SpaceTaskRecord, SpaceTaskSummary,
};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const CACHE_DB_NAME: &str = "space-backlog-cache.sqlite";

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS space_backlog_meta (
    space_id TEXT NOT NULL,
    repo_key TEXT NOT NULL,
    indexed_oid TEXT,
    roster_version INTEGER NOT NULL DEFAULT 0,
    roster_verified INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (space_id, repo_key)
);

CREATE TABLE IF NOT EXISTS space_backlog_tasks (
    space_id TEXT NOT NULL,
    repo_key TEXT NOT NULL,
    task_uid TEXT NOT NULL,
    title TEXT NOT NULL,
    status TEXT NOT NULL,
    priority INTEGER NOT NULL,
    assignee TEXT,
    assignee_verified INTEGER NOT NULL DEFAULT 1,
    warnings_json TEXT NOT NULL DEFAULT '[]',
    archived INTEGER NOT NULL DEFAULT 0,
    deleted INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    PRIMARY KEY (space_id, repo_key, task_uid)
);

CREATE TABLE IF NOT EXISTS space_task_local_bindings (
    space_id TEXT NOT NULL,
    task_uid TEXT NOT NULL,
    repo_path TEXT NOT NULL,
    branch_name TEXT NOT NULL,
    bound_at INTEGER NOT NULL,
    PRIMARY KEY (space_id, task_uid)
);
"#;

/// Isolated Space backlog cache backed by `space-backlog-cache.sqlite`.
pub struct SpaceBacklogCache {
    path: PathBuf,
}

impl SpaceBacklogCache {
    pub fn open_in(config_dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(config_dir)
            .map_err(|e| format!("failed to create Space backlog cache dir: {e}"))?;
        let path = config_dir.join(CACHE_DB_NAME);
        let conn = Self::connect(&path)?;
        conn.execute_batch(SCHEMA_SQL)
            .map_err(|e| format!("failed to initialize space-backlog-cache.sqlite: {e}"))?;
        Ok(Self { path })
    }

    fn connect(path: &Path) -> Result<Connection, String> {
        let conn = Connection::open(path)
            .map_err(|e| format!("failed to open space-backlog-cache.sqlite: {e}"))?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(|e| format!("failed to enable WAL on space-backlog-cache.sqlite: {e}"))?;
        conn.pragma_update(None, "busy_timeout", 5000)
            .map_err(|e| format!("failed to set busy_timeout: {e}"))?;
        Ok(conn)
    }

    /// Indexes `refs/waylode/space/<space_id>/backlog` in `repo` into the
    /// isolated cache (skipping re-index when `indexed_oid == head_oid`), and
    /// returns all cached Space tasks with roster verification status and
    /// explicit opt-in local branch bindings.
    pub fn sync_and_list(
        &self,
        repo: &Path,
        repo_key: &str,
        space_id: &str,
        pinned_identities: &BTreeMap<String, String>,
        include_tombstoned: bool,
    ) -> Result<SpaceBacklogListResult, String> {
        let ref_name = backlog_ref_name(space_id)?;
        let head_oid = resolve_ref_oid(repo, &ref_name)?;
        let mut conn = Self::connect(&self.path)?;

        let cached_meta: Option<(Option<String>, u64, bool)> = conn
            .query_row(
                "SELECT indexed_oid, roster_version, roster_verified FROM space_backlog_meta WHERE space_id = ?1 AND repo_key = ?2",
                params![space_id, repo_key],
                |row| Ok((row.get(0)?, row.get::<_, i64>(1)? as u64, row.get::<_, i64>(2)? != 0)),
            )
            .optional()
            .map_err(|e| format!("failed to read space_backlog_meta: {e}"))?;

        let needs_reindex = match (&cached_meta, &head_oid) {
            (Some((Some(cached), _, _)), Some(head)) => cached != head,
            (Some((None, _, _)), None) => false,
            _ => true,
        };

        let (roster_version, roster_verified) = if needs_reindex {
            let now = unix_now_secs();
            let tx = conn
                .transaction()
                .map_err(|e| format!("failed to start cache transaction: {e}"))?;

            tx.execute(
                "DELETE FROM space_backlog_tasks WHERE space_id = ?1 AND repo_key = ?2",
                params![space_id, repo_key],
            )
            .map_err(|e| format!("failed to clear stale cached tasks: {e}"))?;

            let mut r_ver = 0u64;
            let mut r_ok = false;

            if let Some(oid) = head_oid.as_deref() {
                let snapshot = read_tree_snapshot(repo, oid)?;
                let roster_ref = snapshot.roster.as_ref();
                if let Some(manifest) = roster_ref {
                    r_ver = manifest.version;
                    r_ok = matches!(
                        verify_roster_manifest(manifest, space_id, pinned_identities),
                        RosterVerification::Verified { .. }
                    );
                }

                for task in snapshot.tasks.values() {
                    let mut warnings = Vec::new();
                    let assignee_verified = match (&task.assignee, roster_ref) {
                        (None, _) => true,
                        (Some(assignee), Some(manifest)) => {
                            match validate_assignee_against_roster(
                                Some(assignee),
                                manifest,
                                space_id,
                                pinned_identities,
                            ) {
                                Ok(()) => true,
                                Err(msg) => {
                                    warnings.push(msg);
                                    false
                                }
                            }
                        }
                        (Some(assignee), None) => {
                            warnings.push(format!(
                                "Assignee '{assignee}' could not be verified: signed roster manifest missing"
                            ));
                            false
                        }
                    };
                    let archived = task
                        .tombstone
                        .as_ref()
                        .is_some_and(|t| t.state == "archived");
                    let deleted = task
                        .tombstone
                        .as_ref()
                        .is_some_and(|t| t.state == "deleted");
                    let payload_json = serde_json::to_string(task)
                        .map_err(|e| format!("failed to encode task for cache: {e}"))?;
                    let warnings_json =
                        serde_json::to_string(&warnings).unwrap_or_else(|_| "[]".to_string());

                    tx.execute(
                        "INSERT INTO space_backlog_tasks
                         (space_id, repo_key, task_uid, title, status, priority, assignee, assignee_verified, warnings_json, archived, deleted, updated_at, payload_json)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                        params![
                            space_id,
                            repo_key,
                            task.task_uid,
                            task.title,
                            task.status,
                            task.priority as i64,
                            task.assignee,
                            if assignee_verified { 1i64 } else { 0i64 },
                            warnings_json,
                            if archived { 1i64 } else { 0i64 },
                            if deleted { 1i64 } else { 0i64 },
                            task.updated_at,
                            payload_json,
                        ],
                    )
                    .map_err(|e| format!("failed to insert cached Space task: {e}"))?;
                }
            }

            tx.execute(
                "INSERT INTO space_backlog_meta (space_id, repo_key, indexed_oid, roster_version, roster_verified, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(space_id, repo_key) DO UPDATE SET
                    indexed_oid = excluded.indexed_oid,
                    roster_version = excluded.roster_version,
                    roster_verified = excluded.roster_verified,
                    updated_at = excluded.updated_at",
                params![
                    space_id,
                    repo_key,
                    head_oid,
                    r_ver as i64,
                    if r_ok { 1i64 } else { 0i64 },
                    now,
                ],
            )
            .map_err(|e| format!("failed to update space_backlog_meta: {e}"))?;

            tx.commit()
                .map_err(|e| format!("failed to commit cache transaction: {e}"))?;
            (r_ver, r_ok)
        } else {
            cached_meta.map(|(_, v, ok)| (v, ok)).unwrap_or((0, false))
        };

        // Load explicit opt-in local branch bindings for this Space.
        let mut bindings: BTreeMap<String, SpaceBacklogLocalBinding> = BTreeMap::new();
        {
            let mut stmt = conn
                .prepare(
                    "SELECT task_uid, repo_path, branch_name, bound_at FROM space_task_local_bindings WHERE space_id = ?1",
                )
                .map_err(|e| format!("failed to query local bindings: {e}"))?;
            let rows = stmt
                .query_map(params![space_id], |row| {
                    Ok(SpaceBacklogLocalBinding {
                        space_id: space_id.to_string(),
                        task_uid: row.get(0)?,
                        repo_path: row.get(1)?,
                        branch_name: row.get(2)?,
                        bound_at: row.get(3)?,
                    })
                })
                .map_err(|e| format!("failed to read local bindings: {e}"))?;
            for r in rows {
                let b = r.map_err(|e| format!("failed to decode local binding: {e}"))?;
                bindings.insert(b.task_uid.clone(), b);
            }
        }

        // Read cached tasks.
        let sql = if include_tombstoned {
            "SELECT payload_json, assignee_verified, warnings_json FROM space_backlog_tasks
             WHERE space_id = ?1 AND repo_key = ?2
             ORDER BY priority ASC, updated_at DESC"
        } else {
            "SELECT payload_json, assignee_verified, warnings_json FROM space_backlog_tasks
             WHERE space_id = ?1 AND repo_key = ?2 AND archived = 0 AND deleted = 0
             ORDER BY priority ASC, updated_at DESC"
        };
        let mut stmt = conn
            .prepare(sql)
            .map_err(|e| format!("failed to prepare Space backlog query: {e}"))?;
        let rows = stmt
            .query_map(params![space_id, repo_key], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)? != 0,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| format!("failed to query Space backlog cache: {e}"))?;

        let mut tasks = Vec::new();
        for row in rows {
            let (payload_json, assignee_verified, warnings_json) =
                row.map_err(|e| format!("failed to read cached task row: {e}"))?;
            let task: SpaceTaskRecord = serde_json::from_str(&payload_json)
                .map_err(|e| format!("failed to decode cached Space task: {e}"))?;
            let validation_warnings: Vec<String> =
                serde_json::from_str(&warnings_json).unwrap_or_default();
            let local_binding = bindings.get(&task.task_uid).cloned();
            tasks.push(SpaceTaskSummary {
                task,
                assignee_verified,
                validation_warnings,
                local_binding,
            });
        }

        Ok(SpaceBacklogListResult {
            space_id: space_id.to_string(),
            ref_name,
            head_oid,
            roster_verified,
            roster_version,
            tasks,
        })
    }

    /// Explicitly binds a Space task to a local working branch when the
    /// engineer chooses "Start local work".
    pub fn bind_local_branch(
        &self,
        space_id: &str,
        task_uid: &str,
        repo_path: &str,
        branch_name: &str,
    ) -> Result<SpaceBacklogLocalBinding, String> {
        let branch = branch_name.trim();
        if branch.is_empty() || branch.chars().any(char::is_control) {
            return Err("Branch name must be non-empty printable text".to_string());
        }
        let now = unix_now_secs();
        let conn = Self::connect(&self.path)?;
        conn.execute(
            "INSERT INTO space_task_local_bindings (space_id, task_uid, repo_path, branch_name, bound_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(space_id, task_uid) DO UPDATE SET
                repo_path = excluded.repo_path,
                branch_name = excluded.branch_name,
                bound_at = excluded.bound_at",
            params![space_id, task_uid, repo_path, branch, now],
        )
        .map_err(|e| format!("failed to bind Space task to local branch: {e}"))?;
        Ok(SpaceBacklogLocalBinding {
            space_id: space_id.to_string(),
            task_uid: task_uid.to_string(),
            repo_path: repo_path.to_string(),
            branch_name: branch.to_string(),
            bound_at: now,
        })
    }

    /// Removes an explicit local branch binding for a Space task.
    pub fn unbind_local_branch(&self, space_id: &str, task_uid: &str) -> Result<(), String> {
        let conn = Self::connect(&self.path)?;
        conn.execute(
            "DELETE FROM space_task_local_bindings WHERE space_id = ?1 AND task_uid = ?2",
            params![space_id, task_uid],
        )
        .map_err(|e| format!("failed to unbind Space task from local branch: {e}"))?;
        Ok(())
    }
}
