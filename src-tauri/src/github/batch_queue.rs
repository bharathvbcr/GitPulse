//! SQLite-backed resumable PR batch queue (`<repo>/.waylode/pr-batch-queue.sqlite`).
//!
//! Executes mixed merge/close `BulkPlan` batches authorized by a cryptographically
//! verified, single-use v1 `ApprovalTicket`:
//! - `dry_run = true` validates the plan and returns its canonical `plan_digest`
//!   without executing any remote mutation or consuming a ticket.
//! - Starting a new batch verifies the signed ticket against the local host key,
//!   checks expiry and `plan_digest`, atomically consumes the ticket's `nonce`
//!   in SQLite (`consumed_nonces`), and persists all items.
//! - Paces remote calls through `RateGovernor`, checkpoints each PR's state
//!   (`pending`, `completed`, `rate_limited`, `stale_head_oid`, `failed`), pauses
//!   cleanly on `429` responses, halts immediately on stale `head_oid` mismatch,
//!   and resumes cleanly after restarts without duplicating completed PRs or
//!   requesting a new ticket.
//! - Records every executed PR mutation in Waylode's ledger linked to `plan_digest`
//!   and `ticket_id`.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::github::{
    bulk_item_argv, run_pr_action, view_pull_request, GitHubRepoRef, PrMergeMethod,
};
use crate::grants::approval_ticket::{
    compute_plan_digest, verify_approval_ticket, ApprovalTicket, BulkPlan, BulkPlanAction,
    BulkPlanItem,
};
use crate::grants::capability::epoch_secs_to_iso8601;
use crate::ipc_error::CommandError;
use crate::workbench::rate_governor::RateGovernor;

const GITHUB_PROVIDER: &str = "github";
const RATE_PERMIT_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchJobStatus {
    DryRun,
    Running,
    PausedRateLimit,
    HaltedStaleHead,
    Completed,
    Failed,
}

