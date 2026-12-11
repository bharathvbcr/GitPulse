//! Managed `CiPlaybookEngine` background worker with durable `dc_store` state.
//!
//! Receives settled CI failure events from `workbench::ci_watch`, persists
//! playbook configurations, retry counters, cooldown timestamps, and head-SHA
//! deduplication records inside `dc_store` (`workbench.sqlite`), fetches bounded
//! failed run logs framed with `UNTRUSTED_CI_LOG_BEGIN` / `UNTRUSTED_CI_LOG_END`,
//! and records bounded remediation worktree launches.

use crate::github::ci_watch_playbook::{
    CiAutoFixPlaybook, CiFailureEvent, CiFixLaneLaunchSpec, CiPlaybookEngine, PlaybookEvaluation,
    PlaybookRetryRecord, PlaybookSkipReason, DEFAULT_PLAYBOOK_COOLDOWN_SECS,
    DEFAULT_PLAYBOOK_MAX_RETRIES,
};
use crate::github::outcome::RunOutcome;
use crate::ipc_error::CommandError;
use crate::workbench::intake::now_millis;
use crate::workbench::WorkbenchState;
use dc_store::Store;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const WORKER_POLL_PERIOD: Duration = Duration::from_secs(4);
const MAX_PENDING_EVENTS: usize = 64;

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS waylode_ci_playbooks (
    id TEXT PRIMARY KEY,
    config_json TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS waylode_ci_playbook_history (
    history_key TEXT PRIMARY KEY,
    attempts INTEGER NOT NULL DEFAULT 0,
    last_triggered_at_secs INTEGER,
    last_head_sha TEXT,
    last_run_id INTEGER,
    updated_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS waylode_ci_playbook_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_path TEXT NOT NULL,
    branch TEXT NOT NULL,
    workflow_name TEXT NOT NULL,
    check_name TEXT NOT NULL,
    run_id INTEGER NOT NULL,
    head_sha TEXT NOT NULL,
    decision TEXT NOT NULL,
    detail_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);
"#;

/// Settled CI failure queued by `ci_watch` for the managed playbook worker.
#[derive(Debug, Clone)]
pub struct PendingCiFailure {
    pub repo_path: String,
    pub run_id: u64,
    pub workflow_name: String,
    pub check_name: String,
    pub branch: String,
    pub head_sha: String,
    pub conclusion: String,
    pub run_url: String,
    pub observed_at_secs: u64,
}

/// Persisted evaluation event surfaced to the Merge Train UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiPlaybookEventRecord {
    pub id: i64,
    pub repo_path: String,
    pub branch: String,
    pub workflow_name: String,
    pub check_name: String,
    pub run_id: u64,
    pub head_sha: String,
    pub decision: String,
    pub task_id: Option<String>,
    pub attempt_number: Option<u32>,
    pub max_retries: Option<u32>,
    pub remaining_retries: Option<u32>,
    pub skip_reason: Option<String>,
    pub launcher: Option<String>,
    pub created_at_ms: i64,
}

/// Snapshot of CI Auto-Fix Playbook worker state for a repository.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CiPlaybookStatusSnapshot {
    pub repo_path: String,
    pub watched_prefixes: Vec<String>,
    pub worker_enabled: bool,
    pub playbooks: Vec<CiAutoFixPlaybook>,
    pub recent_events: Vec<CiPlaybookEventRecord>,
}

/// Manual/UI trigger request for launching a bounded CI remediation worktree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CiPlaybookTriggerRequest {
    pub branch: String,
    pub workflow_name: String,
    pub check_name: Option<String>,
    pub run_id: Option<u64>,
    pub head_sha: Option<String>,
    pub run_url: Option<String>,
    pub raw_log: Option<String>,
}

/// Result of evaluating or triggering a CI remediation playbook.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CiPlaybookTriggerResult {
    pub evaluation: PlaybookEvaluation,
    pub status: CiPlaybookStatusSnapshot,
}

static PENDING_QUEUE: OnceLock<Mutex<VecDeque<PendingCiFailure>>> = OnceLock::new();

fn queue() -> &'static Mutex<VecDeque<PendingCiFailure>> {
    PENDING_QUEUE.get_or_init(|| Mutex::new(VecDeque::new()))
}

