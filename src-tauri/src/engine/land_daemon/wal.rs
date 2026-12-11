//! SQLite write-ahead log (`land_wal.sqlite`) for the local land coordinator.
//!
//! Persists submitted queue entries before acknowledging clients, records
//! terminal outcomes even when clients disconnect mid-batch, and enables
//! crash recovery on coordinator restart with [`check_already_landed`]
//! reconciliation against `land_identities`.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection};

use crate::engine::git_cli::git_text;
use crate::engine::land_daemon::proto::{JobStatus, WireLandRequest};
use crate::engine::land_queue::{LandError, LandOutcome, LandTelemetry};
use crate::engine::sqlite_wal::{enter_wal, LEDGER_WAL_PATIENCE};
use crate::ledger::land_identity::check_already_landed;

const WAL_SCHEMA_VERSION: i64 = 1;
const MAX_TERMINAL_ROWS: i64 = 10_000;

/// Unfinished WAL entry loaded at coordinator startup for replay/reconciliation.
#[derive(Debug, Clone)]
pub struct PendingWalJob {
    pub job_id: String,
    pub batch_id: String,
    pub batch_index: usize,
    pub request: WireLandRequest,
}

/// Durable SQLite WAL store for the land coordinator.
pub struct LandWal {
    db_path: PathBuf,
    conn: Mutex<Connection>,
}