impl BatchJobStatus {
    fn as_str(self) -> &'static str {
        match self {
            BatchJobStatus::DryRun => "dry_run",
            BatchJobStatus::Running => "running",
            BatchJobStatus::PausedRateLimit => "paused_rate_limit",
            BatchJobStatus::HaltedStaleHead => "halted_stale_head",
            BatchJobStatus::Completed => "completed",
            BatchJobStatus::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchItemStatus {
    Pending,
    Completed,
    RateLimited,
    StaleHeadOid,
    Failed,
}

impl BatchItemStatus {
    fn as_str(self) -> &'static str {
        match self {
            BatchItemStatus::Pending => "pending",
            BatchItemStatus::Completed => "completed",
            BatchItemStatus::RateLimited => "rate_limited",
            BatchItemStatus::StaleHeadOid => "stale_head_oid",
            BatchItemStatus::Failed => "failed",
        }
    }

    fn from_str(s: &str) -> Self {
        match s {
            "completed" => BatchItemStatus::Completed,
            "rate_limited" => BatchItemStatus::RateLimited,
            "stale_head_oid" => BatchItemStatus::StaleHeadOid,
            "failed" => BatchItemStatus::Failed,
            _ => BatchItemStatus::Pending,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchItemReport {
    pub number: u64,
    pub action: BulkPlanAction,
    pub head_oid: String,
    pub status: BatchItemStatus,
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BulkBatchReport {
    pub job_id: String,
    pub repo: String,
    pub plan_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket_id: Option<String>,
    pub status: BatchJobStatus,
    pub completed: usize,
    pub remaining: usize,
    pub items: Vec<BatchItemReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone)]
pub enum BatchExecError {
    RateLimited {
        retry_after: Option<Duration>,
        message: String,
    },
    Failed(String),
}

impl BatchExecError {
    fn from_command_error(err: CommandError) -> Self {
        let msg = err.into_message();
        let lower = msg.to_ascii_lowercase();
        if lower.contains("429")
            || lower.contains("secondary rate limit")
            || lower.contains("rate limit exceeded")
            || lower.contains("abuse detection")
        {
            BatchExecError::RateLimited {
                retry_after: None,
                message: msg,
            }
        } else {
            BatchExecError::Failed(msg)
        }
    }
}

/// Execution backend seam so unit tests can deterministically simulate `429`
/// pauses, stale `head_oid` drift, and mid-batch restarts without calling GitHub.
pub trait BatchBackend {
    fn fetch_head_oid(&mut self, pr_number: u64) -> Result<String, BatchExecError>;
    fn execute_item(&mut self, item: &BulkPlanItem) -> Result<String, BatchExecError>;
}

/// Production backend that verifies live head OIDs via `gh pr view` and runs
/// each item through `gh pr merge` / `gh pr close`.
pub struct GhBatchBackend<'a> {
    pub repo_path: &'a str,
    pub remote: &'a GitHubRepoRef,
}

impl BatchBackend for GhBatchBackend<'_> {
    fn fetch_head_oid(&mut self, pr_number: u64) -> Result<String, BatchExecError> {
        let detail = view_pull_request(self.repo_path, pr_number)
            .map_err(BatchExecError::from_command_error)?;
        Ok(detail.head_oid)
    }

    fn execute_item(&mut self, item: &BulkPlanItem) -> Result<String, BatchExecError> {
        let argv = bulk_item_argv(self.remote, item).map_err(BatchExecError::from_command_error)?;
        run_pr_action(self.repo_path, &argv).map_err(BatchExecError::from_command_error)
    }
}

pub fn batch_queue_db_path(repo_root: &Path) -> PathBuf {
    repo_root.join(".waylode").join("pr-batch-queue.sqlite")
}

fn now_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    epoch_secs_to_iso8601(secs)
}

fn new_job_id() -> Result<String, String> {
    let mut buf = [0u8; 8];
    getrandom::fill(&mut buf).map_err(|e| format!("failed to generate batch job id: {e}"))?;
    let mut out = String::from("batch_");
    for b in buf {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    Ok(out)
}

fn open_db(repo_root: &Path) -> Result<Connection, String> {
    let dir = repo_root.join(".waylode");
    if let Ok(meta) = std::fs::symlink_metadata(&dir) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing to open batch queue through symlinked directory {}",
                dir.display()
            ));
        }
    } else {
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
    }
    let db_path = batch_queue_db_path(repo_root);
    if let Ok(meta) = std::fs::symlink_metadata(&db_path) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing to open symlinked batch queue database {}",
                db_path.display()
            ));
        }
    }
    let conn = Connection::open(&db_path).map_err(|e| {
        format!(
            "failed to open batch queue sqlite {}: {e}",
            db_path.display()
        )
    })?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;
         CREATE TABLE IF NOT EXISTS consumed_nonces (
             nonce TEXT PRIMARY KEY,
             ticket_id TEXT NOT NULL,
             plan_digest TEXT NOT NULL,
             consumed_at TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS batch_jobs (
             job_id TEXT PRIMARY KEY,
             repo_slug TEXT NOT NULL,
             plan_digest TEXT NOT NULL,
             ticket_id TEXT NOT NULL,
             ticket_nonce TEXT NOT NULL,
             status TEXT NOT NULL,
             last_error TEXT,
             created_at TEXT NOT NULL,
             updated_at TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS batch_items (
             job_id TEXT NOT NULL,
             seq INTEGER NOT NULL,
             pr_number INTEGER NOT NULL,
             action TEXT NOT NULL,
             head_oid TEXT NOT NULL,
             method TEXT,
             delete_branch INTEGER NOT NULL DEFAULT 0,
             comment TEXT,
             status TEXT NOT NULL,
             attempts INTEGER NOT NULL DEFAULT 0,
             last_error TEXT,
             updated_at TEXT NOT NULL,
             PRIMARY KEY (job_id, seq),
             FOREIGN KEY (job_id) REFERENCES batch_jobs(job_id) ON DELETE CASCADE
         );",
    )
    .map_err(|e| format!("failed to initialize batch queue schema: {e}"))?;
    Ok(conn)
}

#[derive(Debug)]
struct PersistedJob {
    job_id: String,
    repo_slug: String,
    plan_digest: String,
    ticket_id: String,
}

#[derive(Debug)]
struct PersistedItem {
    seq: i64,
    item: BulkPlanItem,
    status: BatchItemStatus,
    attempts: u32,
    last_error: Option<String>,
}

