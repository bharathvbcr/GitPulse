//! Persistent Merge Train Coordinator backed by `dc_store` (`workbench.sqlite`).
//!
//! Tracks ordered queued lanes, selected target branches, live collision risk
//! preflight snapshots (`insights::collision_risk`), and active Pure-ODB
//! conflict proposal refs (`refs/gitpulse/proposals/...`) across desktop app
//! restarts.

use crate::engine::git_cli::{git_text, validate_repo};
use crate::engine::git_writer::validate_ref_name;
use crate::engine::land_proposals::{self, ProposalSummary};
use crate::insights::{self, CollisionRisk};
use crate::ipc_error::CommandError;
use crate::workbench::intake::now_millis;
use crate::workbench::WorkbenchState;
use dc_store::Store;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS waylode_merge_train_repos (
    repo_path TEXT PRIMARY KEY,
    target_branch TEXT NOT NULL,
    verify_in_scratch INTEGER NOT NULL DEFAULT 1,
    remove_worktrees INTEGER NOT NULL DEFAULT 0,
    collision_snapshot_json TEXT,
    updated_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS waylode_merge_train_lanes (
    repo_path TEXT NOT NULL,
    branch TEXT NOT NULL,
    worktree_path TEXT,
    position INTEGER NOT NULL,
    status TEXT NOT NULL,
    source_oid TEXT,
    proposal_ref TEXT,
    conflict_paths_json TEXT NOT NULL DEFAULT '[]',
    error_code TEXT,
    error_message TEXT,
    pr_number INTEGER,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (repo_path, branch)
);
"#;

/// Lifecycle state of a lane tracked in the persistent Merge Train Coordinator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeTrainLaneStatus {
    Queued,
    VerifiedReady,
    ConflictPaused,
    Landed,
    Held,
    Failed,
}

impl MergeTrainLaneStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::VerifiedReady => "verified_ready",
            Self::ConflictPaused => "conflict_paused",
            Self::Landed => "landed",
            Self::Held => "held",
            Self::Failed => "failed",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "verified_ready" => Self::VerifiedReady,
            "conflict_paused" => Self::ConflictPaused,
            "landed" => Self::Landed,
            "held" => Self::Held,
            "failed" => Self::Failed,
            _ => Self::Queued,
        }
    }
}

/// One queued or recently evaluated lane in a repository's merge train.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeTrainLane {
    pub branch: String,
    pub worktree_path: Option<String>,
    pub position: i64,
    pub status: MergeTrainLaneStatus,
    pub source_oid: Option<String>,
    pub proposal_ref: Option<String>,
    pub conflict_paths: Vec<String>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub pr_number: Option<u64>,
    pub updated_at_ms: i64,
}

/// Input lane specification when enqueuing worktrees or PR branches into the train.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeTrainEnqueueLaneInput {
    pub branch: String,
    pub worktree_path: Option<String>,
    pub source_oid: Option<String>,
    pub pr_number: Option<u64>,
}

/// Request to enqueue one or more lanes against a target branch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeTrainEnqueueRequest {
    pub target_branch: Option<String>,
    pub lanes: Vec<MergeTrainEnqueueLaneInput>,
    pub verify_in_scratch: Option<bool>,
    pub remove_worktrees: Option<bool>,
}

/// Unified snapshot returned to the Merge Train UI, PullRequestDetail, and MCP.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeTrainSnapshot {
    pub repo_path: String,
    pub target_branch: String,
    pub verify_in_scratch: bool,
    pub remove_worktrees: bool,
    pub lanes: Vec<MergeTrainLane>,
    pub collisions: Option<CollisionRisk>,
    pub proposals: Vec<ProposalSummary>,
    pub updated_at_ms: i64,
}

/// Outcome record pushed into the coordinator after a batch land run.
#[derive(Debug, Clone)]
pub struct LaneOutcomeUpdate {
    pub branch: String,
    pub worktree_path: Option<String>,
    pub ok: bool,
    pub source_oid: Option<String>,
    pub proposal_ref: Option<String>,
    pub conflict_paths: Vec<String>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
}

fn ensure_schema(store: &Store) -> Result<(), CommandError> {
    store
        .connection()
        .execute_batch(SCHEMA_SQL)
        .map_err(|e| CommandError::plain(format!("merge train schema init failed: {e}")))
}

