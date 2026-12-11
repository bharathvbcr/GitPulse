//! Persistent SQLite store for headless routine definitions and run history.
//!
//! Lives alongside `workbench.sqlite` inside the Waylode profile directory as
//! `routines.sqlite`, configured with `PRAGMA journal_mode = WAL` and an
//! explicit `busy_timeout` so the desktop UI and the background daemon service
//! can read and write concurrently without `SQLITE_BUSY` failures or duplicate
//! routine claims.

use super::cron::CronSchedule;
use super::protocol::{GitHubTriggerFilter, RoutineRecord, RoutineRunRecord};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const ROUTINES_DB_FILENAME: &str = "routines.sqlite";
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const BUSY_RETRIES: u32 = 4;
const BUSY_RETRY_PAUSE: Duration = Duration::from_millis(40);
const MAX_RUN_LOGS_DEFAULT: usize = 50;

/// Upsert input for creating or updating a routine definition.
#[derive(Debug, Clone)]
pub struct RoutineUpsert {
    pub id: String,
    pub name: String,
    pub repo_path: String,
    pub schedule_kind: String,
    pub cron_expr: String,
    pub github_filter: Option<GitHubTriggerFilter>,
    pub prompt: String,
    pub provider: String,
    pub worktree: bool,
    pub enabled: bool,
}

/// Terminal state recorded when a routine run finishes.
#[derive(Debug, Clone, Copy)]
pub struct RoutineRunFinish<'a> {
    pub run_id: &'a str,
    pub routine_id: &'a str,
    pub status: &'a str,
    pub workbench_task_id: Option<&'a str>,
    pub workbench_run_id: Option<&'a str>,
    pub summary: Option<&'a str>,
    pub error_message: Option<&'a str>,
    pub finished_at: i64,
}

/// Persistent SQLite-backed store for routines and synced run logs.
pub struct RoutinesStore {
    conn: Connection,
    path: PathBuf,
}

impl RoutinesStore {
    /// Opens (creating if needed) `routines.sqlite` inside `profile_dir` with
    /// WAL mode and a 5-second `busy_timeout`.
    pub fn open_in_profile(profile_dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(profile_dir).map_err(|e| {
            format!(
                "failed to create profile directory {}: {e}",
                profile_dir.display()
            )
        })?;
        Self::open(&profile_dir.join(ROUTINES_DB_FILENAME))
    }