fn load_job(conn: &Connection, job_id: &str) -> Result<(PersistedJob, Vec<PersistedItem>), String> {
    let job: Option<PersistedJob> = conn
        .query_row(
            "SELECT job_id, repo_slug, plan_digest, ticket_id FROM batch_jobs WHERE job_id = ?1",
            params![job_id],
            |row| {
                Ok(PersistedJob {
                    job_id: row.get(0)?,
                    repo_slug: row.get(1)?,
                    plan_digest: row.get(2)?,
                    ticket_id: row.get(3)?,
                })
            },
        )
        .optional()
        .map_err(|e| format!("failed to load batch job {job_id}: {e}"))?;
    let job = job.ok_or_else(|| format!("batch job {job_id:?} does not exist"))?;

    let mut stmt = conn
        .prepare(
            "SELECT seq, pr_number, action, head_oid, method, delete_branch, comment, status, attempts, last_error
             FROM batch_items WHERE job_id = ?1 ORDER BY seq ASC",
        )
        .map_err(|e| format!("failed to prepare batch_items query: {e}"))?;
    let rows = stmt
        .query_map(params![job_id], |row| {
            let action_str: String = row.get(2)?;
            let action = if action_str == "close" {
                BulkPlanAction::Close
            } else {
                BulkPlanAction::Merge
            };
            let method_str: Option<String> = row.get(4)?;
            let method = match method_str.as_deref() {
                Some("squash") => Some(PrMergeMethod::Squash),
                Some("rebase") => Some(PrMergeMethod::Rebase),
                Some("merge") => Some(PrMergeMethod::Merge),
                _ => None,
            };
            let del_int: i64 = row.get(5)?;
            let status_str: String = row.get(7)?;
            Ok(PersistedItem {
                seq: row.get(0)?,
                item: BulkPlanItem {
                    number: row.get::<_, i64>(1)? as u64,
                    action,
                    head_oid: row.get(3)?,
                    method,
                    delete_branch: del_int != 0,
                    comment: row.get(6)?,
                },
                status: BatchItemStatus::from_str(&status_str),
                attempts: row.get::<_, i64>(8)? as u32,
                last_error: row.get(9)?,
            })
        })
        .map_err(|e| format!("failed to query batch_items: {e}"))?;
    let mut items = Vec::new();
    for r in rows {
        items.push(r.map_err(|e| format!("failed to decode batch item: {e}"))?);
    }
    Ok((job, items))
}

fn create_authorized_job(
    repo_root: &Path,
    conn: &mut Connection,
    plan: &BulkPlan,
    ticket: &ApprovalTicket,
) -> Result<(PersistedJob, Vec<PersistedItem>), String> {
    verify_approval_ticket(repo_root, ticket)?;
    let plan_digest = plan.digest()?;
    if !plan_digest.eq_ignore_ascii_case(&ticket.plan_digest) {
        return Err(format!(
            "BulkPlan digest {} does not match signed approval ticket digest {}",
            plan_digest, ticket.plan_digest
        ));
    }
    if plan.repo.trim() != ticket.repo.trim() {
        return Err(format!(
            "BulkPlan repo {:?} does not match signed approval ticket repo {:?}",
            plan.repo, ticket.repo
        ));
    }

    let job_id = new_job_id()?;
    let now = now_iso();
    let tx = conn
        .transaction()
        .map_err(|e| format!("failed to begin batch transaction: {e}"))?;

    // Atomically consume the single-use ticket nonce in SQLite.
    let existing: Option<(String, String)> = tx
        .query_row(
            "SELECT ticket_id, consumed_at FROM consumed_nonces WHERE nonce = ?1",
            params![&ticket.nonce],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|e| format!("failed to check nonce replay ledger: {e}"))?;
    if let Some((prev_ticket, consumed_at)) = existing {
        return Err(format!(
            "approval ticket nonce {:?} was already consumed by ticket {prev_ticket} at {consumed_at} (replay rejected)",
            ticket.nonce
        ));
    }
    tx.execute(
        "INSERT INTO consumed_nonces (nonce, ticket_id, plan_digest, consumed_at) VALUES (?1, ?2, ?3, ?4)",
        params![&ticket.nonce, &ticket.ticket_id, &plan_digest, &now],
    )
    .map_err(|e| format!("failed to record consumed nonce: {e}"))?;

    tx.execute(
        "INSERT INTO batch_jobs (job_id, repo_slug, plan_digest, ticket_id, ticket_nonce, status, last_error, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, ?7)",
        params![
            &job_id,
            plan.repo.trim(),
            &plan_digest,
            &ticket.ticket_id,
            &ticket.nonce,
            BatchJobStatus::Running.as_str(),
            &now,
        ],
    )
    .map_err(|e| format!("failed to persist batch job: {e}"))?;

    let mut persisted_items = Vec::with_capacity(plan.items.len());
    for (idx, item) in plan.items.iter().enumerate() {
        let method_str = match item.action {
            BulkPlanAction::Merge => Some(match item.method.unwrap_or(PrMergeMethod::Merge) {
                PrMergeMethod::Merge => "merge",
                PrMergeMethod::Squash => "squash",
                PrMergeMethod::Rebase => "rebase",
            }),
            BulkPlanAction::Close => None,
        };
        tx.execute(
            "INSERT INTO batch_items (job_id, seq, pr_number, action, head_oid, method, delete_branch, comment, status, attempts, last_error, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, NULL, ?10)",
            params![
                &job_id,
                idx as i64,
                item.number as i64,
                item.action.as_str(),
                item.head_oid.trim().to_ascii_lowercase(),
                method_str,
                if item.delete_branch { 1i64 } else { 0i64 },
                item.comment.as_deref(),
                BatchItemStatus::Pending.as_str(),
                &now,
            ],
        )
        .map_err(|e| format!("failed to persist batch item #{}: {e}", item.number))?;
        persisted_items.push(PersistedItem {
            seq: idx as i64,
            item: item.clone(),
            status: BatchItemStatus::Pending,
            attempts: 0,
            last_error: None,
        });
    }

    tx.commit()
        .map_err(|e| format!("failed to commit batch job creation: {e}"))?;

    Ok((
        PersistedJob {
            job_id,
            repo_slug: plan.repo.trim().to_string(),
            plan_digest,
            ticket_id: ticket.ticket_id.clone(),
        },
        persisted_items,
    ))
}

