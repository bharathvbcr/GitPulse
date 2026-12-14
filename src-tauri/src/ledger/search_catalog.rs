//! Global user-level SQLite FTS5 search catalog (`~/.devcouncil/search_index.sqlite`).
//!
//! Consolidates cross-session search across all trusted repositories, linked
//! worktrees, all six launchers (`claude`, `codex`, `manvi`, `grok`, `agy`,
//! `shell`), durable ledger events, and turn checkpoints into a single
//! `0600`-permission WAL SQLite FTS5 database.
//!
//! Guardrails:
//! - Every document passes dual-scrubbing (`dc_redact::redact_secrets` +
//!   `crate::ledger::redact::text`) before writing to disk.
//! - `ledger.sqlite` stays per-repository and action-only; prose and PTY output
//!   live exclusively in this global catalog.
//! - Workspace queries enforce repository trust and per-repository exclusions.
//! - Retention pruning and `trim_sqlite_connection` keep DB and WAL sizes bounded.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

#[cfg(feature = "gui")]
use crate::commands::off_thread;
use crate::engine::turn_checkpoint;
use crate::idle_trim::trim_sqlite_connection;
use crate::ingest::catalog_adapters::{
    all_adapters, AdapterCursorStore, CatalogDoc, SearchCatalogAdapter,
};
#[cfg(feature = "gui")]
use crate::ipc_error::{CommandError, IpcError};
use crate::ledger::transcript_fts::{
    build_fts5_match_query, resolve_repo_anchor, DEFAULT_FTS_LIMIT, MAX_FTS_LIMIT,
};
use crate::ledger::{self, EventQuery};

/// Default document retention window (30 days).
pub const DEFAULT_RETENTION_SECS: i64 = 30 * 24 * 60 * 60;
/// Hard ceiling on total documents retained in the global catalog.
pub const MAX_CATALOG_DOCS: i64 = 200_000;
/// Background incremental sync cadence.
#[cfg(feature = "gui")]
const BACKGROUND_SYNC_INTERVAL: Duration = Duration::from_secs(45);

const GLOBAL_FTS_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS fts_docs (
    doc_id         TEXT PRIMARY KEY,
    repo_anchor    TEXT NOT NULL,
    worktree_path  TEXT NOT NULL,
    launcher       TEXT NOT NULL,
    source_kind    TEXT NOT NULL,
    session_id     TEXT NOT NULL,
    file_path      TEXT,
    checkpoint_ref TEXT,
    timestamp      TEXT NOT NULL,
    body           TEXT NOT NULL,
    indexed_at     INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_global_fts_repo ON fts_docs(repo_anchor);
CREATE INDEX IF NOT EXISTS idx_global_fts_session ON fts_docs(session_id, timestamp);
CREATE INDEX IF NOT EXISTS idx_global_fts_indexed_at ON fts_docs(indexed_at);

CREATE TABLE IF NOT EXISTS fts_sync_state (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS fts_excluded_repos (
    repo_anchor TEXT PRIMARY KEY,
    excluded_at TEXT NOT NULL
);

CREATE VIRTUAL TABLE IF NOT EXISTS provenance_fts USING fts5(
    doc_id UNINDEXED,
    repo_anchor,
    worktree_path,
    launcher,
    source_kind,
    session_id,
    file_path,
    timestamp UNINDEXED,
    body,
    tokenize='unicode61'
);
"#;

/// Ranked search hit returned from the global FTS5 catalog.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GlobalSearchHit {
    pub doc_id: String,
    pub repo_anchor: String,
    pub worktree_path: String,
    pub launcher: String,
    pub source_kind: String,
    pub session_id: String,
    pub file_path: Option<String>,
    pub checkpoint_ref: Option<String>,
    pub timestamp: String,
    pub snippet: String,
    pub score: f64,
}

/// Response envelope for a workspace-wide global search query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GlobalSearchResponse {
    pub hits: Vec<GlobalSearchHit>,
    pub repos: Vec<String>,
    pub excluded_repos: Vec<String>,
    pub total_docs: usize,
}

/// Surrounding turn from the same session shown in the split preview pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalSearchContextTurn {
    pub doc_id: String,
    pub launcher: String,
    pub source_kind: String,
    pub file_path: Option<String>,
    pub timestamp: String,
    pub body: String,
    pub is_selected: bool,
}

/// Full redacted context preview for a selected search hit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalSearchPreview {
    pub doc_id: String,
    pub repo_anchor: String,
    pub worktree_path: String,
    pub launcher: String,
    pub source_kind: String,
    pub session_id: String,
    pub file_path: Option<String>,
    pub checkpoint_ref: Option<String>,
    pub timestamp: String,
    pub body: String,
    pub surrounding_turns: Vec<GlobalSearchContextTurn>,
}

/// Optional filter criteria for [`GlobalSearchCatalog::search_filtered`].
#[derive(Debug, Clone, Default)]
pub struct GlobalSearchFilter {
    pub repo_anchor: Option<String>,
    pub launcher: Option<String>,
    pub source_kind: Option<String>,
    pub limit: usize,
}

/// Canonical path to the user-level global search catalog:
/// `~/.devcouncil/search_index.sqlite` (or `WAYLODE_SEARCH_INDEX_PATH` override).
pub fn global_search_db_path() -> Result<PathBuf, String> {
    if let Some(override_path) =
        crate::env_compat::var_os_compat("WAYLODE_SEARCH_INDEX_PATH", "GITPULSE_SEARCH_INDEX_PATH")
    {
        return Ok(PathBuf::from(override_path));
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "cannot resolve user home directory for search_index.sqlite".to_string())?;
    Ok(home.join(".devcouncil").join("search_index.sqlite"))
}

/// Dual-scrubbing pipeline required before writing any field to the global catalog.
pub fn scrub_for_catalog(raw: &str) -> String {
    let stage1 = dc_redact::redact_secrets(raw);
    crate::ledger::redact::text(&stage1)
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn looks_like_path(raw: &str) -> bool {
    !raw.contains(' ') && (raw.contains('/') || raw.contains('.'))
}

#[cfg(unix)]
fn enforce_private_permissions(db_path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Some(parent) = db_path.parent() {
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }
    if db_path.exists() {
        let _ = std::fs::set_permissions(db_path, std::fs::Permissions::from_mode(0o600));
    }
}

#[cfg(not(unix))]
fn enforce_private_permissions(_db_path: &Path) {}

/// Handle wrapping the user-level global WAL SQLite FTS5 catalog.
pub struct GlobalSearchCatalog {
    conn: Connection,
}

struct SqliteCursorStore<'a> {
    conn: &'a Connection,
}