    /// Opens a routines database at an explicit path.
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "failed to create routines parent directory {}: {e}",
                    parent.display()
                )
            })?;
        }
        let conn = Connection::open(path)
            .map_err(|e| format!("failed to open routines database {}: {e}", path.display()))?;
        conn.busy_timeout(BUSY_TIMEOUT)
            .map_err(|e| format!("failed to set routines busy_timeout: {e}"))?;

        with_busy_retry(|| {
            let mode: String = conn
                .query_row("PRAGMA journal_mode = WAL;", [], |row| row.get(0))
                .map_err(|e| format!("failed to enable WAL on routines database: {e}"))?;
            if !mode.eq_ignore_ascii_case("wal") && !mode.eq_ignore_ascii_case("memory") {
                return Err(format!("routines database refused WAL mode (got '{mode}')"));
            }
            conn.execute_batch(
                "PRAGMA synchronous = NORMAL;
                 PRAGMA foreign_keys = ON;
                 CREATE TABLE IF NOT EXISTS routines (
                     id TEXT PRIMARY KEY,
                     name TEXT NOT NULL,
                     repo_path TEXT NOT NULL,
                     schedule_kind TEXT NOT NULL,
                     cron_expr TEXT NOT NULL,
                     github_filter_json TEXT,
                     prompt TEXT NOT NULL,
                     provider TEXT NOT NULL,
                     worktree INTEGER NOT NULL DEFAULT 1,
                     enabled INTEGER NOT NULL DEFAULT 1,
                     next_run_at INTEGER,
                     last_run_at INTEGER,
                     last_status TEXT,
                     last_error TEXT,
                     created_at INTEGER NOT NULL,
                     updated_at INTEGER NOT NULL,
                     revision INTEGER NOT NULL DEFAULT 1
                 );
                 CREATE INDEX IF NOT EXISTS idx_routines_due
                     ON routines (enabled, next_run_at);
                 CREATE INDEX IF NOT EXISTS idx_routines_repo
                     ON routines (repo_path);
                 CREATE TABLE IF NOT EXISTS routine_runs (
                     id TEXT PRIMARY KEY,
                     routine_id TEXT NOT NULL,
                     routine_name TEXT NOT NULL,
                     repo_path TEXT NOT NULL,
                     trigger_source TEXT NOT NULL,
                     status TEXT NOT NULL,
                     workbench_task_id TEXT,
                     workbench_run_id TEXT,
                     summary TEXT,
                     error_message TEXT,
                     started_at INTEGER NOT NULL,
                     finished_at INTEGER
                 );
                 CREATE INDEX IF NOT EXISTS idx_routine_runs_started
                     ON routine_runs (started_at DESC);
                 CREATE INDEX IF NOT EXISTS idx_routine_runs_routine
                     ON routine_runs (routine_id, started_at DESC);",
            )
            .map_err(|e| format!("failed to initialize routines schema: {e}"))
        })?;

        Ok(Self {
            conn,
            path: path.to_path_buf(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Lists routines, optionally filtered to a canonical `repo_path`.
    pub fn list_routines(&self, repo_path: Option<&str>) -> Result<Vec<RoutineRecord>, String> {
        with_busy_retry(|| {
            let mut out = Vec::new();
            if let Some(repo) = repo_path {
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT id, name, repo_path, schedule_kind, cron_expr, github_filter_json,
                                prompt, provider, worktree, enabled, next_run_at, last_run_at,
                                last_status, last_error, created_at, updated_at, revision
                         FROM routines
                         WHERE repo_path = ?1
                         ORDER BY created_at ASC, id ASC",
                    )
                    .map_err(|e| format!("prepare routines list: {e}"))?;
                let rows = stmt
                    .query_map([repo], row_to_routine)
                    .map_err(|e| format!("query routines list: {e}"))?;
                for row in rows {
                    out.push(row.map_err(|e| format!("decode routine row: {e}"))?);
                }
            } else {
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT id, name, repo_path, schedule_kind, cron_expr, github_filter_json,
                                prompt, provider, worktree, enabled, next_run_at, last_run_at,
                                last_status, last_error, created_at, updated_at, revision
                         FROM routines
                         ORDER BY created_at ASC, id ASC",
                    )
                    .map_err(|e| format!("prepare routines list: {e}"))?;
                let rows = stmt
                    .query_map([], row_to_routine)
                    .map_err(|e| format!("query routines list: {e}"))?;
                for row in rows {
                    out.push(row.map_err(|e| format!("decode routine row: {e}"))?);
                }
            }
            Ok(out)
        })
    }

    /// Fetches a single routine by ID.
    pub fn get_routine(&self, id: &str) -> Result<Option<RoutineRecord>, String> {
        with_busy_retry(|| {
            self.conn
                .query_row(
                    "SELECT id, name, repo_path, schedule_kind, cron_expr, github_filter_json,
                            prompt, provider, worktree, enabled, next_run_at, last_run_at,
                            last_status, last_error, created_at, updated_at, revision
                     FROM routines
                     WHERE id = ?1",
                    [id],
                    row_to_routine,
                )
                .optional()
                .map_err(|e| format!("query routine '{id}': {e}"))
        })
    }

    /// Creates or updates a routine definition, validating its cron schedule and
    /// computing `next_run_at` when enabled.
    pub fn put_routine(
        &self,
        input: &RoutineUpsert,
        now_secs: i64,
    ) -> Result<RoutineRecord, String> {
        validate_upsert(input)?;
        let next_run_at = if input.enabled && input.schedule_kind == "cron" {
            let parsed = CronSchedule::parse(&input.cron_expr).map_err(|e| e.message)?;
            Some(parsed.next_after(now_secs).map_err(|e| e.message)?)
        } else {
            None
        };
        let filter_json = input
            .github_filter
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| format!("serialize github_filter: {e}"))?;

        with_busy_retry(|| {
            let existing = self.get_routine(&input.id)?;
            match existing {
                Some(prior) => {
                    let next_rev = prior.revision + 1;
                    self.conn
                        .execute(
                            "UPDATE routines
                             SET name = ?2,
                                 repo_path = ?3,
                                 schedule_kind = ?4,
                                 cron_expr = ?5,
                                 github_filter_json = ?6,
                                 prompt = ?7,
                                 provider = ?8,
                                 worktree = ?9,
                                 enabled = ?10,
                                 next_run_at = ?11,
                                 updated_at = ?12,
                                 revision = ?13
                             WHERE id = ?1",
                            params![
                                input.id,
                                input.name.trim(),
                                input.repo_path,
                                input.schedule_kind,
                                input.cron_expr.trim(),
                                filter_json,
                                input.prompt.trim(),
                                input.provider,
                                i64::from(input.worktree),
                                i64::from(input.enabled),
                                next_run_at,
                                now_secs,
                                next_rev,
                            ],
                        )
                        .map_err(|e| format!("update routine '{}': {e}", input.id))?;
                }
                None => {
                    self.conn
                        .execute(
                            "INSERT INTO routines (
                                id, name, repo_path, schedule_kind, cron_expr, github_filter_json,
                                prompt, provider, worktree, enabled, next_run_at, last_run_at,
                                last_status, last_error, created_at, updated_at, revision
                             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, NULL, NULL, NULL, ?12, ?12, 1)",
                            params![
                                input.id,
                                input.name.trim(),
                                input.repo_path,
                                input.schedule_kind,
                                input.cron_expr.trim(),
                                filter_json,
                                input.prompt.trim(),
                                input.provider,
                                i64::from(input.worktree),
                                i64::from(input.enabled),
                                next_run_at,
                                now_secs,
                            ],
                        )
                        .map_err(|e| format!("insert routine '{}': {e}", input.id))?;
                }
            }
            self.get_routine(&input.id)?
                .ok_or_else(|| format!("routine '{}' vanished after save", input.id))
        })
    }

    /// Deletes a routine definition by ID. Returns `true` if a row was removed.
    pub fn delete_routine(&self, id: &str) -> Result<bool, String> {
        with_busy_retry(|| {
            let changed = self
                .conn
                .execute("DELETE FROM routines WHERE id = ?1", [id])
                .map_err(|e| format!("delete routine '{id}': {e}"))?;
            Ok(changed > 0)
        })
    }

    /// Atomically claims enabled cron routines whose `next_run_at <= now_secs`,
    /// advancing their `next_run_at` inside an `IMMEDIATE` transaction so
    /// concurrent ticks or daemon restarts never double-fire a routine.
    pub fn claim_due_routines(
        &self,
        now_secs: i64,
        limit: usize,
    ) -> Result<Vec<RoutineRecord>, String> {
        let cap = i64::try_from(limit.max(1)).unwrap_or(16);
        with_busy_retry(|| {
            let tx = rusqlite::Transaction::new_unchecked(
                &self.conn,
                rusqlite::TransactionBehavior::Immediate,
            )
            .map_err(|e| format!("begin routine claim tx: {e}"))?;
            let mut due = Vec::new();
            {
                let mut stmt = tx
                    .prepare(
                        "SELECT id, name, repo_path, schedule_kind, cron_expr, github_filter_json,
                                prompt, provider, worktree, enabled, next_run_at, last_run_at,
                                last_status, last_error, created_at, updated_at, revision
                         FROM routines
                         WHERE enabled = 1
                           AND schedule_kind = 'cron'
                           AND next_run_at IS NOT NULL
                           AND next_run_at <= ?1
                         ORDER BY next_run_at ASC, id ASC
                         LIMIT ?2",
                    )
                    .map_err(|e| format!("prepare due routines: {e}"))?;
                let rows = stmt
                    .query_map(params![now_secs, cap], row_to_routine)
                    .map_err(|e| format!("query due routines: {e}"))?;
                for row in rows {
                    due.push(row.map_err(|e| format!("decode due routine: {e}"))?);
                }
            }

            let mut claimed = Vec::with_capacity(due.len());
            for mut routine in due {
                let next = CronSchedule::parse(&routine.cron_expr)
                    .and_then(|sched| sched.next_after(now_secs))
                    .ok();
                let updated = tx
                    .execute(
                        "UPDATE routines
                         SET next_run_at = ?2,
                             last_run_at = ?3,
                             last_status = 'running',
                             last_error = NULL,
                             updated_at = ?3
                         WHERE id = ?1
                           AND enabled = 1
                           AND next_run_at IS NOT NULL
                           AND next_run_at <= ?3",
                        params![routine.id, next, now_secs],
                    )
                    .map_err(|e| format!("claim routine '{}': {e}", routine.id))?;
                if updated > 0 {
                    routine.next_run_at = next;
                    routine.last_run_at = Some(now_secs);
                    routine.last_status = Some("running".to_string());
                    routine.last_error = None;
                    claimed.push(routine);
                }
            }

            tx.commit()
                .map_err(|e| format!("commit routine claim tx: {e}"))?;
            Ok(claimed)
        })
    }

    /// Returns the earliest `next_run_at` across all enabled cron routines.
    pub fn earliest_next_wake(&self) -> Result<Option<i64>, String> {
        with_busy_retry(|| {
            self.conn
                .query_row(
                    "SELECT MIN(next_run_at)
                     FROM routines
                     WHERE enabled = 1 AND next_run_at IS NOT NULL",
                    [],
                    |row| row.get::<_, Option<i64>>(0),
                )
                .map_err(|e| format!("query earliest next_run_at: {e}"))
        })
    }

    /// Inserts a new run log entry and updates the parent routine's last status.
    pub fn record_run_start(&self, run: &RoutineRunRecord) -> Result<(), String> {
        with_busy_retry(|| {
            self.conn
                .execute(
                    "INSERT INTO routine_runs (
                        id, routine_id, routine_name, repo_path, trigger_source, status,
                        workbench_task_id, workbench_run_id, summary, error_message,
                        started_at, finished_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                    params![
                        run.id,
                        run.routine_id,
                        run.routine_name,
                        run.repo_path,
                        run.trigger_source,
                        run.status,
                        run.workbench_task_id,
                        run.workbench_run_id,
                        run.summary,
                        run.error_message,
                        run.started_at,
                        run.finished_at,
                    ],
                )
                .map_err(|e| format!("insert routine run '{}': {e}", run.id))?;
            self.conn
                .execute(
                    "UPDATE routines
                     SET last_run_at = ?2, last_status = ?3, last_error = ?4, updated_at = ?2
                     WHERE id = ?1",
                    params![
                        run.routine_id,
                        run.started_at,
                        run.status,
                        run.error_message
                    ],
                )
                .map_err(|e| format!("update routine status '{}': {e}", run.routine_id))?;
            Ok(())
        })
    }

    /// Updates a run log entry with its terminal status and syncs the parent routine.
    pub fn record_run_finish(&self, finish: &RoutineRunFinish<'_>) -> Result<(), String> {
        with_busy_retry(|| {
            self.conn
                .execute(
                    "UPDATE routine_runs
                     SET status = ?2,
                         workbench_task_id = COALESCE(?3, workbench_task_id),
                         workbench_run_id = COALESCE(?4, workbench_run_id),
                         summary = ?5,
                         error_message = ?6,
                         finished_at = ?7
                     WHERE id = ?1",
                    params![
                        finish.run_id,
                        finish.status,
                        finish.workbench_task_id,
                        finish.workbench_run_id,
                        finish.summary,
                        finish.error_message,
                        finish.finished_at,
                    ],
                )
                .map_err(|e| format!("finish routine run '{}': {e}", finish.run_id))?;
            self.conn
                .execute(
                    "UPDATE routines
                     SET last_status = ?2, last_error = ?3, updated_at = ?4
                     WHERE id = ?1",
                    params![
                        finish.routine_id,
                        finish.status,
                        finish.error_message,
                        finish.finished_at
                    ],
                )
                .map_err(|e| {
                    format!(
                        "update routine terminal status '{}': {e}",
                        finish.routine_id
                    )
                })?;
            Ok(())
        })
    }

    /// Lists recent routine runs (newest first), optionally filtered by `repo_path`.
    pub fn list_runs(
        &self,
        repo_path: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Vec<RoutineRunRecord>, String> {
        let cap = i64::try_from(limit.unwrap_or(MAX_RUN_LOGS_DEFAULT).clamp(1, 200)).unwrap_or(50);
        with_busy_retry(|| {
            let mut out = Vec::new();
            if let Some(repo) = repo_path {
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT id, routine_id, routine_name, repo_path, trigger_source, status,
                                workbench_task_id, workbench_run_id, summary, error_message,
                                started_at, finished_at
                         FROM routine_runs
                         WHERE repo_path = ?1
                         ORDER BY started_at DESC, id DESC
                         LIMIT ?2",
                    )
                    .map_err(|e| format!("prepare routine_runs list: {e}"))?;
                let rows = stmt
                    .query_map(params![repo, cap], row_to_run)
                    .map_err(|e| format!("query routine_runs list: {e}"))?;
                for row in rows {
                    out.push(row.map_err(|e| format!("decode routine run row: {e}"))?);
                }
            } else {
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT id, routine_id, routine_name, repo_path, trigger_source, status,
                                workbench_task_id, workbench_run_id, summary, error_message,
                                started_at, finished_at
                         FROM routine_runs
                         ORDER BY started_at DESC, id DESC
                         LIMIT ?1",
                    )
                    .map_err(|e| format!("prepare routine_runs list: {e}"))?;
                let rows = stmt
                    .query_map(params![cap], row_to_run)
                    .map_err(|e| format!("query routine_runs list: {e}"))?;
                for row in rows {
                    out.push(row.map_err(|e| format!("decode routine run row: {e}"))?);
                }
            }
            Ok(out)
        })
    }

    /// Counts currently running routine executions.
    pub fn active_run_count(&self) -> Result<usize, String> {
        with_busy_retry(|| {
            let count: i64 = self
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM routine_runs WHERE status = 'running'",
                    [],
                    |row| row.get(0),
                )
                .map_err(|e| format!("count active routine runs: {e}"))?;
            Ok(usize::try_from(count.max(0)).unwrap_or(0))
        })
    }
}

pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn validate_upsert(input: &RoutineUpsert) -> Result<(), String> {
    if !crate::workbench::is_record_id(&input.id) {
        return Err("routine id must be 1..=128 ASCII alphanumeric, '_' or '-' characters".into());
    }
    let name = input.name.trim();
    if name.is_empty() || name.len() > 160 || name.chars().any(char::is_control) {
        return Err("routine name must be 1..=160 printable characters".into());
    }
    if !matches!(input.schedule_kind.as_str(), "cron" | "github_pr") {
        return Err("schedule_kind must be 'cron' or 'github_pr'".into());
    }
    if input.schedule_kind == "cron" {
        CronSchedule::parse(&input.cron_expr).map_err(|e| e.message)?;
    }
    let prompt = input.prompt.trim();
    if prompt.is_empty() || prompt.len() > 16_384 {
        return Err("routine prompt must be 1..=16384 characters".into());
    }
    if !["codex", "claude", "grok", "agy"].contains(&input.provider.as_str()) {
        return Err(format!(
            "unsupported routine provider '{}'; expected one of codex, claude, grok, agy",
            input.provider
        ));
    }
    Ok(())
}

fn row_to_routine(row: &rusqlite::Row<'_>) -> rusqlite::Result<RoutineRecord> {
    let filter_raw: Option<String> = row.get(5)?;
    let github_filter = filter_raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<GitHubTriggerFilter>(s).ok());
    Ok(RoutineRecord {
        id: row.get(0)?,
        name: row.get(1)?,
        repo_path: row.get(2)?,
        schedule_kind: row.get(3)?,
        cron_expr: row.get(4)?,
        github_filter,
        prompt: row.get(6)?,
        provider: row.get(7)?,
        worktree: row.get::<_, i64>(8)? != 0,
        enabled: row.get::<_, i64>(9)? != 0,
        next_run_at: row.get(10)?,
        last_run_at: row.get(11)?,
        last_status: row.get(12)?,
        last_error: row.get(13)?,
        created_at: row.get(14)?,
        updated_at: row.get(15)?,
        revision: row.get(16)?,
    })
}