fn canonical_repo_key(repo_path: &str) -> Result<String, CommandError> {
    let repo = validate_repo(repo_path)?;
    Ok(repo.to_string_lossy().into_owned())
}

fn default_target_branch(repo_path: &str) -> String {
    let Ok(repo) = validate_repo(repo_path) else {
        return "main".to_string();
    };
    crate::engine::git_reader::compute_default_base(&repo)
        .checked()
        .ok()
        .and_then(|d| d.base.map(|(name, _)| name))
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "main".to_string())
}

fn resolve_branch_oid(repo_path: &str, branch: &str) -> Option<String> {
    let repo = validate_repo(repo_path).ok()?;
    let ref_name = format!("refs/heads/{branch}^{{commit}}");
    git_text(&repo, &["rev-parse", "--verify", &ref_name])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn ensure_repo_row(
    store: &Store,
    repo_key: &str,
    target_override: Option<&str>,
    verify_override: Option<bool>,
    remove_override: Option<bool>,
) -> Result<(String, bool, bool, Option<CollisionRisk>, i64), CommandError> {
    ensure_schema(store)?;
    let now = now_millis();
    let existing: Option<(String, i64, i64, Option<String>, i64)> = store
        .connection()
        .query_row(
            "SELECT target_branch, verify_in_scratch, remove_worktrees, collision_snapshot_json, updated_at_ms
             FROM waylode_merge_train_repos WHERE repo_path = ?1",
            params![repo_key],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .optional()
        .map_err(|e| CommandError::plain(format!("merge train repo query failed: {e}")))?;

    let (mut target, mut verify, mut remove, mut collisions, mut updated_at) = match existing {
        Some((t, v, r, c_json, ts)) => (
            t,
            v != 0,
            r != 0,
            c_json.and_then(|raw| serde_json::from_str::<CollisionRisk>(&raw).ok()),
            ts,
        ),
        None => {
            let t = target_override
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| default_target_branch(repo_key));
            let v = verify_override.unwrap_or(true);
            let r = remove_override.unwrap_or(false);
            store
                .connection()
                .execute(
                    "INSERT INTO waylode_merge_train_repos
                     (repo_path, target_branch, verify_in_scratch, remove_worktrees, collision_snapshot_json, updated_at_ms)
                     VALUES (?1, ?2, ?3, ?4, NULL, ?5)",
                    params![repo_key, t, i64::from(v), i64::from(r), now],
                )
                .map_err(|e| CommandError::plain(format!("merge train repo insert failed: {e}")))?;
            return Ok((t, v, r, None, now));
        }
    };

    let mut changed = false;
    if let Some(next_target) = target_override.map(str::trim).filter(|s| !s.is_empty()) {
        validate_ref_name(next_target)?;
        if target != next_target {
            target = next_target.to_string();
            changed = true;
        }
    }
    if let Some(next_verify) = verify_override {
        if verify != next_verify {
            verify = next_verify;
            changed = true;
        }
    }
    if let Some(next_remove) = remove_override {
        if remove != next_remove {
            remove = next_remove;
            changed = true;
        }
    }

    if changed {
        updated_at = now;
        store
            .connection()
            .execute(
                "UPDATE waylode_merge_train_repos
                 SET target_branch = ?2, verify_in_scratch = ?3, remove_worktrees = ?4, updated_at_ms = ?5
                 WHERE repo_path = ?1",
                params![repo_key, target, i64::from(verify), i64::from(remove), updated_at],
            )
            .map_err(|e| CommandError::plain(format!("merge train repo update failed: {e}")))?;
    }

    // Keep collisions intact on config-only updates.
    if collisions.is_none() {
        collisions = None;
    }

    Ok((target, verify, remove, collisions, updated_at))
}

fn load_lanes_from_store(
    store: &Store,
    repo_key: &str,
) -> Result<Vec<MergeTrainLane>, CommandError> {
    ensure_schema(store)?;
    let mut stmt = store
        .connection()
        .prepare(
            "SELECT branch, worktree_path, position, status, source_oid, proposal_ref,
                    conflict_paths_json, error_code, error_message, pr_number, updated_at_ms
             FROM waylode_merge_train_lanes
             WHERE repo_path = ?1
             ORDER BY position ASC, branch ASC",
        )
        .map_err(|e| CommandError::plain(format!("merge train lanes prepare failed: {e}")))?;
    let rows = stmt
        .query_map(params![repo_key], |row| {
            let status_raw: String = row.get(3)?;
            let conflict_json: String = row.get(6)?;
            let conflict_paths: Vec<String> =
                serde_json::from_str(&conflict_json).unwrap_or_default();
            let pr_num: Option<i64> = row.get(9)?;
            Ok(MergeTrainLane {
                branch: row.get(0)?,
                worktree_path: row.get(1)?,
                position: row.get(2)?,
                status: MergeTrainLaneStatus::parse(&status_raw),
                source_oid: row.get(4)?,
                proposal_ref: row.get(5)?,
                conflict_paths,
                error_code: row.get(7)?,
                error_message: row.get(8)?,
                pr_number: pr_num.and_then(|n| u64::try_from(n).ok()),
                updated_at_ms: row.get(10)?,
            })
        })
        .map_err(|e| CommandError::plain(format!("merge train lanes query failed: {e}")))?;

    let mut lanes = Vec::new();
    for row in rows {
        lanes.push(
            row.map_err(|e| CommandError::plain(format!("merge train lane decode failed: {e}")))?,
        );
    }
    Ok(lanes)
}

fn live_proposals(repo_key: &str, target_branch: &str) -> Vec<ProposalSummary> {
    let Ok(repo) = validate_repo(repo_key) else {
        return Vec::new();
    };
    land_proposals::list_proposals_report(&repo, Some(target_branch))
        .or_else(|_| land_proposals::list_proposals_report(&repo, None))
        .map(|r| r.proposals)
        .unwrap_or_default()
}

fn reconcile_lanes_with_proposals(lanes: &mut [MergeTrainLane], proposals: &[ProposalSummary]) {
    let by_source: HashMap<&str, &ProposalSummary> = proposals
        .iter()
        .map(|p| (p.source_commit_oid.as_str(), p))
        .collect();
    let by_ref: HashSet<&str> = proposals.iter().map(|p| p.ref_name.as_str()).collect();

    for lane in lanes.iter_mut() {
        if let Some(existing_ref) = lane.proposal_ref.as_deref() {
            if !by_ref.contains(existing_ref) {
                lane.proposal_ref = None;
                if lane.status == MergeTrainLaneStatus::ConflictPaused {
                    lane.status = MergeTrainLaneStatus::Queued;
                }
            }
        }
        if lane.proposal_ref.is_none() {
            if let Some(oid) = lane.source_oid.as_deref() {
                if let Some(prop) = by_source.get(oid) {
                    lane.proposal_ref = Some(prop.ref_name.clone());
                    if lane.status != MergeTrainLaneStatus::Landed {
                        lane.status = MergeTrainLaneStatus::ConflictPaused;
                    }
                }
            }
        }
    }
}

/// Loads the persistent merge-train snapshot directly from a `dc_store::Store`.
pub fn load_snapshot_in_store(
    store: &Store,
    repo_path: &str,
    refresh_collisions: bool,
) -> Result<MergeTrainSnapshot, CommandError> {
    let repo_key = canonical_repo_key(repo_path)?;
    let (target_branch, verify_in_scratch, remove_worktrees, mut collisions, mut updated_at_ms) =
        ensure_repo_row(store, &repo_key, None, None, None)?;

    if refresh_collisions {
        let fresh = insights::collision_risk(&repo_key);
        let serialized = serde_json::to_string(&fresh).ok();
        updated_at_ms = now_millis();
        let _ = store.connection().execute(
            "UPDATE waylode_merge_train_repos
             SET collision_snapshot_json = ?2, updated_at_ms = ?3
             WHERE repo_path = ?1",
            params![repo_key, serialized, updated_at_ms],
        );
        collisions = Some(fresh);
    }

    let proposals = live_proposals(&repo_key, &target_branch);
    let mut lanes = load_lanes_from_store(store, &repo_key)?;
    reconcile_lanes_with_proposals(&mut lanes, &proposals);

    Ok(MergeTrainSnapshot {
        repo_path: repo_key,
        target_branch,
        verify_in_scratch,
        remove_worktrees,
        lanes,
        collisions,
        proposals,
        updated_at_ms,
    })
}

/// Read-only snapshot loader for MCP callers when a profile may not yet exist.
pub fn load_snapshot_readonly(
    store: Option<&Store>,
    repo_path: &str,
    refresh_collisions: bool,
) -> Result<MergeTrainSnapshot, CommandError> {
    let repo_key = canonical_repo_key(repo_path)?;
    let Some(store) = store else {
        let target_branch = default_target_branch(&repo_key);
        let proposals = live_proposals(&repo_key, &target_branch);
        let collisions = refresh_collisions.then(|| insights::collision_risk(&repo_key));
        return Ok(MergeTrainSnapshot {
            repo_path: repo_key,
            target_branch,
            verify_in_scratch: true,
            remove_worktrees: false,
            lanes: Vec::new(),
            collisions,
            proposals,
            updated_at_ms: now_millis(),
        });
    };

    // Check if table exists on readonly connection before querying.
    let has_table: bool = store
        .connection()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'waylode_merge_train_repos')",
            [],
            |row| row.get::<_, i64>(0).map(|v| v != 0),
        )
        .unwrap_or(false);
    if !has_table {
        let target_branch = default_target_branch(&repo_key);
        let proposals = live_proposals(&repo_key, &target_branch);
        let collisions = refresh_collisions.then(|| insights::collision_risk(&repo_key));
        return Ok(MergeTrainSnapshot {
            repo_path: repo_key,
            target_branch,
            verify_in_scratch: true,
            remove_worktrees: false,
            lanes: Vec::new(),
            collisions,
            proposals,
            updated_at_ms: now_millis(),
        });
    }

    let repo_row: Option<(String, i64, i64, Option<String>, i64)> = store
        .connection()
        .query_row(
            "SELECT target_branch, verify_in_scratch, remove_worktrees, collision_snapshot_json, updated_at_ms
             FROM waylode_merge_train_repos WHERE repo_path = ?1",
            params![repo_key],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .optional()
        .map_err(|e| CommandError::plain(format!("merge train readonly query failed: {e}")))?;

    let (target_branch, verify_in_scratch, remove_worktrees, saved_collisions, updated_at_ms) =
        match repo_row {
            Some((t, v, r, c, ts)) => (
                t,
                v != 0,
                r != 0,
                c.and_then(|raw| serde_json::from_str::<CollisionRisk>(&raw).ok()),
                ts,
            ),
            None => (
                default_target_branch(&repo_key),
                true,
                false,
                None,
                now_millis(),
            ),
        };

    let collisions = if refresh_collisions {
        Some(insights::collision_risk(&repo_key))
    } else {
        saved_collisions
    };
    let proposals = live_proposals(&repo_key, &target_branch);
    let mut lanes = load_lanes_from_store(store, &repo_key).unwrap_or_default();
    reconcile_lanes_with_proposals(&mut lanes, &proposals);

    Ok(MergeTrainSnapshot {
        repo_path: repo_key,
        target_branch,
        verify_in_scratch,
        remove_worktrees,
        lanes,
        collisions,
        proposals,
        updated_at_ms,
    })
}