fn record_pr_mutation_in_ledger(
    repo_path: &str,
    job: &PersistedJob,
    item: &BulkPlanItem,
    outcome: crate::ledger::Outcome,
    detail_msg: Option<&str>,
) {
    let action = match item.action {
        BulkPlanAction::Merge => "github.pr.merge",
        BulkPlanAction::Close => "github.pr.close",
    };
    let detail_json = serde_json::json!({
        "phase": "batch_exec",
        "job_id": job.job_id,
        "ticket_id": job.ticket_id,
        "plan_digest": job.plan_digest,
        "pr_number": item.number,
        "head_oid": item.head_oid,
        "detail": detail_msg,
    })
    .to_string();

    crate::ledger::record(crate::ledger::Draft {
        repo_path: repo_path.to_string(),
        action: action.to_string(),
        object: Some(format!(
            "{}#{}@{}",
            job.repo_slug, item.number, item.head_oid
        )),
        actor_kind: Some(crate::ledger::ActorKind::Human),
        outcome: Some(outcome),
        detail_json: Some(detail_json),
        ..Default::default()
    });
}

fn build_report(
    job: &PersistedJob,
    items: &[PersistedItem],
    status: BatchJobStatus,
    last_error: Option<String>,
) -> BulkBatchReport {
    let completed = items
        .iter()
        .filter(|i| i.status == BatchItemStatus::Completed)
        .count();
    let remaining = items.len().saturating_sub(completed);
    BulkBatchReport {
        job_id: job.job_id.clone(),
        repo: job.repo_slug.clone(),
        plan_digest: job.plan_digest.clone(),
        ticket_id: Some(job.ticket_id.clone()),
        status,
        completed,
        remaining,
        items: items
            .iter()
            .map(|i| BatchItemReport {
                number: i.item.number,
                action: i.item.action,
                head_oid: i.item.head_oid.clone(),
                status: i.status,
                attempts: i.attempts,
                last_error: i.last_error.clone(),
            })
            .collect(),
        last_error,
    }
}