/// Enqueues a settled CI failure from `ci_watch` into the managed worker queue.
pub fn enqueue_failure(item: PendingCiFailure) {
    let mut guard = queue()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if guard.len() >= MAX_PENDING_EVENTS {
        guard.pop_front();
    }
    guard.push_back(item);
}

fn pop_pending() -> Option<PendingCiFailure> {
    let mut guard = queue()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.pop_front()
}

pub fn default_playbooks() -> Vec<CiAutoFixPlaybook> {
    vec![
        CiAutoFixPlaybook {
            id: "default-mavi-ci".to_string(),
            name: "Mavi CI Auto-Fix".to_string(),
            enabled: true,
            workflow_pattern: "*".to_string(),
            check_pattern: "*".to_string(),
            branch_prefix: "mavi/".to_string(),
            launcher: "claude".to_string(),
            instruction_template: "Diagnose the failing CI check on this Mavi branch, apply a minimal targeted fix, and verify tests pass before committing.".to_string(),
            max_retries: DEFAULT_PLAYBOOK_MAX_RETRIES,
            cooldown_secs: DEFAULT_PLAYBOOK_COOLDOWN_SECS,
            labels: vec!["ci-autofix".to_string(), "mavi".to_string()],
        },
        CiAutoFixPlaybook {
            id: "default-gitpulse-ci".to_string(),
            name: "Waylode CI Auto-Fix".to_string(),
            enabled: true,
            workflow_pattern: "*".to_string(),
            check_pattern: "*".to_string(),
            branch_prefix: "gitpulse/".to_string(),
            launcher: "claude".to_string(),
            instruction_template: "Diagnose the failing CI check on this agent lane branch, apply a minimal targeted fix, and verify tests pass before committing.".to_string(),
            max_retries: DEFAULT_PLAYBOOK_MAX_RETRIES,
            cooldown_secs: DEFAULT_PLAYBOOK_COOLDOWN_SECS,
            labels: vec!["ci-autofix".to_string(), "gitpulse".to_string()],
        },
    ]
}

fn ensure_schema(store: &Store) -> Result<(), CommandError> {
    store
        .connection()
        .execute_batch(SCHEMA_SQL)
        .map_err(|e| CommandError::plain(format!("ci playbook schema init failed: {e}")))
}

/// Loads persisted playbooks and retry/cooldown history from `dc_store`.
pub fn load_engine_from_store(store: &Store) -> Result<CiPlaybookEngine, CommandError> {
    ensure_schema(store)?;
    let mut playbooks = Vec::new();
    {
        let mut stmt = store
            .connection()
            .prepare("SELECT config_json FROM waylode_ci_playbooks ORDER BY id ASC")
            .map_err(|e| CommandError::plain(format!("ci playbooks query failed: {e}")))?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| CommandError::plain(format!("ci playbooks map failed: {e}")))?;
        for row in rows {
            if let Ok(json_str) = row {
                if let Ok(pb) = serde_json::from_str::<CiAutoFixPlaybook>(&json_str) {
                    playbooks.push(pb);
                }
            }
        }
    }
    if playbooks.is_empty() {
        playbooks = default_playbooks();
        let now = now_millis();
        for pb in &playbooks {
            if let Ok(json_str) = serde_json::to_string(pb) {
                let _ = store.connection().execute(
                    "INSERT OR IGNORE INTO waylode_ci_playbooks (id, config_json, updated_at_ms)
                     VALUES (?1, ?2, ?3)",
                    params![pb.id, json_str, now],
                );
            }
        }
    }

    let mut history = BTreeMap::new();
    {
        let mut stmt = store
            .connection()
            .prepare(
                "SELECT history_key, attempts, last_triggered_at_secs, last_head_sha, last_run_id
                 FROM waylode_ci_playbook_history",
            )
            .map_err(|e| CommandError::plain(format!("ci playbook history query failed: {e}")))?;
        let rows = stmt
            .query_map([], |row| {
                let attempts: i64 = row.get(1)?;
                let last_ts: Option<i64> = row.get(2)?;
                let last_sha: Option<String> = row.get(3)?;
                let last_run: Option<i64> = row.get(4)?;
                Ok((
                    row.get::<_, String>(0)?,
                    PlaybookRetryRecord {
                        attempts: u32::try_from(attempts).unwrap_or(0),
                        last_triggered_at_secs: last_ts.and_then(|v| u64::try_from(v).ok()),
                        last_head_sha: last_sha,
                        last_run_id: last_run.and_then(|v| u64::try_from(v).ok()),
                    },
                ))
            })
            .map_err(|e| CommandError::plain(format!("ci playbook history map failed: {e}")))?;
        for row in rows {
            if let Ok((key, rec)) = row {
                history.insert(key, rec);
            }
        }
    }

    Ok(CiPlaybookEngine { playbooks, history })
}