pub fn enqueue_lanes_in_store(
    store: &Store,
    repo_path: &str,
    request: &MergeTrainEnqueueRequest,
) -> Result<MergeTrainSnapshot, CommandError> {
    let repo_key = canonical_repo_key(repo_path)?;
    ensure_repo_row(
        store,
        &repo_key,
        request.target_branch.as_deref(),
        request.verify_in_scratch,
        request.remove_worktrees,
    )?;

    let mut next_pos: i64 = store
        .connection()
        .query_row(
            "SELECT COALESCE(MAX(position), 0) + 1 FROM waylode_merge_train_lanes WHERE repo_path = ?1",
            params![repo_key],
            |row| row.get(0),
        )
        .unwrap_or(1);

    let now = now_millis();
    for lane in &request.lanes {
        let branch = lane.branch.trim();
        if branch.is_empty() {
            continue;
        }
        validate_ref_name(branch)?;
        let source_oid = lane
            .source_oid
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| resolve_branch_oid(&repo_key, branch));
        let existing_pos: Option<i64> = store
            .connection()
            .query_row(
                "SELECT position FROM waylode_merge_train_lanes WHERE repo_path = ?1 AND branch = ?2",
                params![repo_key, branch],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| CommandError::plain(format!("merge train lane lookup failed: {e}")))?;

        let pos = match existing_pos {
            Some(p) => p,
            None => {
                let p = next_pos;
                next_pos += 1;
                p
            }
        };

        store
            .connection()
            .execute(
                "INSERT INTO waylode_merge_train_lanes
                 (repo_path, branch, worktree_path, position, status, source_oid, proposal_ref,
                  conflict_paths_json, error_code, error_message, pr_number, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, '[]', NULL, NULL, ?7, ?8)
                 ON CONFLICT(repo_path, branch) DO UPDATE SET
                   worktree_path = COALESCE(excluded.worktree_path, waylode_merge_train_lanes.worktree_path),
                   source_oid = COALESCE(excluded.source_oid, waylode_merge_train_lanes.source_oid),
                   pr_number = COALESCE(excluded.pr_number, waylode_merge_train_lanes.pr_number),
                   status = CASE
                     WHEN waylode_merge_train_lanes.status = 'conflict_paused' THEN 'conflict_paused'
                     ELSE 'queued'
                   END,
                   updated_at_ms = excluded.updated_at_ms",
                params![
                    repo_key,
                    branch,
                    lane.worktree_path.as_deref(),
                    pos,
                    MergeTrainLaneStatus::Queued.as_str(),
                    source_oid.as_deref(),
                    lane.pr_number.map(|n| n as i64),
                    now,
                ],
            )
            .map_err(|e| CommandError::plain(format!("merge train enqueue failed: {e}")))?;
    }

    load_snapshot_in_store(store, &repo_key, true)
}