impl LandWal {
    pub fn open(db_path: PathBuf) -> Result<Self, String> {
        validate_wal_paths(&db_path)?;
        if let Some(parent) = db_path.parent() {
            crate::fs_entry::ensure_private_dir(parent)
                .map_err(|e| format!("failed creating WAL dir {}: {e}", parent.display()))?;
        }
        validate_wal_paths(&db_path)?;
        let conn = Connection::open(&db_path)
            .map_err(|e| format!("failed opening {}: {e}", db_path.display()))?;
        conn.busy_timeout(Duration::from_secs(5))
            .map_err(|e| format!("land_wal busy_timeout: {e}"))?;
        let stamped: i64 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(|e| format!("land_wal user_version pragma: {e}"))?;
        if stamped > WAL_SCHEMA_VERSION {
            return Err(format!(
                "{} uses land_wal schema version {stamped}, newer than this build supports ({WAL_SCHEMA_VERSION})",
                db_path.display()
            ));
        }
        enter_wal(&conn, LEDGER_WAL_PATIENCE).map_err(|e| format!("land_wal WAL setup: {e}"))?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(|e| format!("land_wal synchronous pragma: {e}"))?;
        conn.execute_batch(
            "BEGIN IMMEDIATE;
             CREATE TABLE IF NOT EXISTS land_wal_jobs (
                 job_id          TEXT PRIMARY KEY,
                 batch_id        TEXT NOT NULL,
                 batch_index     INTEGER NOT NULL,
                 repo_path       TEXT NOT NULL,
                 branch          TEXT NOT NULL,
                 target_branch   TEXT NOT NULL,
                 source_oid      TEXT NOT NULL,
                 request_json    TEXT NOT NULL,
                 state           TEXT NOT NULL,
                 outcome_json    TEXT,
                 created_at_ms   INTEGER NOT NULL,
                 updated_at_ms   INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_land_wal_state
                 ON land_wal_jobs(state, created_at_ms, batch_index);
             CREATE INDEX IF NOT EXISTS idx_land_wal_batch
                 ON land_wal_jobs(batch_id, batch_index);
             PRAGMA user_version = 1;
             COMMIT;",
        )
        .map_err(|e| format!("land_wal schema init: {e}"))?;
        Ok(Self {
            db_path,
            conn: Mutex::new(conn),
        })
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Atomically persists a newly submitted batch with `state = 'queued'`.
    pub fn insert_batch(
        &self,
        batch_id: &str,
        jobs: &[(String, usize, WireLandRequest)],
    ) -> Result<(), String> {
        let now = now_epoch_ms();
        let conn = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tx = conn
            .unchecked_transaction()
            .map_err(|e| format!("land_wal begin tx: {e}"))?;
        for (job_id, batch_index, req) in jobs {
            let req_json = serde_json::to_string(req)
                .map_err(|e| format!("serialize WireLandRequest: {e}"))?;
            tx.execute(
                "INSERT INTO land_wal_jobs (
                     job_id, batch_id, batch_index, repo_path, branch, target_branch,
                     source_oid, request_json, state, outcome_json, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'queued', NULL, ?9, ?9)",
                params![
                    job_id,
                    batch_id,
                    *batch_index as i64,
                    req.repo.to_string_lossy().as_ref(),
                    req.branch,
                    req.target_branch,
                    req.source_oid,
                    req_json,
                    now
                ],
            )
            .map_err(|e| format!("land_wal insert job {job_id}: {e}"))?;
        }
        tx.commit().map_err(|e| format!("land_wal commit: {e}"))
    }

    /// Marks a job as terminal (`completed`, `failed`, or `canceled`) and
    /// persists its serialized outcome so reconnecting clients can retrieve it.
    pub fn mark_outcome(
        &self,
        job_id: &str,
        result: &Result<LandOutcome, LandError>,
    ) -> Result<(), String> {
        let state = match result {
            Ok(_) => "completed",
            Err(LandError::Canceled) => "canceled",
            Err(_) => "failed",
        };
        let outcome_json =
            serde_json::to_string(result).map_err(|e| format!("serialize outcome: {e}"))?;
        let now = now_epoch_ms();
        let conn = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        conn.execute(
            "UPDATE land_wal_jobs
             SET state = ?1, outcome_json = ?2, updated_at_ms = ?3
             WHERE job_id = ?4",
            params![state, outcome_json, now, job_id],
        )
        .map_err(|e| format!("land_wal mark_outcome {job_id}: {e}"))?;
        Ok(())
    }

    /// Loads all unfinished (`queued` or `running`) entries ordered FIFO.
    pub fn load_unfinished_jobs(&self) -> Result<Vec<PendingWalJob>, String> {
        let conn = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut stmt = conn
            .prepare(
                "SELECT job_id, batch_id, batch_index, request_json
                 FROM land_wal_jobs
                 WHERE state IN ('queued', 'running')
                 ORDER BY created_at_ms ASC, batch_index ASC",
            )
            .map_err(|e| format!("land_wal prepare unfinished: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .map_err(|e| format!("land_wal query unfinished: {e}"))?;
        let mut out = Vec::new();
        for row in rows {
            let (job_id, batch_id, batch_index, req_json) =
                row.map_err(|e| format!("land_wal read row: {e}"))?;
            match serde_json::from_str::<WireLandRequest>(&req_json) {
                Ok(request) => out.push(PendingWalJob {
                    job_id,
                    batch_id,
                    batch_index: usize::try_from(batch_index).unwrap_or(0),
                    request,
                }),
                Err(err) => {
                    log::warn!(
                        target: "land_daemon",
                        "skipping corrupt WAL entry {job_id}: {err}"
                    );
                }
            }
        }
        Ok(out)
    }

    /// Queries all jobs belonging to `batch_id` ordered by `batch_index`.
    pub fn query_batch(&self, batch_id: &str) -> Result<Vec<JobStatus>, String> {
        let conn = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut stmt = conn
            .prepare(
                "SELECT job_id, batch_id, batch_index, branch, target_branch, state, outcome_json
                 FROM land_wal_jobs
                 WHERE batch_id = ?1
                 ORDER BY batch_index ASC",
            )
            .map_err(|e| format!("land_wal prepare query_batch: {e}"))?;
        let rows = stmt
            .query_map(params![batch_id], map_job_status_row)
            .map_err(|e| format!("land_wal query_batch: {e}"))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("land_wal read status row: {e}"))?);
        }
        Ok(out)
    }