/// Persists updated `CiPlaybookEngine` retry counters and cooldown timestamps to `dc_store`.
pub fn save_history_to_store(store: &Store, engine: &CiPlaybookEngine) -> Result<(), CommandError> {
    ensure_schema(store)?;
    let now = now_millis();
    for (key, rec) in &engine.history {
        store
            .connection()
            .execute(
                "INSERT INTO waylode_ci_playbook_history
                 (history_key, attempts, last_triggered_at_secs, last_head_sha, last_run_id, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(history_key) DO UPDATE SET
                   attempts = excluded.attempts,
                   last_triggered_at_secs = excluded.last_triggered_at_secs,
                   last_head_sha = excluded.last_head_sha,
                   last_run_id = excluded.last_run_id,
                   updated_at_ms = excluded.updated_at_ms",
                params![
                    key,
                    i64::from(rec.attempts),
                    rec.last_triggered_at_secs.map(|v| v as i64),
                    rec.last_head_sha.as_deref(),
                    rec.last_run_id.map(|v| v as i64),
                    now,
                ],
            )
            .map_err(|e| CommandError::plain(format!("ci playbook history persist failed: {e}")))?;
    }
    Ok(())
}

fn record_event_in_store(
    store: &Store,
    event: &CiFailureEvent,
    evaluation: &PlaybookEvaluation,
) -> Result<(), CommandError> {
    ensure_schema(store)?;
    let decision = match evaluation {
        PlaybookEvaluation::Trigger(_) => "trigger",
        PlaybookEvaluation::Skip(_) => "skip",
    };
    let detail_json = serde_json::to_string(evaluation).unwrap_or_else(|_| "{}".to_string());
    store
        .connection()
        .execute(
            "INSERT INTO waylode_ci_playbook_events
             (repo_path, branch, workflow_name, check_name, run_id, head_sha, decision, detail_json, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                event.repo_path,
                event.branch,
                event.workflow_name,
                event.check_name,
                event.run_id as i64,
                event.head_sha,
                decision,
                detail_json,
                now_millis(),
            ],
        )
        .map_err(|e| CommandError::plain(format!("ci playbook event insert failed: {e}")))?;
    Ok(())
}

/// Evaluates a settled CI failure against the persisted `CiPlaybookEngine`,
/// saving updated retry/cooldown state and audit event atomically in `dc_store`.
pub fn evaluate_and_persist_in_store(
    store: &Store,
    event: &CiFailureEvent,
) -> Result<PlaybookEvaluation, CommandError> {
    let mut engine = load_engine_from_store(store)?;
    let evaluation = engine.evaluate(event);
    save_history_to_store(store, &engine)?;
    record_event_in_store(store, event, &evaluation)?;
    Ok(evaluation)
}

fn skip_reason_label(reason: &PlaybookSkipReason) -> String {
    match reason {
        PlaybookSkipReason::NotAFailure { .. } => "Not a CI failure".to_string(),
        PlaybookSkipReason::NoMatchingPlaybook => "No matching playbook".to_string(),
        PlaybookSkipReason::InvalidOrEmptyBranch => "Invalid branch".to_string(),
        PlaybookSkipReason::RetryBudgetExhausted {
            attempts,
            max_retries,
        } => format!("Budget exhausted ({attempts}/{max_retries})"),
        PlaybookSkipReason::CooldownActive { retry_after_secs } => {
            format!("Cooldown active ({retry_after_secs}s remaining)")
        }
        PlaybookSkipReason::DuplicateHeadSha { head_sha } => {
            let short = &head_sha[..head_sha.len().min(8)];
            format!("Already evaluated for {short}")
        }
    }
}

pub fn load_status_in_store(
    store: &Store,
    repo_path: &str,
) -> Result<CiPlaybookStatusSnapshot, CommandError> {
    let engine = load_engine_from_store(store)?;
    let mut stmt = store
        .connection()
        .prepare(
            "SELECT id, repo_path, branch, workflow_name, check_name, run_id, head_sha,
                    decision, detail_json, created_at_ms
             FROM waylode_ci_playbook_events
             WHERE repo_path = ?1
             ORDER BY id DESC
             LIMIT 20",
        )
        .map_err(|e| CommandError::plain(format!("ci playbook events query failed: {e}")))?;

    let rows = stmt
        .query_map(params![repo_path], |row| {
            let detail_json: String = row.get(8)?;
            let parsed = serde_json::from_str::<PlaybookEvaluation>(&detail_json).ok();
            let (task_id, attempt_number, max_retries, remaining_retries, skip_reason, launcher) =
                match parsed {
                    Some(PlaybookEvaluation::Trigger(spec)) => (
                        Some(spec.task_id),
                        Some(spec.attempt_number),
                        Some(spec.attempt_number + spec.remaining_retries),
                        Some(spec.remaining_retries),
                        None,
                        Some(spec.launcher),
                    ),
                    Some(PlaybookEvaluation::Skip(reason)) => (
                        None,
                        None,
                        None,
                        None,
                        Some(skip_reason_label(&reason)),
                        None,
                    ),
                    None => (None, None, None, None, None, None),
                };
            Ok(CiPlaybookEventRecord {
                id: row.get(0)?,
                repo_path: row.get(1)?,
                branch: row.get(2)?,
                workflow_name: row.get(3)?,
                check_name: row.get(4)?,
                run_id: u64::try_from(row.get::<_, i64>(5)?).unwrap_or(0),
                head_sha: row.get(6)?,
                decision: row.get(7)?,
                task_id,
                attempt_number,
                max_retries,
                remaining_retries,
                skip_reason,
                launcher,
                created_at_ms: row.get(9)?,
            })
        })
        .map_err(|e| CommandError::plain(format!("ci playbook events map failed: {e}")))?;

    let mut recent_events = Vec::new();
    for row in rows {
        if let Ok(rec) = row {
            recent_events.push(rec);
        }
    }

    let watched_prefixes = crate::workbench::ci_watch::configured_attempt_prefixes()
        .into_iter()
        .map(|p| {
            let stripped = p.strip_prefix("refs/heads/").unwrap_or(&p);
            format!("{stripped}*")
        })
        .collect();

    Ok(CiPlaybookStatusSnapshot {
        repo_path: repo_path.to_string(),
        watched_prefixes,
        worker_enabled: crate::tool_config::feature_enabled("bg:ci-watch"),
        playbooks: engine.playbooks,
        recent_events,
    })
}

pub fn load_status(
    host: &WorkbenchState,
    repo_path: &str,
) -> Result<CiPlaybookStatusSnapshot, CommandError> {
    let canonical = crate::engine::git_cli::validate_repo(repo_path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| repo_path.to_string());
    host.with_store(|store| {
        load_status_in_store(store, &canonical).map_err(|e| {
            crate::workbench::WorkbenchError::new("ci_playbook_error", e.into_message())
        })
    })
    .map_err(|e| CommandError::plain(e.message))
}

pub fn trigger_remediation(
    host: &WorkbenchState,
    repo_path: &str,
    request: &CiPlaybookTriggerRequest,
) -> Result<CiPlaybookTriggerResult, CommandError> {
    let canonical = crate::engine::git_cli::validate_repo(repo_path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| repo_path.to_string());
    let run_id = request
        .run_id
        .unwrap_or_else(|| (now_millis() as u64) / 1000);
    let raw_log = match request.raw_log.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(raw) => raw.to_string(),
        None => {
            crate::github::fetch_failed_workflow_run_log(&canonical, run_id).unwrap_or_else(|_| {
                format!(
                    "CI workflow '{}' failed on branch '{}'.",
                    request.workflow_name, request.branch
                )
            })
        }
    };
    let head_sha = request
        .head_sha
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            let ref_arg = format!("refs/heads/{}^{{commit}}", request.branch.trim());
            crate::engine::git_cli::git_text(
                std::path::Path::new(&canonical),
                &["rev-parse", "--verify", &ref_arg],
            )
            .ok()
            .map(|s| s.trim().to_string())
        })
        .unwrap_or_default();

    let event = CiFailureEvent {
        repo_path: canonical.clone(),
        run_id,
        workflow_name: request.workflow_name.clone(),
        check_name: request
            .check_name
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| request.workflow_name.clone()),
        branch: request.branch.clone(),
        head_sha,
        conclusion: "failure".to_string(),
        outcome: RunOutcome::Failed,
        run_url: request.run_url.clone().unwrap_or_default(),
        raw_log,
        observed_at_secs: (now_millis().max(0) as u64) / 1000,
    };

    let (evaluation, status) = host
        .with_store(|store| {
            let eval = evaluate_and_persist_in_store(store, &event).map_err(|e| {
                crate::workbench::WorkbenchError::new("ci_playbook_error", e.into_message())
            })?;
            if let PlaybookEvaluation::Trigger(ref spec) = eval {
                enqueue_remediation_lane_in_store(store, spec);
            }
            let snap = load_status_in_store(store, &canonical).map_err(|e| {
                crate::workbench::WorkbenchError::new("ci_playbook_error", e.into_message())
            })?;
            Ok((eval, snap))
        })
        .map_err(|e| CommandError::plain(e.message))?;

    Ok(CiPlaybookTriggerResult { evaluation, status })
}