pub fn dequeue_lane_in_store(
    store: &Store,
    repo_path: &str,
    branch: &str,
) -> Result<MergeTrainSnapshot, CommandError> {
    let repo_key = canonical_repo_key(repo_path)?;
    ensure_schema(store)?;
    store
        .connection()
        .execute(
            "DELETE FROM waylode_merge_train_lanes WHERE repo_path = ?1 AND branch = ?2",
            params![repo_key, branch.trim()],
        )
        .map_err(|e| CommandError::plain(format!("merge train dequeue failed: {e}")))?;
    load_snapshot_in_store(store, &repo_key, false)
}

pub fn update_config_in_store(
    store: &Store,
    repo_path: &str,
    target_branch: Option<&str>,
    verify_in_scratch: Option<bool>,
    remove_worktrees: Option<bool>,
) -> Result<MergeTrainSnapshot, CommandError> {
    let repo_key = canonical_repo_key(repo_path)?;
    ensure_repo_row(
        store,
        &repo_key,
        target_branch,
        verify_in_scratch,
        remove_worktrees,
    )?;
    load_snapshot_in_store(store, &repo_key, false)
}

pub fn record_batch_outcomes_in_store(
    store: &Store,
    repo_path: &str,
    target_branch: &str,
    outcomes: &[LaneOutcomeUpdate],
) -> Result<(), CommandError> {
    let repo_key = canonical_repo_key(repo_path)?;
    ensure_repo_row(store, &repo_key, Some(target_branch), None, None)?;
    let now = now_millis();

    let mut next_pos: i64 = store
        .connection()
        .query_row(
            "SELECT COALESCE(MAX(position), 0) + 1 FROM waylode_merge_train_lanes WHERE repo_path = ?1",
            params![repo_key],
            |row| row.get(0),
        )
        .unwrap_or(1);

    for out in outcomes {
        let status = if out.ok {
            MergeTrainLaneStatus::Landed
        } else if out.error_code.as_deref() == Some("conflict") || out.proposal_ref.is_some() {
            MergeTrainLaneStatus::ConflictPaused
        } else if out.error_code.as_deref() == Some("held") {
            MergeTrainLaneStatus::Held
        } else {
            MergeTrainLaneStatus::Failed
        };
        let conflict_json =
            serde_json::to_string(&out.conflict_paths).unwrap_or_else(|_| "[]".to_string());
        let existing_pos: Option<i64> = store
            .connection()
            .query_row(
                "SELECT position FROM waylode_merge_train_lanes WHERE repo_path = ?1 AND branch = ?2",
                params![repo_key, out.branch],
                |row| row.get(0),
            )
            .optional()
            .unwrap_or(None);
        let pos = existing_pos.unwrap_or_else(|| {
            let p = next_pos;
            next_pos += 1;
            p
        });

        store
            .connection()
            .execute(
                "INSERT INTO waylode_merge_train_lanes
                 (repo_path, branch, worktree_path, position, status, source_oid, proposal_ref,
                  conflict_paths_json, error_code, error_message, pr_number, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, ?11)
                 ON CONFLICT(repo_path, branch) DO UPDATE SET
                   worktree_path = COALESCE(excluded.worktree_path, waylode_merge_train_lanes.worktree_path),
                   status = excluded.status,
                   source_oid = COALESCE(excluded.source_oid, waylode_merge_train_lanes.source_oid),
                   proposal_ref = excluded.proposal_ref,
                   conflict_paths_json = excluded.conflict_paths_json,
                   error_code = excluded.error_code,
                   error_message = excluded.error_message,
                   updated_at_ms = excluded.updated_at_ms",
                params![
                    repo_key,
                    out.branch,
                    out.worktree_path.as_deref(),
                    pos,
                    status.as_str(),
                    out.source_oid.as_deref(),
                    out.proposal_ref.as_deref(),
                    conflict_json,
                    out.error_code.as_deref(),
                    out.error_message.as_deref(),
                    now,
                ],
            )
            .map_err(|e| CommandError::plain(format!("merge train outcome persist failed: {e}")))?;
    }
    Ok(())
}