impl AdapterCursorStore for SqliteCursorStore<'_> {
    fn get_cursor(&self, key: &str) -> Option<String> {
        self.conn
            .query_row(
                "SELECT value FROM fts_sync_state WHERE key = ?1",
                params![key],
                |row| row.get::<_, String>(0),
            )
            .ok()
    }

    fn set_cursor(&mut self, key: &str, value: &str) {
        let _ = self.conn.execute(
            "INSERT INTO fts_sync_state (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        );
    }
}

impl GlobalSearchCatalog {
    /// Opens (or creates) the global FTS5 catalog at `db_path` with `0600`
    /// permissions on Unix and WAL mode enabled.
    pub fn open(db_path: &Path) -> Result<Self, String> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        let conn =
            Connection::open(db_path).map_err(|e| format!("open {}: {e}", db_path.display()))?;
        enforce_private_permissions(db_path);
        crate::engine::sqlite_wal::enter_wal(&conn, crate::engine::sqlite_wal::LEDGER_WAL_PATIENCE)
            .map_err(|e| format!("wal pragma {}: {e}", db_path.display()))?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(|e| format!("synchronous pragma: {e}"))?;
        conn.execute_batch(GLOBAL_FTS_SCHEMA)
            .map_err(|e| format!("init global FTS5 schema: {e}"))?;
        enforce_private_permissions(db_path);
        Ok(Self { conn })
    }

    /// Opens the default `~/.devcouncil/search_index.sqlite` catalog.
    pub fn open_default() -> Result<Self, String> {
        let path = global_search_db_path()?;
        Self::open(&path)
    }

    /// Opens an in-memory catalog for deterministic unit tests.
    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
        conn.execute_batch(GLOBAL_FTS_SCHEMA)
            .map_err(|e| e.to_string())?;
        Ok(Self { conn })
    }

    /// Returns the set of canonical `repo_anchor` paths explicitly excluded from indexing and search.
    pub fn list_excluded_repos(&self) -> Result<Vec<String>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT repo_anchor FROM fts_excluded_repos ORDER BY repo_anchor ASC")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// Excludes or re-includes a repository anchor. Excluding immediately purges
    /// any previously indexed documents for that repository anchor.
    pub fn set_repo_excluded(
        &mut self,
        repo_path: &str,
        excluded: bool,
    ) -> Result<Vec<String>, String> {
        let anchor = resolve_repo_anchor(Path::new(repo_path))
            .to_string_lossy()
            .into_owned();
        if excluded {
            let ts = crate::ledger::ids::iso8601_utc((now_unix_secs() as u64).saturating_mul(1000));
            let tx = self.conn.transaction().map_err(|e| e.to_string())?;
            tx.execute(
                "INSERT INTO fts_excluded_repos (repo_anchor, excluded_at) VALUES (?1, ?2)
                 ON CONFLICT(repo_anchor) DO UPDATE SET excluded_at = excluded.excluded_at",
                params![anchor, ts],
            )
            .map_err(|e| e.to_string())?;
            tx.execute(
                "DELETE FROM provenance_fts WHERE repo_anchor = ?1",
                params![anchor],
            )
            .map_err(|e| e.to_string())?;
            tx.execute(
                "DELETE FROM fts_docs WHERE repo_anchor = ?1",
                params![anchor],
            )
            .map_err(|e| e.to_string())?;
            tx.commit().map_err(|e| e.to_string())?;
            let _ = self.checkpoint_wal_truncated();
        } else {
            self.conn
                .execute(
                    "DELETE FROM fts_excluded_repos WHERE repo_anchor = ?1",
                    params![anchor],
                )
                .map_err(|e| e.to_string())?;
        }
        self.list_excluded_repos()
    }

    /// Upserts a batch of [`CatalogDoc`] items with dual-scrubbing, skipping any
    /// document belonging to an excluded repository, then runs bounded WAL checkpointing.
    pub fn index_docs(&mut self, docs: &[CatalogDoc]) -> Result<usize, String> {
        self.index_docs_at(docs, now_unix_secs())
    }

    /// Same as [`index_docs`] with an explicit `indexed_at` Unix timestamp (useful in retention tests).
    pub fn index_docs_at(&mut self, docs: &[CatalogDoc], indexed_at: i64) -> Result<usize, String> {
        if docs.is_empty() {
            return Ok(0);
        }
        let excluded: HashSet<String> = self
            .list_excluded_repos()
            .unwrap_or_default()
            .into_iter()
            .collect();

        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("begin global FTS tx: {e}"))?;
        let mut count = 0usize;
        {
            let mut del_fts = tx
                .prepare("DELETE FROM provenance_fts WHERE doc_id = ?1")
                .map_err(|e| e.to_string())?;
            let mut ins_doc = tx
                .prepare(
                    "INSERT INTO fts_docs (
                        doc_id, repo_anchor, worktree_path, launcher, source_kind,
                        session_id, file_path, checkpoint_ref, timestamp, body, indexed_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                     ON CONFLICT(doc_id) DO UPDATE SET
                        repo_anchor    = excluded.repo_anchor,
                        worktree_path  = excluded.worktree_path,
                        launcher       = excluded.launcher,
                        source_kind    = excluded.source_kind,
                        session_id     = excluded.session_id,
                        file_path      = excluded.file_path,
                        checkpoint_ref = excluded.checkpoint_ref,
                        timestamp      = excluded.timestamp,
                        body           = excluded.body,
                        indexed_at     = excluded.indexed_at",
                )
                .map_err(|e| e.to_string())?;
            let mut ins_fts = tx
                .prepare(
                    "INSERT INTO provenance_fts (
                        doc_id, repo_anchor, worktree_path, launcher, source_kind,
                        session_id, file_path, timestamp, body
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                )
                .map_err(|e| e.to_string())?;

            for doc in docs {
                if !doc.repo_anchor.is_empty() && excluded.contains(&doc.repo_anchor) {
                    continue;
                }
                let repo_anchor = scrub_for_catalog(&doc.repo_anchor);
                let worktree_path = scrub_for_catalog(&doc.worktree_path);
                let launcher = scrub_for_catalog(&doc.launcher);
                let source_kind = scrub_for_catalog(&doc.source_kind);
                let session_id = scrub_for_catalog(&doc.session_id);
                let file_path = doc.file_path.as_deref().map(scrub_for_catalog);
                let checkpoint_ref = doc.checkpoint_ref.as_deref().map(scrub_for_catalog);
                let timestamp = scrub_for_catalog(&doc.timestamp);
                let body = scrub_for_catalog(&doc.body);

                del_fts
                    .execute(params![doc.doc_id])
                    .map_err(|e| e.to_string())?;
                ins_doc
                    .execute(params![
                        doc.doc_id,
                        repo_anchor,
                        worktree_path,
                        launcher,
                        source_kind,
                        session_id,
                        file_path,
                        checkpoint_ref,
                        timestamp,
                        body,
                        indexed_at
                    ])
                    .map_err(|e| e.to_string())?;
                ins_fts
                    .execute(params![
                        doc.doc_id,
                        repo_anchor,
                        worktree_path,
                        launcher,
                        source_kind,
                        session_id,
                        file_path.as_deref().unwrap_or(""),
                        timestamp,
                        body
                    ])
                    .map_err(|e| e.to_string())?;
                count += 1;
            }
        }
        tx.commit()
            .map_err(|e| format!("commit global FTS tx: {e}"))?;
        let _ = self.checkpoint_wal_truncated();
        Ok(count)
    }

    /// Runs `PRAGMA shrink_memory` and bounded `PRAGMA wal_checkpoint(TRUNCATE)`.
    pub fn checkpoint_wal_truncated(&self) -> bool {
        trim_sqlite_connection(&self.conn)
    }

    /// Drains all ledger events (without the 1,000-row cap) and turn checkpoints
    /// (with real touched file paths) for `worktree_path`, tagging every document
    /// with its canonical main repository anchor via `resolve_git_common_dir`.
    pub fn sync_repo_ledger_and_checkpoints(
        &mut self,
        worktree_path: &str,
    ) -> Result<usize, String> {
        let wt_canon =
            std::fs::canonicalize(worktree_path).unwrap_or_else(|_| PathBuf::from(worktree_path));
        let wt_str = wt_canon.to_string_lossy().into_owned();
        let anchor_str = resolve_repo_anchor(&wt_canon)
            .to_string_lossy()
            .into_owned();

        let excluded: HashSet<String> = self
            .list_excluded_repos()
            .unwrap_or_default()
            .into_iter()
            .collect();
        if excluded.contains(&anchor_str) {
            return Ok(0);
        }

        let mut docs = Vec::new();

        // 1) Drain ALL ledger events in pages of 1,000 until exhausted.
        if ledger::is_initialised(&wt_str) {
            let state_key = format!("last_ledger_id:{wt_str}");
            let mut cursor: i64 = self
                .conn
                .query_row(
                    "SELECT value FROM fts_sync_state WHERE key = ?1",
                    params![state_key],
                    |row| row.get::<_, String>(0),
                )
                .ok()
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(0);
            let initial_cursor = cursor;

            loop {
                let query = EventQuery {
                    after: cursor,
                    limit: 1000,
                    descending: false,
                    ..EventQuery::default()
                };
                let Ok(Some(page)) = ledger::query_readonly_page(&wt_str, &query, 4 << 20) else {
                    break;
                };
                if page.events.is_empty() {
                    break;
                }
                let mut page_max = cursor;
                for ev in page.events {
                    if ev.id > page_max {
                        page_max = ev.id;
                    }
                    let source_kind = if ev.action.starts_with("session.")
                        || ev.action.starts_with("transcript.")
                        || ev.action.starts_with("agent.")
                    {
                        "transcript"
                    } else {
                        "ledger"
                    };
                    let launcher = infer_launcher_from_actor(ev.actor_id.as_deref());
                    let mut body_parts = vec![ev.action.clone(), ev.outcome.clone()];
                    if let Some(obj) = &ev.object {
                        body_parts.push(obj.clone());
                    }
                    if let Some(detail) = &ev.detail_json {
                        body_parts.push(detail.clone());
                    }
                    let file_path = ev.object.clone().filter(|o| looks_like_path(o));
                    docs.push(CatalogDoc {
                        doc_id: format!("ledger:{anchor_str}:{}", ev.ulid),
                        repo_anchor: anchor_str.clone(),
                        worktree_path: wt_str.clone(),
                        launcher,
                        source_kind: source_kind.to_string(),
                        session_id: ev
                            .session_id
                            .clone()
                            .or_else(|| ev.actor_id.clone())
                            .unwrap_or_else(|| ev.actor_kind.clone()),
                        file_path,
                        checkpoint_ref: None,
                        timestamp: ev.ts_utc,
                        body: body_parts.join(" "),
                    });
                }
                if page_max <= cursor {
                    break;
                }
                cursor = page_max;
                if !page.more {
                    break;
                }
            }

            if cursor > initial_cursor {
                let _ = self.conn.execute(
                    "INSERT INTO fts_sync_state (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![state_key, cursor.to_string()],
                );
            }
        }

        // 2) Turn checkpoints with real touched file paths.
        if let Ok(list) = turn_checkpoint::list_turn_checkpoints(&wt_str, 200) {
            for cp in list.entries {
                let ts = crate::ledger::ids::iso8601_utc(
                    u64::try_from(cp.created_at)
                        .unwrap_or(0)
                        .saturating_mul(1000),
                );
                let branch = cp.branch.clone().unwrap_or_default();
                let event = cp.event.clone().unwrap_or_default();
                let touched = turn_checkpoint::checkpoint_touched_paths(
                    &wt_str,
                    cp.parent.as_deref(),
                    &cp.commit,
                );
                let primary_path = touched.first().cloned();
                let touched_summary = if touched.is_empty() {
                    String::new()
                } else {
                    format!(" paths={}", touched.join(","))
                };
                let body = format!(
                    "turn checkpoint {} {} branch={} files={} +{} -{} ref={}{}",
                    cp.label,
                    event,
                    branch,
                    cp.files,
                    cp.additions,
                    cp.deletions,
                    cp.ref_name,
                    touched_summary
                );
                docs.push(CatalogDoc {
                    doc_id: format!("turn:{anchor_str}:{}", cp.id),
                    repo_anchor: anchor_str.clone(),
                    worktree_path: wt_str.clone(),
                    launcher: "claude".to_string(),
                    source_kind: "turn_checkpoint".to_string(),
                    session_id: cp.session_id.unwrap_or_else(|| "turn".to_string()),
                    file_path: primary_path,
                    checkpoint_ref: Some(cp.ref_name),
                    timestamp: ts,
                    body,
                });
            }
        }

        self.index_docs(&docs)
    }

    /// Runs a single adapter against explicit `roots`, indexing all dual-scrubbed docs.
    pub fn sync_adapter_roots(
        &mut self,
        adapter: &dyn SearchCatalogAdapter,
        roots: &[PathBuf],
    ) -> Result<usize, String> {
        let docs = {
            let mut cursor_store = SqliteCursorStore { conn: &self.conn };
            adapter.collect_from_roots(roots, &mut cursor_store)
        };
        self.index_docs(&docs)
    }

    /// Incrementally runs all six registered launcher adapters against their default roots.
    pub fn sync_all_adapters(&mut self) -> Result<usize, String> {
        let mut total = 0usize;
        for adapter in all_adapters() {
            let roots = adapter.default_roots();
            if roots.is_empty() {
                continue;
            }
            total += self.sync_adapter_roots(adapter, &roots)?;
        }
        Ok(total)
    }

    /// Prunes expired documents older than `max_age_secs` and enforces
    /// `MAX_CATALOG_DOCS`, followed by bounded WAL checkpointing.
    pub fn prune_expired(&mut self, max_age_secs: i64) -> Result<usize, String> {
        self.prune_expired_at(now_unix_secs(), max_age_secs, MAX_CATALOG_DOCS)
    }

    /// Deterministic retention pruning helper for tests and scheduled runs.
    pub fn prune_expired_at(
        &mut self,
        now_secs: i64,
        max_age_secs: i64,
        max_docs: i64,
    ) -> Result<usize, String> {
        let cutoff = now_secs.saturating_sub(max_age_secs.max(0));
        let tx = self.conn.transaction().map_err(|e| e.to_string())?;
        let mut removed = 0usize;

        {
            let mut stmt = tx
                .prepare("SELECT doc_id FROM fts_docs WHERE indexed_at < ?1")
                .map_err(|e| e.to_string())?;
            let expired: Vec<String> = stmt
                .query_map(params![cutoff], |row| row.get::<_, String>(0))
                .map_err(|e| e.to_string())?
                .filter_map(Result::ok)
                .collect();
            for doc_id in expired {
                tx.execute(
                    "DELETE FROM provenance_fts WHERE doc_id = ?1",
                    params![doc_id],
                )
                .map_err(|e| e.to_string())?;
                tx.execute("DELETE FROM fts_docs WHERE doc_id = ?1", params![doc_id])
                    .map_err(|e| e.to_string())?;
                removed += 1;
            }
        }

        // Enforce maximum document cap by evicting oldest indexed rows.
        let total: i64 = tx
            .query_row("SELECT COUNT(*) FROM fts_docs", [], |row| row.get(0))
            .unwrap_or(0);
        if total > max_docs {
            let excess = total - max_docs;
            let mut stmt = tx
                .prepare("SELECT doc_id FROM fts_docs ORDER BY indexed_at ASC LIMIT ?1")
                .map_err(|e| e.to_string())?;
            let oldest: Vec<String> = stmt
                .query_map(params![excess], |row| row.get::<_, String>(0))
                .map_err(|e| e.to_string())?
                .filter_map(Result::ok)
                .collect();
            for doc_id in oldest {
                tx.execute(
                    "DELETE FROM provenance_fts WHERE doc_id = ?1",
                    params![doc_id],
                )
                .map_err(|e| e.to_string())?;
                tx.execute("DELETE FROM fts_docs WHERE doc_id = ?1", params![doc_id])
                    .map_err(|e| e.to_string())?;
                removed += 1;
            }
        }

        tx.commit().map_err(|e| e.to_string())?;
        let _ = self.checkpoint_wal_truncated();
        Ok(removed)
    }

    /// Queries the global catalog with a single FTS5 BM25 query, enforcing
    /// repository trust (`trusted_anchors`), per-repository exclusions, and
    /// optional scope filters (`repo_anchor`, `launcher`, `source_kind`).
    pub fn search_filtered(
        &self,
        raw_query: &str,
        filter: &GlobalSearchFilter,
        trusted_anchors: &HashSet<String>,
    ) -> Result<GlobalSearchResponse, String> {
        let excluded_repos = self.list_excluded_repos()?;
        let excluded_set: HashSet<&str> = excluded_repos.iter().map(String::as_str).collect();

        // Eligible trusted anchors that are not excluded.
        let allowed_anchors: Vec<String> = trusted_anchors
            .iter()
            .filter(|a| !a.is_empty() && !excluded_set.contains(a.as_str()))
            .cloned()
            .collect();

        let mut indexed_repos = self.distinct_repos(&allowed_anchors)?;
        indexed_repos.sort();

        let total_docs = self.count_docs(&allowed_anchors)?;

        if allowed_anchors.is_empty() {
            return Ok(GlobalSearchResponse {
                hits: Vec::new(),
                repos: indexed_repos,
                excluded_repos,
                total_docs,
            });
        }

        let Some(match_expr) = build_fts5_match_query(raw_query) else {
            return Ok(GlobalSearchResponse {
                hits: Vec::new(),
                repos: indexed_repos,
                excluded_repos,
                total_docs,
            });
        };

        // If caller scoped to a specific repo_anchor, verify it is trusted and not excluded.
        let scoped_anchor = filter.repo_anchor.as_deref().and_then(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(
                    resolve_repo_anchor(Path::new(trimmed))
                        .to_string_lossy()
                        .into_owned(),
                )
            }
        });
        if let Some(ref want) = scoped_anchor {
            if !allowed_anchors.contains(want) {
                return Ok(GlobalSearchResponse {
                    hits: Vec::new(),
                    repos: indexed_repos,
                    excluded_repos,
                    total_docs,
                });
            }
        }

        let limit = filter.limit.clamp(1, MAX_FTS_LIMIT);
        let placeholders = (0..allowed_anchors.len())
            .map(|i| format!("?{}", i + 6))
            .collect::<Vec<_>>()
            .join(", ");

        let sql = format!(
            "SELECT p.doc_id,
                    p.repo_anchor,
                    p.worktree_path,
                    p.launcher,
                    p.source_kind,
                    p.session_id,
                    NULLIF(p.file_path, ''),
                    d.checkpoint_ref,
                    p.timestamp,
                    snippet(provenance_fts, 8, '[[', ']]', '…', 20),
                    -bm25(provenance_fts, 0.0, 0.5, 0.5, 1.0, 1.0, 1.5, 3.0, 0.0, 2.0) AS rank_score
             FROM provenance_fts p
             JOIN fts_docs d ON d.doc_id = p.doc_id
             WHERE provenance_fts MATCH ?1
               AND p.repo_anchor IN ({placeholders})
               AND p.repo_anchor NOT IN (SELECT repo_anchor FROM fts_excluded_repos)
               AND (?2 IS NULL OR p.repo_anchor = ?2)
               AND (?3 IS NULL OR p.launcher = ?3)
               AND (?4 IS NULL OR p.source_kind = ?4)
             ORDER BY rank_score DESC, p.timestamp DESC
             LIMIT ?5"
        );

        let launcher_filter = filter
            .launcher
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let source_kind_filter = filter
            .source_kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let mut dyn_params: Vec<rusqlite::types::Value> =
            Vec::with_capacity(5 + allowed_anchors.len());
        dyn_params.push(rusqlite::types::Value::Text(match_expr));
        dyn_params.push(
            scoped_anchor
                .map(rusqlite::types::Value::Text)
                .unwrap_or(rusqlite::types::Value::Null),
        );
        dyn_params.push(
            launcher_filter
                .map(rusqlite::types::Value::Text)
                .unwrap_or(rusqlite::types::Value::Null),
        );
        dyn_params.push(
            source_kind_filter
                .map(rusqlite::types::Value::Text)
                .unwrap_or(rusqlite::types::Value::Null),
        );
        dyn_params.push(rusqlite::types::Value::Integer(limit as i64));
        for anchor in &allowed_anchors {
            dyn_params.push(rusqlite::types::Value::Text(anchor.clone()));
        }

        let mut stmt = self
            .conn
            .prepare(&sql)
            .map_err(|e| format!("prepare global FTS5 query: {e}"))?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(dyn_params.iter()), |row| {
                Ok(GlobalSearchHit {
                    doc_id: row.get(0)?,
                    repo_anchor: row.get(1)?,
                    worktree_path: row.get(2)?,
                    launcher: row.get(3)?,
                    source_kind: row.get(4)?,
                    session_id: row.get(5)?,
                    file_path: row.get(6)?,
                    checkpoint_ref: row.get(7)?,
                    timestamp: row.get(8)?,
                    snippet: row.get(9)?,
                    score: row.get(10)?,
                })
            })
            .map_err(|e| format!("execute global FTS5 query: {e}"))?;

        let hits = rows
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("read global FTS5 row: {e}"))?;

        Ok(GlobalSearchResponse {
            hits,
            repos: indexed_repos,
            excluded_repos,
            total_docs,
        })
    }

    /// Loads the full redacted document and up to 6 surrounding session turns
    /// for the split preview pane, enforcing repository trust and exclusions.
    pub fn get_doc_preview(
        &self,
        doc_id: &str,
        trusted_anchors: &HashSet<String>,
    ) -> Result<GlobalSearchPreview, String> {
        let excluded: HashSet<String> = self.list_excluded_repos()?.into_iter().collect();

        let (
            repo_anchor,
            worktree_path,
            launcher,
            source_kind,
            session_id,
            file_path,
            checkpoint_ref,
            timestamp,
            body,
        ): (
            String,
            String,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            String,
            String,
        ) = self
            .conn
            .query_row(
                "SELECT repo_anchor, worktree_path, launcher, source_kind, session_id,
                        file_path, checkpoint_ref, timestamp, body
                 FROM fts_docs
                 WHERE doc_id = ?1",
                params![doc_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                        row.get(8)?,
                    ))
                },
            )
            .map_err(|_| format!("search document not found: {doc_id}"))?;

        if excluded.contains(&repo_anchor) || !trusted_anchors.contains(&repo_anchor) {
            return Err("document belongs to an untrusted or excluded repository".to_string());
        }

        let mut stmt = self
            .conn
            .prepare(
                "SELECT doc_id, launcher, source_kind, file_path, timestamp, body
                 FROM fts_docs
                 WHERE session_id = ?1 AND repo_anchor = ?2
                 ORDER BY timestamp ASC, doc_id ASC
                 LIMIT 12",
            )
            .map_err(|e| e.to_string())?;
        let turns = stmt
            .query_map(params![session_id, repo_anchor], |row| {
                let tid: String = row.get(0)?;
                Ok(GlobalSearchContextTurn {
                    is_selected: tid == doc_id,
                    doc_id: tid,
                    launcher: row.get(1)?,
                    source_kind: row.get(2)?,
                    file_path: row.get(3)?,
                    timestamp: row.get(4)?,
                    body: row.get(5)?,
                })
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;

        Ok(GlobalSearchPreview {
            doc_id: doc_id.to_string(),
            repo_anchor,
            worktree_path,
            launcher,
            source_kind,
            session_id,
            file_path,
            checkpoint_ref,
            timestamp,
            body,
            surrounding_turns: turns,
        })
    }

    fn distinct_repos(&self, allowed_anchors: &[String]) -> Result<Vec<String>, String> {
        if allowed_anchors.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = (0..allowed_anchors.len())
            .map(|i| format!("?{}", i + 1))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT DISTINCT repo_anchor FROM fts_docs
             WHERE repo_anchor IN ({placeholders})
             ORDER BY repo_anchor ASC"
        );
        let params: Vec<rusqlite::types::Value> = allowed_anchors
            .iter()
            .cloned()
            .map(rusqlite::types::Value::Text)
            .collect();
        let mut stmt = self.conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(params.iter()), |row| {
                row.get::<_, String>(0)
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    fn count_docs(&self, allowed_anchors: &[String]) -> Result<usize, String> {
        if allowed_anchors.is_empty() {
            return Ok(0);
        }
        let placeholders = (0..allowed_anchors.len())
            .map(|i| format!("?{}", i + 1))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!("SELECT COUNT(*) FROM fts_docs WHERE repo_anchor IN ({placeholders})");
        let params: Vec<rusqlite::types::Value> = allowed_anchors
            .iter()
            .cloned()
            .map(rusqlite::types::Value::Text)
            .collect();
        let count: i64 = self
            .conn
            .query_row(&sql, rusqlite::params_from_iter(params.iter()), |row| {
                row.get(0)
            })
            .unwrap_or(0);
        Ok(count.max(0) as usize)
    }

    /// Reads the raw SQLite WAL checkpoint state for diagnostics/tests.
    #[cfg(test)]
    pub fn wal_page_counts(&self) -> (i64, i64, i64) {
        self.conn
            .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap_or((-1, -1, -1))
    }
}

fn infer_launcher_from_actor(actor_id: Option<&str>) -> String {
    let raw = actor_id.unwrap_or("").to_ascii_lowercase();
    if raw.contains("claude") {
        "claude".to_string()
    } else if raw.contains("codex") {
        "codex".to_string()
    } else if raw.contains("manvi") {
        "manvi".to_string()
    } else if raw.contains("grok") {
        "grok".to_string()
    } else if raw.contains("agy") || raw.contains("antigravity") {
        "agy".to_string()
    } else if raw.contains("shell") || raw.contains("pty") {
        "shell".to_string()
    } else {
        "claude".to_string()
    }
}

/// Computes the set of canonical trusted repository anchors for global queries.
#[cfg(feature = "gui")]
fn trusted_repo_anchors(active_repo_path: Option<&str>) -> HashSet<String> {
    let mut anchors = HashSet::new();
    for checkout in crate::repository_trust::approved_checkouts() {
        anchors.insert(
            resolve_repo_anchor(&checkout)
                .to_string_lossy()
                .into_owned(),
        );
    }
    if let Some(active) = active_repo_path.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(valid) = crate::engine::git_cli::validate_repo(active) {
            anchors.insert(resolve_repo_anchor(&valid).to_string_lossy().into_owned());
        }
    }
    anchors
}