fn enqueue_remediation_lane_in_store(store: &Store, spec: &CiFixLaneLaunchSpec) {
    let req = crate::workbench::merge_train::MergeTrainEnqueueRequest {
        target_branch: None,
        lanes: vec![crate::workbench::merge_train::MergeTrainEnqueueLaneInput {
            branch: spec.branch.clone(),
            worktree_path: None,
            source_oid: (!spec.base_sha.is_empty()).then(|| spec.base_sha.clone()),
            pr_number: None,
        }],
        verify_in_scratch: Some(true),
        remove_worktrees: None,
    };
    if let Err(err) =
        crate::workbench::merge_train::enqueue_lanes_in_store(store, &spec.repo_path, &req)
    {
        log::warn!(
            target: "workbench",
            "ci playbook worker could not register remediation lane {}: {}",
            spec.branch,
            err.message()
        );
    }
}

/// Processes one pending CI failure from the worker queue.
pub fn process_one_pending(store: &Store, item: PendingCiFailure) -> Option<PlaybookEvaluation> {
    let raw_log = crate::github::fetch_failed_workflow_run_log(&item.repo_path, item.run_id)
        .unwrap_or_else(|_| {
            format!(
                "Workflow '{}' failed on branch '{}' (run {}).",
                item.workflow_name, item.branch, item.run_id
            )
        });
    let event = CiFailureEvent {
        repo_path: item.repo_path,
        run_id: item.run_id,
        workflow_name: item.workflow_name,
        check_name: item.check_name,
        branch: item.branch,
        head_sha: item.head_sha,
        conclusion: item.conclusion,
        outcome: RunOutcome::Failed,
        run_url: item.run_url,
        raw_log,
        observed_at_secs: item.observed_at_secs,
    };
    match evaluate_and_persist_in_store(store, &event) {
        Ok(eval) => {
            if let PlaybookEvaluation::Trigger(ref spec) = eval {
                enqueue_remediation_lane_in_store(store, spec);
                log::info!(
                    target: "workbench",
                    "ci playbook triggered {} for {} (attempt {}, remaining {})",
                    spec.task_id,
                    spec.branch,
                    spec.attempt_number,
                    spec.remaining_retries
                );
            }
            Some(eval)
        }
        Err(err) => {
            log::warn!(
                target: "workbench",
                "ci playbook evaluation failed: {}",
                err.message()
            );
            None
        }
    }
}