pub fn mark_proposal_landed_in_store(
    store: &Store,
    repo_path: &str,
    proposal_ref: &str,
    source_commit_oid: &str,
) -> Result<(), CommandError> {
    let repo_key = canonical_repo_key(repo_path)?;
    ensure_schema(store)?;
    let now = now_millis();
    store
        .connection()
        .execute(
            "UPDATE waylode_merge_train_lanes
             SET status = ?1, proposal_ref = NULL, conflict_paths_json = '[]',
                 error_code = NULL, error_message = NULL, updated_at_ms = ?2
             WHERE repo_path = ?3 AND (proposal_ref = ?4 OR source_oid = ?5)",
            params![
                MergeTrainLaneStatus::Landed.as_str(),
                now,
                repo_key,
                proposal_ref,
                source_commit_oid,
            ],
        )
        .map_err(|e| CommandError::plain(format!("merge train mark landed failed: {e}")))?;
    Ok(())
}

// WorkbenchState convenience wrappers.

pub fn load_snapshot(
    host: &WorkbenchState,
    repo_path: &str,
    refresh_collisions: bool,
) -> Result<MergeTrainSnapshot, CommandError> {
    host.with_store(|store| {
        load_snapshot_in_store(store, repo_path, refresh_collisions).map_err(|e| {
            crate::workbench::WorkbenchError::new("merge_train_error", e.into_message())
        })
    })
    .map_err(|e| CommandError::plain(e.message))
}