// ── Supervised background indexer ────────────────────────────────────────────

struct IndexerSignal {
    mu: Mutex<bool>,
    cv: Condvar,
}

static INDEXER_SIGNAL: OnceLock<Arc<IndexerSignal>> = OnceLock::new();

fn signal() -> &'static Arc<IndexerSignal> {
    INDEXER_SIGNAL.get_or_init(|| {
        Arc::new(IndexerSignal {
            mu: Mutex::new(false),
            cv: Condvar::new(),
        })
    })
}

/// Nudges the supervised background indexer to run an incremental pass promptly.
pub fn trigger_background_sync() {
    if let Some(sig) = INDEXER_SIGNAL.get() {
        if let Ok(mut pending) = sig.mu.lock() {
            *pending = true;
            sig.cv.notify_one();
        }
    }
}

/// Runs one full incremental sync cycle across trusted repositories and all six
/// launcher adapters, followed by retention pruning.
#[cfg(feature = "gui")]
fn run_background_sync_cycle() {
    let Ok(mut catalog) = GlobalSearchCatalog::open_default() else {
        return;
    };
    for checkout in crate::repository_trust::approved_checkouts() {
        let _ = catalog.sync_repo_ledger_and_checkpoints(&checkout.to_string_lossy());
    }
    let _ = catalog.sync_all_adapters();
    let _ = catalog.prune_expired(DEFAULT_RETENTION_SECS);
}