fn row_to_run(row: &rusqlite::Row<'_>) -> rusqlite::Result<RoutineRunRecord> {
    Ok(RoutineRunRecord {
        id: row.get(0)?,
        routine_id: row.get(1)?,
        routine_name: row.get(2)?,
        repo_path: row.get(3)?,
        trigger_source: row.get(4)?,
        status: row.get(5)?,
        workbench_task_id: row.get(6)?,
        workbench_run_id: row.get(7)?,
        summary: row.get(8)?,
        error_message: row.get(9)?,
        started_at: row.get(10)?,
        finished_at: row.get(11)?,
    })
}

fn with_busy_retry<T>(mut op: impl FnMut() -> Result<T, String>) -> Result<T, String> {
    for attempt in 0..BUSY_RETRIES {
        match op() {
            Ok(val) => return Ok(val),
            Err(err) if attempt + 1 < BUSY_RETRIES && is_busy_error(&err) => {
                std::thread::sleep(BUSY_RETRY_PAUSE * (attempt + 1));
            }
            Err(err) => return Err(err),
        }
    }
    op()
}

fn is_busy_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("database is locked") || lower.contains("sqlite_busy")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_upsert(id: &str, repo: &str) -> RoutineUpsert {
        RoutineUpsert {
            id: id.to_string(),
            name: "Nightly test triage".to_string(),
            repo_path: repo.to_string(),
            schedule_kind: "cron".to_string(),
            cron_expr: "0 2 * * *".to_string(),
            github_filter: None,
            prompt: "Run failing tests and summarize root causes.".to_string(),
            provider: "claude".to_string(),
            worktree: true,
            enabled: true,
        }
    }

    #[test]
    fn wal_mode_put_list_claim_is_atomic_and_never_double_fires() {
        let dir = tempfile::tempdir().unwrap();
        let store_a = RoutinesStore::open_in_profile(dir.path()).unwrap();
        let store_b = RoutinesStore::open_in_profile(dir.path()).unwrap();

        let saved = store_a
            .put_routine(
                &sample_upsert("nightly-triage", "/tmp/repo-a"),
                1_767_577_500,
            )
            .unwrap();
        assert_eq!(saved.revision, 1);
        let due_at = saved
            .next_run_at
            .expect("enabled cron routine has next_run_at");

        // Second connection sees the saved routine immediately over WAL.
        let listed = store_b.list_routines(Some("/tmp/repo-a")).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "nightly-triage");

        // Claiming at due_at returns the routine once and advances next_run_at.
        let first_claim = store_a.claim_due_routines(due_at, 8).unwrap();
        assert_eq!(first_claim.len(), 1);
        assert!(first_claim[0].next_run_at.unwrap() > due_at);

        // Concurrent/second claim at the same timestamp returns nothing (no duplicates).
        let second_claim = store_b.claim_due_routines(due_at, 8).unwrap();
        assert!(second_claim.is_empty());
    }
}