pub fn enqueue_lanes(
    host: &WorkbenchState,
    repo_path: &str,
    request: &MergeTrainEnqueueRequest,
) -> Result<MergeTrainSnapshot, CommandError> {
    host.with_store(|store| {
        enqueue_lanes_in_store(store, repo_path, request).map_err(|e| {
            crate::workbench::WorkbenchError::new("merge_train_error", e.into_message())
        })
    })
    .map_err(|e| CommandError::plain(e.message))
}

pub fn dequeue_lane(
    host: &WorkbenchState,
    repo_path: &str,
    branch: &str,
) -> Result<MergeTrainSnapshot, CommandError> {
    host.with_store(|store| {
        dequeue_lane_in_store(store, repo_path, branch).map_err(|e| {
            crate::workbench::WorkbenchError::new("merge_train_error", e.into_message())
        })
    })
    .map_err(|e| CommandError::plain(e.message))
}

pub fn update_config(
    host: &WorkbenchState,
    repo_path: &str,
    target_branch: Option<&str>,
    verify_in_scratch: Option<bool>,
    remove_worktrees: Option<bool>,
) -> Result<MergeTrainSnapshot, CommandError> {
    host.with_store(|store| {
        update_config_in_store(
            store,
            repo_path,
            target_branch,
            verify_in_scratch,
            remove_worktrees,
        )
        .map_err(|e| crate::workbench::WorkbenchError::new("merge_train_error", e.into_message()))
    })
    .map_err(|e| CommandError::plain(e.message))
}