/// Starts the supervised background indexer service once per desktop process.
#[cfg(feature = "gui")]
pub fn start_background_indexer() {
    static STARTED: OnceLock<()> = OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    let sig = Arc::clone(signal());
    let _ = crate::supervisor::spawn_service("global-search-indexer", move || loop {
        run_background_sync_cycle();
        let guard = match sig.mu.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let (mut guard, _) = match sig.cv.wait_timeout(guard, BACKGROUND_SYNC_INTERVAL) {
            Ok(pair) => pair,
            Err(poisoned) => poisoned.into_inner(),
        };
        *guard = false;
    });
}

// ── Tauri IPC commands ───────────────────────────────────────────────────────

/// Queries the global user-level FTS5 catalog across all trusted repositories
/// and linked worktrees with BM25 ranking and `[[...]]` highlighted snippets.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_global_search_query(
    query: String,
    repo_anchor: Option<String>,
    launcher: Option<String>,
    source_kind: Option<String>,
    active_repo_path: Option<String>,
    limit: Option<usize>,
) -> Result<GlobalSearchResponse, IpcError> {
    off_thread(move || {
        let trusted = trusted_repo_anchors(active_repo_path.as_deref());
        let mut catalog = GlobalSearchCatalog::open_default().map_err(CommandError::plain)?;
        // Keep active repository fresh on demand and nudge the background indexer.
        if let Some(ref active) = active_repo_path {
            if let Ok(valid) = crate::engine::git_cli::validate_repo(active) {
                let _ = catalog.sync_repo_ledger_and_checkpoints(&valid.to_string_lossy());
            }
        }
        trigger_background_sync();
        let filter = GlobalSearchFilter {
            repo_anchor,
            launcher,
            source_kind,
            limit: limit.unwrap_or(DEFAULT_FTS_LIMIT).clamp(1, MAX_FTS_LIMIT),
        };
        catalog
            .search_filtered(&query, &filter, &trusted)
            .map_err(CommandError::plain)
    })
    .await
}