    /// Queries specific jobs by `job_id`.
    pub fn query_outcomes(&self, job_ids: &[String]) -> Result<Vec<JobStatus>, String> {
        let conn = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut stmt = conn
            .prepare(
                "SELECT job_id, batch_id, batch_index, branch, target_branch, state, outcome_json
                 FROM land_wal_jobs
                 WHERE job_id = ?1",
            )
            .map_err(|e| format!("land_wal prepare query_outcomes: {e}"))?;
        let mut out = Vec::new();
        for job_id in job_ids {
            if let Ok(status) = stmt.query_row(params![job_id], map_job_status_row) {
                out.push(status);
            }
        }
        Ok(out)
    }

    /// Prunes oldest terminal rows beyond [`MAX_TERMINAL_ROWS`] to keep the WAL bounded.
    pub fn prune_old_terminal(&self) -> Result<(), String> {
        let conn = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        conn.execute(
            "DELETE FROM land_wal_jobs
             WHERE job_id IN (
                 SELECT job_id FROM land_wal_jobs
                 WHERE state IN ('completed', 'failed', 'canceled')
                 ORDER BY updated_at_ms DESC
                 LIMIT -1 OFFSET ?1
             )",
            params![MAX_TERMINAL_ROWS],
        )
        .map_err(|e| format!("land_wal prune: {e}"))?;
        Ok(())
    }
}

/// Checks whether a pending WAL job was already landed before a crash by
/// inspecting `land_identities` against the current target branch tip.
///
/// Returns `Some(Ok(LandOutcome))` if `source_oid` is already recorded in
/// `land_identities` and reachable from `refs/heads/<target_branch>`, so crash
/// recovery can mark the WAL entry completed without re-applying or duplicating
/// commits.
pub fn reconcile_already_landed(job: &PendingWalJob) -> Option<Result<LandOutcome, LandError>> {
    let req = &job.request;
    let target_ref = format!("refs/heads/{}", req.target_branch);
    let tip = git_text(&req.repo, &["rev-parse", "--verify", &target_ref])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())?;
    let matched = check_already_landed(&req.repo, &target_ref, &req.source_oid, &tip).ok()??;
    Some(Ok(LandOutcome {
        branch: req.branch.clone(),
        target_branch: req.target_branch.clone(),
        source_oid: req.source_oid.clone(),
        landed_oid: matched.landed_oid,
        batch_tip: tip,
        already_landed: true,
        reverted_by: matched.reverted_by,
        checkout_advanced: false,
        checkout_note: None,
        green_ref_note: None,
        would_refuse: None,
        telemetry: LandTelemetry {
            completed_early: true,
            ..LandTelemetry::default()
        },
    }))
}

fn map_job_status_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<JobStatus> {
    let outcome_json: Option<String> = row.get(6)?;
    let outcome = outcome_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<Result<LandOutcome, LandError>>(s).ok());
    Ok(JobStatus {
        job_id: row.get(0)?,
        batch_id: row.get(1)?,
        batch_index: usize::try_from(row.get::<_, i64>(2)?).unwrap_or(0),
        branch: row.get(3)?,
        target_branch: row.get(4)?,
        state: row.get(5)?,
        outcome,
    })
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn validate_wal_paths(db_path: &Path) -> Result<(), String> {
    if let Some(parent) = db_path.parent() {
        match std::fs::symlink_metadata(parent) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(format!(
                    "refusing symlinked or non-directory land_wal dir {}",
                    parent.display()
                ));
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("failed to stat {}: {err}", parent.display())),
        }
    }
    for suffix in ["", "-wal", "-shm"] {
        let mut os = db_path.as_os_str().to_os_string();
        os.push(suffix);
        let candidate = PathBuf::from(os);
        match std::fs::symlink_metadata(&candidate) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
                return Err(format!(
                    "refusing symlinked or non-regular land_wal file {}",
                    candidate.display()
                ));
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("failed to stat {}: {err}", candidate.display())),
        }
    }
    Ok(())
}