/// Installs the managed CI playbook worker thread alongside `ci_watch`.
pub(crate) fn install(host: WorkbenchState) {
    if let Err(error) = crate::supervisor::spawn_service("workbench-ci-playbook", move || {
        let mut held: Option<(Store, super::store_probe::FileId)> = None;
        while host.check_open().is_ok() {
            if let Some(item) = pop_pending() {
                if let Some(store) = super::ci_watch::watcher_store(&host, &mut held) {
                    let _ = process_one_pending(store, item);
                }
            } else {
                std::thread::sleep(WORKER_POLL_PERIOD);
            }
        }
    }) {
        log::warn!(target: "workbench", "ci playbook worker did not start: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::ci_watch_playbook::{UNTRUSTED_CI_LOG_BEGIN, UNTRUSTED_CI_LOG_END};

    fn sample_event(branch: &str, sha: &str, observed_at_secs: u64, run_id: u64) -> CiFailureEvent {
        CiFailureEvent {
            repo_path: "/tmp/example-repo".to_string(),
            run_id,
            workflow_name: "CI".to_string(),
            check_name: "cargo test".to_string(),
            branch: branch.to_string(),
            head_sha: sha.to_string(),
            conclusion: "failure".to_string(),
            outcome: RunOutcome::Failed,
            run_url: "https://github.com/org/repo/actions/runs/1".to_string(),
            raw_log: "error[E0308]: mismatched types\u{202e}\x07\n".to_string(),
            observed_at_secs,
        }
    }

    #[test]
    fn playbook_retry_budget_cooldown_and_dedup_survive_store_reopen() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("workbench.sqlite");

        // First launch: triggers attempt 1 on mavi/fix-auth and frames untrusted log.
        {
            let store = Store::open(&db_path).unwrap();
            let ev1 = sample_event("mavi/fix-auth", &"a".repeat(40), 1000, 101);
            let res = evaluate_and_persist_in_store(&store, &ev1).unwrap();
            let PlaybookEvaluation::Trigger(spec) = res else {
                panic!("expected trigger, got {res:?}");
            };
            assert_eq!(spec.attempt_number, 1);
            assert_eq!(spec.remaining_retries, 2);
            assert!(spec.prompt.contains(UNTRUSTED_CI_LOG_BEGIN));
            assert!(spec.prompt.contains(UNTRUSTED_CI_LOG_END));
            assert!(!spec.prompt.contains('\u{202e}'));
            assert!(!spec.prompt.contains('\x07'));
        }

        // Reopen store (simulated desktop app restart):
        // 1) Duplicate head_sha is skipped.
        // 2) Different head_sha within cooldown is skipped.
        // 3) After cooldown, attempts 2 & 3 succeed, then attempt 4 is exhausted.
        {
            let store = Store::open(&db_path).unwrap();
            let dup = sample_event("mavi/fix-auth", &"a".repeat(40), 1500, 102);
            assert!(matches!(
                evaluate_and_persist_in_store(&store, &dup).unwrap(),
                PlaybookEvaluation::Skip(PlaybookSkipReason::DuplicateHeadSha { .. })
            ));

            let cool = sample_event("mavi/fix-auth", &"b".repeat(40), 1100, 103);
            assert!(matches!(
                evaluate_and_persist_in_store(&store, &cool).unwrap(),
                PlaybookEvaluation::Skip(PlaybookSkipReason::CooldownActive { .. })
            ));

            let ev2 = sample_event("mavi/fix-auth", &"b".repeat(40), 1400, 104);
            assert!(matches!(
                evaluate_and_persist_in_store(&store, &ev2).unwrap(),
                PlaybookEvaluation::Trigger(_)
            ));

            let ev3 = sample_event("mavi/fix-auth", &"c".repeat(40), 1800, 105);
            assert!(matches!(
                evaluate_and_persist_in_store(&store, &ev3).unwrap(),
                PlaybookEvaluation::Trigger(_)
            ));

            let ev4 = sample_event("mavi/fix-auth", &"d".repeat(40), 2200, 106);
            assert!(matches!(
                evaluate_and_persist_in_store(&store, &ev4).unwrap(),
                PlaybookEvaluation::Skip(PlaybookSkipReason::RetryBudgetExhausted {
                    attempts: 3,
                    max_retries: 3
                })
            ));
        }
    }
}