/// Loads full redacted context and surrounding session turns for a selected hit
/// in the split preview pane, enforcing repository trust and exclusion rules.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_global_search_preview(
    doc_id: String,
    active_repo_path: Option<String>,
) -> Result<GlobalSearchPreview, IpcError> {
    off_thread(move || {
        let trusted = trusted_repo_anchors(active_repo_path.as_deref());
        let catalog = GlobalSearchCatalog::open_default().map_err(CommandError::plain)?;
        catalog
            .get_doc_preview(&doc_id, &trusted)
            .map_err(CommandError::plain)
    })
    .await
}

/// Excludes or re-includes a repository anchor in the global search catalog.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_global_search_set_repo_excluded(
    repo_anchor: String,
    excluded: bool,
) -> Result<Vec<String>, IpcError> {
    off_thread(move || {
        let mut catalog = GlobalSearchCatalog::open_default().map_err(CommandError::plain)?;
        catalog
            .set_repo_excluded(&repo_anchor, excluded)
            .map_err(CommandError::plain)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::catalog_adapters::{
        AntigravityCatalogAdapter, ClaudeCatalogAdapter, CodexCatalogAdapter, GrokCatalogAdapter,
        HostedPtyCatalogAdapter, ManviCatalogAdapter,
    };

    #[cfg(unix)]
    #[test]
    fn creates_catalog_with_0600_permissions_and_bounded_wal() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(".devcouncil").join("search_index.sqlite");
        let mut catalog = GlobalSearchCatalog::open(&db_path).expect("open catalog");

        let mode = std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "search_index.sqlite must be 0600");

        catalog
            .index_docs(&[CatalogDoc {
                doc_id: "d1".into(),
                repo_anchor: "/repo/a".into(),
                worktree_path: "/repo/a".into(),
                launcher: "claude".into(),
                source_kind: "turn".into(),
                session_id: "s1".into(),
                file_path: Some("src/main.rs".into()),
                checkpoint_ref: None,
                timestamp: "2026-12-01T10:00:00Z".into(),
                body: "Refactored main.rs startup".into(),
            }])
            .unwrap();

        assert!(catalog.checkpoint_wal_truncated());
        let (busy, log_frames, checkpointed) = catalog.wal_page_counts();
        assert_eq!((busy, log_frames, checkpointed), (0, 0, 0));
    }

    #[test]
    fn redacts_secrets_across_all_six_launcher_adapters() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        let repo_canon = std::fs::canonicalize(&repo).unwrap();
        let repo_str = repo_canon.to_string_lossy().into_owned();

        let ghp = format!("{}_{}", "ghp", "abcdefghijklmnopqrstuvwxyz0123456789");
        let mut catalog = GlobalSearchCatalog::open_in_memory().unwrap();

        // 1. claude
        let claude_dir = dir.path().join("claude");
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::write(
            claude_dir.join("c.jsonl"),
            format!(
                "{{\"type\":\"assistant\",\"sessionId\":\"c1\",\"cwd\":{repo_str:?},\"timestamp\":\"2026-12-01T10:00:00Z\",\"message\":{{\"content\":\"claude_marker token={ghp}\"}}}}\n"
            ),
        )
        .unwrap();
        assert_eq!(
            catalog
                .sync_adapter_roots(&ClaudeCatalogAdapter, &[claude_dir])
                .unwrap(),
            1
        );

        // 2. codex
        let codex_dir = dir.path().join("codex");
        std::fs::create_dir_all(&codex_dir).unwrap();
        std::fs::write(
            codex_dir.join("x.jsonl"),
            format!(
                "{{\"type\":\"session_meta\",\"timestamp\":\"2026-12-01T10:01:00Z\",\"payload\":{{\"id\":\"x1\",\"cwd\":{repo_str:?}}}}}\n\
                 {{\"type\":\"response_item\",\"timestamp\":\"2026-12-01T10:01:01Z\",\"payload\":{{\"type\":\"message\",\"role\":\"assistant\",\"content\":\"codex_marker token={ghp}\"}}}}\n"
            ),
        )
        .unwrap();
        assert_eq!(
            catalog
                .sync_adapter_roots(&CodexCatalogAdapter, &[codex_dir])
                .unwrap(),
            1
        );

        // 3. manvi
        let manvi_dir = dir.path().join("manvi");
        std::fs::create_dir_all(&manvi_dir).unwrap();
        std::fs::write(
            manvi_dir.join("m.jsonl"),
            format!(
                "{{\"session_id\":\"m1\",\"cwd\":{repo_str:?},\"timestamp\":\"2026-12-01T10:02:00Z\",\"content\":\"manvi_marker token={ghp}\"}}\n"
            ),
        )
        .unwrap();
        assert_eq!(
            catalog
                .sync_adapter_roots(&ManviCatalogAdapter, &[manvi_dir])
                .unwrap(),
            1
        );

        // 4. grok
        let grok_dir = dir.path().join("grok");
        std::fs::create_dir_all(&grok_dir).unwrap();
        std::fs::write(
            grok_dir.join("g.jsonl"),
            format!(
                "{{\"session_id\":\"g1\",\"cwd\":{repo_str:?},\"timestamp\":\"2026-12-01T10:03:00Z\",\"content\":\"grok_marker token={ghp}\"}}\n"
            ),
        )
        .unwrap();
        assert_eq!(
            catalog
                .sync_adapter_roots(&GrokCatalogAdapter, &[grok_dir])
                .unwrap(),
            1
        );

        // 5. agy
        let agy_dir = dir.path().join("agy");
        std::fs::create_dir_all(agy_dir.join("conversations")).unwrap();
        std::fs::write(
            agy_dir.join("conversations").join("a.jsonl"),
            format!(
                "{{\"session_id\":\"a1\",\"cwd\":{repo_str:?},\"timestamp\":\"2026-12-01T10:04:00Z\",\"content\":\"agy_marker token={ghp}\"}}\n"
            ),
        )
        .unwrap();
        assert_eq!(
            catalog
                .sync_adapter_roots(&AntigravityCatalogAdapter, &[agy_dir])
                .unwrap(),
            1
        );

        // 6. shell (hosted PTY)
        let pty_dir = dir.path().join("pty");
        std::fs::create_dir_all(&pty_dir).unwrap();
        std::fs::write(pty_dir.join("term-9.cwd"), &repo_str).unwrap();
        std::fs::write(
            pty_dir.join("term-9.log"),
            format!("shell_marker export GITHUB_TOKEN={ghp}\r\n"),
        )
        .unwrap();
        assert_eq!(
            catalog
                .sync_adapter_roots(&HostedPtyCatalogAdapter, &[pty_dir])
                .unwrap(),
            1
        );

        let trusted: HashSet<String> = [repo_str.clone()].into_iter().collect();
        for (launcher, marker) in [
            ("claude", "claude_marker"),
            ("codex", "codex_marker"),
            ("manvi", "manvi_marker"),
            ("grok", "grok_marker"),
            ("agy", "agy_marker"),
            ("shell", "shell_marker"),
        ] {
            let res = catalog
                .search_filtered(
                    marker,
                    &GlobalSearchFilter {
                        launcher: Some(launcher.into()),
                        limit: 10,
                        ..Default::default()
                    },
                    &trusted,
                )
                .unwrap();
            assert_eq!(res.hits.len(), 1, "expected 1 hit for {launcher}");
            assert!(
                res.hits[0].snippet.contains(&format!("[[{marker}]]")),
                "expected [[...]] snippet highlight for {launcher}: {}",
                res.hits[0].snippet
            );
            assert!(
                !res.hits[0].snippet.contains(&ghp),
                "secret leaked in snippet for {launcher}"
            );
            let preview = catalog
                .get_doc_preview(&res.hits[0].doc_id, &trusted)
                .unwrap();
            assert!(
                !preview.body.contains(&ghp),
                "secret leaked in preview body for {launcher}"
            );
        }
    }

    #[test]
    fn enforces_repo_exclusion_and_trust_on_global_queries_and_previews() {
        let mut catalog = GlobalSearchCatalog::open_in_memory().unwrap();
        catalog
            .index_docs(&[
                CatalogDoc {
                    doc_id: "r1-1".into(),
                    repo_anchor: "/ws/alpha".into(),
                    worktree_path: "/ws/alpha".into(),
                    launcher: "claude".into(),
                    source_kind: "turn".into(),
                    session_id: "s-alpha".into(),
                    file_path: Some("src/auth.rs".into()),
                    checkpoint_ref: None,
                    timestamp: "2026-12-01T10:00:00Z".into(),
                    body: "Rotated oauth verifier in alpha".into(),
                },
                CatalogDoc {
                    doc_id: "r2-1".into(),
                    repo_anchor: "/ws/beta".into(),
                    worktree_path: "/ws/beta-wt".into(),
                    launcher: "codex".into(),
                    source_kind: "turn".into(),
                    session_id: "s-beta".into(),
                    file_path: Some("src/oauth.rs".into()),
                    checkpoint_ref: None,
                    timestamp: "2026-12-01T10:01:00Z".into(),
                    body: "Rotated oauth verifier in beta".into(),
                },
                CatalogDoc {
                    doc_id: "r3-1".into(),
                    repo_anchor: "/ws/untrusted".into(),
                    worktree_path: "/ws/untrusted".into(),
                    launcher: "grok".into(),
                    source_kind: "turn".into(),
                    session_id: "s-untrusted".into(),
                    file_path: None,
                    checkpoint_ref: None,
                    timestamp: "2026-12-01T10:02:00Z".into(),
                    body: "Rotated oauth verifier in untrusted".into(),
                },
            ])
            .unwrap();

        let trusted: HashSet<String> = ["/ws/alpha".into(), "/ws/beta".into()]
            .into_iter()
            .collect();
        let all = catalog
            .search_filtered(
                "oauth verifier",
                &GlobalSearchFilter {
                    limit: 20,
                    ..Default::default()
                },
                &trusted,
            )
            .unwrap();
        assert_eq!(all.hits.len(), 2);
        assert!(all.hits.iter().all(|h| h.repo_anchor != "/ws/untrusted"));

        // Untrusted preview must be refused.
        assert!(catalog.get_doc_preview("r3-1", &trusted).is_err());

        // Excluding /ws/beta immediately hides it from queries and purges its docs.
        let excluded = catalog.set_repo_excluded("/ws/beta", true).unwrap();
        assert!(excluded.contains(&"/ws/beta".to_string()));

        let after_exclude = catalog
            .search_filtered(
                "oauth verifier",
                &GlobalSearchFilter {
                    limit: 20,
                    ..Default::default()
                },
                &trusted,
            )
            .unwrap();
        assert_eq!(after_exclude.hits.len(), 1);
        assert_eq!(after_exclude.hits[0].repo_anchor, "/ws/alpha");
        assert!(catalog.get_doc_preview("r2-1", &trusted).is_err());
    }

    #[test]
    fn resolves_linked_worktree_to_main_repo_anchor() {
        let dir = tempfile::tempdir().unwrap();
        let main_repo = dir.path().join("main-repo");
        let linked_wt = dir.path().join("linked-wt");
        std::fs::create_dir_all(&main_repo).unwrap();
        crate::test_support::git_in(&main_repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&main_repo, &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(&main_repo, &["config", "user.name", "Test"]);
        std::fs::write(main_repo.join("README.md"), "hello\n").unwrap();
        crate::test_support::git_in(&main_repo, &["add", "README.md"]);
        crate::test_support::git_in(&main_repo, &["commit", "-m", "init"]);
        crate::test_support::git_in(
            &main_repo,
            &[
                "worktree",
                "add",
                "-b",
                "feat-x",
                linked_wt.to_str().unwrap(),
            ],
        );

        let main_canon = std::fs::canonicalize(&main_repo).unwrap();
        let resolved = resolve_repo_anchor(&linked_wt);
        assert_eq!(resolved, main_canon);
    }

    #[test]
    fn retention_pruning_removes_expired_docs() {
        let mut catalog = GlobalSearchCatalog::open_in_memory().unwrap();
        catalog
            .index_docs_at(
                &[CatalogDoc {
                    doc_id: "old-doc".into(),
                    repo_anchor: "/ws/alpha".into(),
                    worktree_path: "/ws/alpha".into(),
                    launcher: "shell".into(),
                    source_kind: "pty".into(),
                    session_id: "s-old".into(),
                    file_path: None,
                    checkpoint_ref: None,
                    timestamp: "2026-10-01T00:00:00Z".into(),
                    body: "expired_term old output".into(),
                }],
                1_000,
            )
            .unwrap();
        catalog
            .index_docs_at(
                &[CatalogDoc {
                    doc_id: "fresh-doc".into(),
                    repo_anchor: "/ws/alpha".into(),
                    worktree_path: "/ws/alpha".into(),
                    launcher: "shell".into(),
                    source_kind: "pty".into(),
                    session_id: "s-new".into(),
                    file_path: None,
                    checkpoint_ref: None,
                    timestamp: "2026-12-01T00:00:00Z".into(),
                    body: "expired_term fresh output".into(),
                }],
                100_000,
            )
            .unwrap();

        let pruned = catalog
            .prune_expired_at(100_050, 3_600, MAX_CATALOG_DOCS)
            .unwrap();
        assert_eq!(pruned, 1);

        let trusted: HashSet<String> = ["/ws/alpha".into()].into_iter().collect();
        let res = catalog
            .search_filtered(
                "expired_term",
                &GlobalSearchFilter {
                    limit: 10,
                    ..Default::default()
                },
                &trusted,
            )
            .unwrap();
        assert_eq!(res.hits.len(), 1);
        assert_eq!(res.hits[0].doc_id, "fresh-doc");
    }

    #[test]
    fn drains_more_than_1000_ledger_events_without_cap() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);

        for i in 0..1_050 {
            ledger::record(ledger::Draft {
                repo_path: repo_str.clone(),
                actor_kind: Some(ledger::ActorKind::Agent),
                actor_id: Some("claude".into()),
                session_id: Some("sess-bulk".into()),
                action: "file.edit".into(),
                object: Some(format!("src/file_{i}.rs")),
                outcome: Some(ledger::Outcome::Ok),
                detail_json: Some(format!("{{\"seq\":{i}}}")),
                ..Default::default()
            });
        }

        let mut catalog = GlobalSearchCatalog::open_in_memory().unwrap();
        let indexed = catalog.sync_repo_ledger_and_checkpoints(&repo_str).unwrap();
        assert_eq!(indexed, 1_050, "must drain past the 1,000-row cap");

        let trusted: HashSet<String> = [repo_str].into_iter().collect();
        let res = catalog
            .search_filtered(
                "file_1049.rs",
                &GlobalSearchFilter {
                    limit: 5,
                    ..Default::default()
                },
                &trusted,
            )
            .unwrap();
        assert_eq!(res.hits.len(), 1);
        assert_eq!(res.hits[0].file_path.as_deref(), Some("src/file_1049.rs"));
    }
}