/// Executes or resumes a `BulkPlan` batch using the SQLite checkpoint store and `RateGovernor`.
#[allow(clippy::too_many_arguments)]
pub fn execute_bulk_plan(
    repo_path: &str,
    plan: &BulkPlan,
    dry_run: bool,
    approval_ticket: Option<&ApprovalTicket>,
    resume_job_id: Option<&str>,
    governor: &RateGovernor,
    backend: &mut dyn BatchBackend,
) -> Result<BulkBatchReport, String> {
    if dry_run {
        let digest = plan.digest()?;
        return Ok(BulkBatchReport {
            job_id: "dry_run".to_string(),
            repo: plan.repo.trim().to_string(),
            plan_digest: digest,
            ticket_id: None,
            status: BatchJobStatus::DryRun,
            completed: 0,
            remaining: plan.items.len(),
            items: plan
                .items
                .iter()
                .map(|i| BatchItemReport {
                    number: i.number,
                    action: i.action,
                    head_oid: i.head_oid.clone(),
                    status: BatchItemStatus::Pending,
                    attempts: 0,
                    last_error: None,
                })
                .collect(),
            last_error: None,
        });
    }

    let repo_root = Path::new(repo_path);
    let mut conn = open_db(repo_root)?;

    let (job, mut items) = if let Some(job_id) =
        resume_job_id.map(str::trim).filter(|s| !s.is_empty())
    {
        let (job, items) = load_job(&conn, job_id)?;
        // Integrity check: verify persisted items still match the originally signed plan_digest.
        let persisted_plan: Vec<BulkPlanItem> = items.iter().map(|i| i.item.clone()).collect();
        let recomputed = compute_plan_digest(&job.repo_slug, &persisted_plan)?;
        if !recomputed.eq_ignore_ascii_case(&job.plan_digest) {
            return Err(format!(
                "persisted batch job {} failed plan_digest integrity check (stored {}, computed {})",
                job.job_id, job.plan_digest, recomputed
            ));
        }
        conn.execute(
            "UPDATE batch_jobs SET status = ?1, last_error = NULL, updated_at = ?2 WHERE job_id = ?3",
            params![BatchJobStatus::Running.as_str(), now_iso(), &job.job_id],
        )
        .map_err(|e| format!("failed to mark resumed batch running: {e}"))?;
        (job, items)
    } else {
        let ticket = approval_ticket.ok_or_else(|| {
            "executing a non-dry-run BulkPlan requires a signed single-use approval ticket"
                .to_string()
        })?;
        create_authorized_job(repo_root, &mut conn, plan, ticket)?
    };

    for entry in &mut items {
        if entry.status == BatchItemStatus::Completed {
            continue;
        }

        let _permit = match governor.acquire_within(GITHUB_PROVIDER, RATE_PERMIT_WAIT) {
            Ok(permit) => permit,
            Err(wait) => {
                let msg = format!("GitHub rate governor backoff active: {wait}");
                entry.status = BatchItemStatus::RateLimited;
                entry.last_error = Some(msg.clone());
                let now = now_iso();
                let _ = conn.execute(
                    "UPDATE batch_items SET status = ?1, last_error = ?2, updated_at = ?3 WHERE job_id = ?4 AND seq = ?5",
                    params![entry.status.as_str(), &msg, &now, &job.job_id, entry.seq],
                );
                let _ = conn.execute(
                    "UPDATE batch_jobs SET status = ?1, last_error = ?2, updated_at = ?3 WHERE job_id = ?4",
                    params![BatchJobStatus::PausedRateLimit.as_str(), &msg, &now, &job.job_id],
                );
                return Ok(build_report(
                    &job,
                    &items,
                    BatchJobStatus::PausedRateLimit,
                    Some(msg),
                ));
            }
        };

        // Always verify live head_oid before mutating; halt immediately on drift.
        match backend.fetch_head_oid(entry.item.number) {
            Ok(live_oid) => {
                if !live_oid.trim().eq_ignore_ascii_case(&entry.item.head_oid) {
                    let msg = format!(
                        "PR #{} head_oid drift: live head is {}, signed plan pins {} (halting batch)",
                        entry.item.number,
                        live_oid.trim(),
                        entry.item.head_oid
                    );
                    entry.status = BatchItemStatus::StaleHeadOid;
                    entry.last_error = Some(msg.clone());
                    let now = now_iso();
                    let _ = conn.execute(
                        "UPDATE batch_items SET status = ?1, last_error = ?2, updated_at = ?3 WHERE job_id = ?4 AND seq = ?5",
                        params![entry.status.as_str(), &msg, &now, &job.job_id, entry.seq],
                    );
                    let _ = conn.execute(
                        "UPDATE batch_jobs SET status = ?1, last_error = ?2, updated_at = ?3 WHERE job_id = ?4",
                        params![BatchJobStatus::HaltedStaleHead.as_str(), &msg, &now, &job.job_id],
                    );
                    record_pr_mutation_in_ledger(
                        repo_path,
                        &job,
                        &entry.item,
                        crate::ledger::Outcome::Blocked,
                        Some(&msg),
                    );
                    return Ok(build_report(
                        &job,
                        &items,
                        BatchJobStatus::HaltedStaleHead,
                        Some(msg),
                    ));
                }
            }
            Err(BatchExecError::RateLimited {
                retry_after,
                message,
            }) => {
                governor.record_rate_limit(GITHUB_PROVIDER, retry_after);
                entry.status = BatchItemStatus::RateLimited;
                entry.attempts = entry.attempts.saturating_add(1);
                entry.last_error = Some(message.clone());
                let now = now_iso();
                let _ = conn.execute(
                    "UPDATE batch_items SET status = ?1, attempts = ?2, last_error = ?3, updated_at = ?4 WHERE job_id = ?5 AND seq = ?6",
                    params![
                        entry.status.as_str(),
                        entry.attempts as i64,
                        &message,
                        &now,
                        &job.job_id,
                        entry.seq,
                    ],
                );
                let _ = conn.execute(
                    "UPDATE batch_jobs SET status = ?1, last_error = ?2, updated_at = ?3 WHERE job_id = ?4",
                    params![BatchJobStatus::PausedRateLimit.as_str(), &message, &now, &job.job_id],
                );
                return Ok(build_report(
                    &job,
                    &items,
                    BatchJobStatus::PausedRateLimit,
                    Some(message),
                ));
            }
            Err(BatchExecError::Failed(message)) => {
                entry.status = BatchItemStatus::Failed;
                entry.attempts = entry.attempts.saturating_add(1);
                entry.last_error = Some(message.clone());
                let now = now_iso();
                let _ = conn.execute(
                    "UPDATE batch_items SET status = ?1, attempts = ?2, last_error = ?3, updated_at = ?4 WHERE job_id = ?5 AND seq = ?6",
                    params![
                        entry.status.as_str(),
                        entry.attempts as i64,
                        &message,
                        &now,
                        &job.job_id,
                        entry.seq,
                    ],
                );
                let _ = conn.execute(
                    "UPDATE batch_jobs SET status = ?1, last_error = ?2, updated_at = ?3 WHERE job_id = ?4",
                    params![BatchJobStatus::Failed.as_str(), &message, &now, &job.job_id],
                );
                return Ok(build_report(
                    &job,
                    &items,
                    BatchJobStatus::Failed,
                    Some(message),
                ));
            }
        }

        entry.attempts = entry.attempts.saturating_add(1);
        match backend.execute_item(&entry.item) {
            Ok(output) => {
                governor.record_success(GITHUB_PROVIDER);
                entry.status = BatchItemStatus::Completed;
                entry.last_error = None;
                let now = now_iso();
                conn.execute(
                    "UPDATE batch_items SET status = ?1, attempts = ?2, last_error = NULL, updated_at = ?3 WHERE job_id = ?4 AND seq = ?5",
                    params![
                        entry.status.as_str(),
                        entry.attempts as i64,
                        &now,
                        &job.job_id,
                        entry.seq,
                    ],
                )
                .map_err(|e| format!("failed to checkpoint completed PR #{}: {e}", entry.item.number))?;
                record_pr_mutation_in_ledger(
                    repo_path,
                    &job,
                    &entry.item,
                    crate::ledger::Outcome::Ok,
                    Some(&output),
                );
            }
            Err(BatchExecError::RateLimited {
                retry_after,
                message,
            }) => {
                governor.record_rate_limit(GITHUB_PROVIDER, retry_after);
                entry.status = BatchItemStatus::RateLimited;
                entry.last_error = Some(message.clone());
                let now = now_iso();
                let _ = conn.execute(
                    "UPDATE batch_items SET status = ?1, attempts = ?2, last_error = ?3, updated_at = ?4 WHERE job_id = ?5 AND seq = ?6",
                    params![
                        entry.status.as_str(),
                        entry.attempts as i64,
                        &message,
                        &now,
                        &job.job_id,
                        entry.seq,
                    ],
                );
                let _ = conn.execute(
                    "UPDATE batch_jobs SET status = ?1, last_error = ?2, updated_at = ?3 WHERE job_id = ?4",
                    params![BatchJobStatus::PausedRateLimit.as_str(), &message, &now, &job.job_id],
                );
                return Ok(build_report(
                    &job,
                    &items,
                    BatchJobStatus::PausedRateLimit,
                    Some(message),
                ));
            }
            Err(BatchExecError::Failed(message)) => {
                entry.status = BatchItemStatus::Failed;
                entry.last_error = Some(message.clone());
                let now = now_iso();
                let _ = conn.execute(
                    "UPDATE batch_items SET status = ?1, attempts = ?2, last_error = ?3, updated_at = ?4 WHERE job_id = ?5 AND seq = ?6",
                    params![
                        entry.status.as_str(),
                        entry.attempts as i64,
                        &message,
                        &now,
                        &job.job_id,
                        entry.seq,
                    ],
                );
                let _ = conn.execute(
                    "UPDATE batch_jobs SET status = ?1, last_error = ?2, updated_at = ?3 WHERE job_id = ?4",
                    params![BatchJobStatus::Failed.as_str(), &message, &now, &job.job_id],
                );
                return Ok(build_report(
                    &job,
                    &items,
                    BatchJobStatus::Failed,
                    Some(message),
                ));
            }
        }
    }

    conn.execute(
        "UPDATE batch_jobs SET status = ?1, last_error = NULL, updated_at = ?2 WHERE job_id = ?3",
        params![BatchJobStatus::Completed.as_str(), now_iso(), &job.job_id],
    )
    .map_err(|e| format!("failed to finalize batch job: {e}"))?;

    Ok(build_report(&job, &items, BatchJobStatus::Completed, None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grants::approval_ticket::{issue_approval_ticket, HumanConfirmation};
    use crate::workbench::rate_governor::RateGovernorConfig;
    use std::collections::HashMap;

    struct MockBackend {
        live_heads: HashMap<u64, String>,
        rate_limit_once_on: Option<u64>,
        executed: Vec<(u64, BulkPlanAction)>,
    }

    impl BatchBackend for MockBackend {
        fn fetch_head_oid(&mut self, pr_number: u64) -> Result<String, BatchExecError> {
            self.live_heads
                .get(&pr_number)
                .cloned()
                .ok_or_else(|| BatchExecError::Failed(format!("unknown PR #{pr_number}")))
        }

        fn execute_item(&mut self, item: &BulkPlanItem) -> Result<String, BatchExecError> {
            if self.rate_limit_once_on == Some(item.number) {
                self.rate_limit_once_on = None;
                return Err(BatchExecError::RateLimited {
                    retry_after: Some(Duration::from_millis(5)),
                    message: "HTTP 429 secondary rate limit exceeded".into(),
                });
            }
            self.executed.push((item.number, item.action));
            Ok(format!("ok #{}", item.number))
        }
    }

    fn make_plan() -> BulkPlan {
        BulkPlan {
            repo: "acme/waylode".into(),
            items: vec![
                BulkPlanItem {
                    number: 10,
                    action: BulkPlanAction::Merge,
                    head_oid: "1111111111111111111111111111111111111111".into(),
                    method: Some(PrMergeMethod::Squash),
                    delete_branch: true,
                    comment: None,
                },
                BulkPlanItem {
                    number: 11,
                    action: BulkPlanAction::Close,
                    head_oid: "2222222222222222222222222222222222222222".into(),
                    method: None,
                    delete_branch: false,
                    comment: Some("duplicate of #10".into()),
                },
                BulkPlanItem {
                    number: 12,
                    action: BulkPlanAction::Merge,
                    head_oid: "3333333333333333333333333333333333333333".into(),
                    method: Some(PrMergeMethod::Merge),
                    delete_branch: false,
                    comment: None,
                },
            ],
        }
    }

    #[test]
    fn dry_run_returns_digest_without_remote_calls() {
        let dir = crate::test_support::git_repo();
        let plan = make_plan();
        let gov = RateGovernor::new(RateGovernorConfig::default());
        let mut backend = MockBackend {
            live_heads: HashMap::new(),
            rate_limit_once_on: None,
            executed: Vec::new(),
        };
        let report = execute_bulk_plan(
            dir.path().to_str().unwrap(),
            &plan,
            true,
            None,
            None,
            &gov,
            &mut backend,
        )
        .expect("dry_run");
        assert_eq!(report.status, BatchJobStatus::DryRun);
        assert_eq!(report.plan_digest, plan.digest().unwrap());
        assert!(backend.executed.is_empty());
    }

    #[test]
    fn batch_pauses_on_429_and_resumes_after_restart_without_duplicates_or_new_ticket() {
        let dir = crate::test_support::git_repo();
        let repo = dir.path().to_str().unwrap();
        let plan = make_plan();
        let human = HumanConfirmation::confirm_on_host("alice").unwrap();
        let ticket = issue_approval_ticket(dir.path(), &plan, 300, &human).unwrap();

        let live_heads: HashMap<u64, String> = plan
            .items
            .iter()
            .map(|i| (i.number, i.head_oid.clone()))
            .collect();

        // Run 1: PR #10 completes, PR #11 hits HTTP 429 and pauses.
        let gov1 = RateGovernor::new(RateGovernorConfig {
            base_backoff: Duration::from_millis(5),
            max_backoff: Duration::from_millis(20),
            ..RateGovernorConfig::default()
        });
        let mut backend1 = MockBackend {
            live_heads: live_heads.clone(),
            rate_limit_once_on: Some(11),
            executed: Vec::new(),
        };
        let paused = execute_bulk_plan(
            repo,
            &plan,
            false,
            Some(&ticket),
            None,
            &gov1,
            &mut backend1,
        )
        .expect("run 1");
        assert_eq!(paused.status, BatchJobStatus::PausedRateLimit);
        assert_eq!(paused.completed, 1);
        assert_eq!(paused.remaining, 2);
        assert_eq!(backend1.executed, vec![(10, BulkPlanAction::Merge)]);

        // Replaying the same ticket to start a brand-new job is rejected hard.
        let replay_err = execute_bulk_plan(
            repo,
            &plan,
            false,
            Some(&ticket),
            None,
            &gov1,
            &mut backend1,
        )
        .unwrap_err();
        assert!(replay_err.contains("replay"), "{replay_err}");

        // Run 2: Simulate process restart with a fresh RateGovernor & fresh backend,
        // resuming by job_id with NO new ticket.
        let gov2 = RateGovernor::new(RateGovernorConfig::default());
        let mut backend2 = MockBackend {
            live_heads,
            rate_limit_once_on: None,
            executed: Vec::new(),
        };
        let resumed = execute_bulk_plan(
            repo,
            &plan,
            false,
            None,
            Some(&paused.job_id),
            &gov2,
            &mut backend2,
        )
        .expect("run 2 resume");
        assert_eq!(resumed.status, BatchJobStatus::Completed);
        assert_eq!(resumed.completed, 3);
        assert_eq!(resumed.remaining, 0);
        // PR #10 was NOT duplicated; only #11 and #12 ran after restart!
        assert_eq!(
            backend2.executed,
            vec![(11, BulkPlanAction::Close), (12, BulkPlanAction::Merge)]
        );
    }

    #[test]
    fn batch_halts_immediately_on_stale_head_oid_mismatch() {
        let dir = crate::test_support::git_repo();
        let repo = dir.path().to_str().unwrap();
        let plan = make_plan();
        let human = HumanConfirmation::confirm_on_host("alice").unwrap();
        let ticket = issue_approval_ticket(dir.path(), &plan, 300, &human).unwrap();

        let mut live_heads: HashMap<u64, String> = plan
            .items
            .iter()
            .map(|i| (i.number, i.head_oid.clone()))
            .collect();
        // Simulate a new commit pushed to PR #11 after operator signed the plan.
        live_heads.insert(11, "9999999999999999999999999999999999999999".into());

        let gov = RateGovernor::new(RateGovernorConfig::default());
        let mut backend = MockBackend {
            live_heads,
            rate_limit_once_on: None,
            executed: Vec::new(),
        };
        let report = execute_bulk_plan(repo, &plan, false, Some(&ticket), None, &gov, &mut backend)
            .expect("stale halt");
        assert_eq!(report.status, BatchJobStatus::HaltedStaleHead);
        assert_eq!(report.completed, 1);
        // PR #11 and #12 must NOT have executed!
        assert_eq!(backend.executed, vec![(10, BulkPlanAction::Merge)]);
        assert_eq!(report.items[1].status, BatchItemStatus::StaleHeadOid);
    }
}