pub fn record_batch_outcomes_best_effort(
    host: &WorkbenchState,
    repo_path: &str,
    target_branch: &str,
    outcomes: &[LaneOutcomeUpdate],
) {
    if let Err(err) = host.with_store(|store| {
        record_batch_outcomes_in_store(store, repo_path, target_branch, outcomes).map_err(|e| {
            crate::workbench::WorkbenchError::new("merge_train_error", e.into_message())
        })
    }) {
        log::warn!(
            target: "workbench",
            "merge train failed to persist batch outcomes: {}",
            err.message
        );
    }
}

pub fn mark_proposal_landed_best_effort(
    host: &WorkbenchState,
    repo_path: &str,
    proposal_ref: &str,
    source_commit_oid: &str,
) {
    if let Err(err) = host.with_store(|store| {
        mark_proposal_landed_in_store(store, repo_path, proposal_ref, source_commit_oid).map_err(
            |e| crate::workbench::WorkbenchError::new("merge_train_error", e.into_message()),
        )
    }) {
        log::warn!(
            target: "workbench",
            "merge train failed to mark proposal landed: {}",
            err.message
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_temp_repo() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        crate::test_support::git_in(dir.path(), &["init", "-b", "main"]);
        crate::test_support::git_in(dir.path(), &["config", "user.name", "Test"]);
        crate::test_support::git_in(dir.path(), &["config", "user.email", "test@example.com"]);
        std::fs::write(dir.path().join("README.md"), "hello\n").unwrap();
        crate::test_support::git_in(dir.path(), &["add", "README.md"]);
        crate::test_support::git_in(dir.path(), &["commit", "-m", "init"]);
        dir
    }

    #[test]
    fn queued_lanes_and_target_branch_survive_store_reopen() {
        let repo = init_temp_repo();
        let db_dir = tempfile::TempDir::new().unwrap();
        let db_path = db_dir.path().join("workbench.sqlite");
        let repo_str = repo.path().to_str().unwrap();

        {
            let store = Store::open(&db_path).unwrap();
            let snap = enqueue_lanes_in_store(
                &store,
                repo_str,
                &MergeTrainEnqueueRequest {
                    target_branch: Some("release/v2.4".to_string()),
                    lanes: vec![
                        MergeTrainEnqueueLaneInput {
                            branch: "gitpulse/sync-cache".to_string(),
                            worktree_path: None,
                            source_oid: Some("a".repeat(40)),
                            pr_number: None,
                        },
                        MergeTrainEnqueueLaneInput {
                            branch: "mavi/fix-auth".to_string(),
                            worktree_path: None,
                            source_oid: Some("b".repeat(40)),
                            pr_number: Some(142),
                        },
                    ],
                    verify_in_scratch: Some(true),
                    remove_worktrees: Some(false),
                },
            )
            .unwrap();
            assert_eq!(snap.target_branch, "release/v2.4");
            assert_eq!(snap.lanes.len(), 2);
            assert_eq!(snap.lanes[1].pr_number, Some(142));
        }

        // Reopen store to simulate desktop app restart.
        let reopened = Store::open(&db_path).unwrap();
        let snap = load_snapshot_in_store(&reopened, repo_str, false).unwrap();
        assert_eq!(snap.target_branch, "release/v2.4");
        assert!(snap.verify_in_scratch);
        assert!(!snap.remove_worktrees);
        assert_eq!(snap.lanes.len(), 2);
        assert_eq!(snap.lanes[0].branch, "gitpulse/sync-cache");
        assert_eq!(snap.lanes[1].branch, "mavi/fix-auth");
        assert_eq!(snap.lanes[1].pr_number, Some(142));
    }
}
