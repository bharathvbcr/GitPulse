//! Saved routine templates and headless managed execution.
//!
//! Routine templates live in the workbench profile's `dc-store` SQLite
//! database (`work_routines` and `work_routine_runs` tables) without adding
//! any background timer thread to the desktop app. Execution can be triggered
//! on demand from the Task Board or headlessly via `waylode routine run <id>`
//! from GitHub Actions or local `cron` / `launchd`.
//!
//! Security invariants:
//! - Fail closed on untrusted repositories (`repository_trust::require`)
//!   before creating any task, worktree, or attempt.
//! - Never execute arbitrary shell commands; only saved routine templates
//!   with supported managed providers (`claude`, `codex`, `agy`) may run.
//! - Always isolate execution in a linked worktree on a `gitpulse/` attempt
//!   branch so `ci_watch.rs` tracks CI outcomes and delivers notices to
//!   `AttentionInbox.svelte`.

use super::{
    intake, managed_run, query, terminal_command, terminal_launch, WorkbenchError, WorkbenchState,
};
use dc_store::Store;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_ROUTINE_ID_BYTES: usize = 64;
const MAX_ROUTINE_NAME_BYTES: usize = 120;
const MAX_ROUTINE_PROMPT_BYTES: usize = 32 * 1024;
const MAX_ROUTINE_MODEL_BYTES: usize = 128;
const MAX_ROUTINE_BRANCH_BYTES: usize = 128;
const MAX_ROUTINE_REPO_BYTES: usize = 4096;
const MAX_ROUTINE_INPUT_BYTES: usize = 64 * 1024;
const DEFAULT_CLI_TIMEOUT_SECS: u64 = 1800;
const POLL_INTERVAL: Duration = Duration::from_millis(500);

static SEQ: AtomicU64 = AtomicU64::new(1);

const ROUTINES_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS work_routines (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    prompt TEXT NOT NULL,
    repository TEXT NOT NULL,
    provider TEXT NOT NULL,
    model TEXT,
    branch_target TEXT,
    revision INTEGER NOT NULL DEFAULT 1 CHECK(revision > 0),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS work_routine_runs (
    id TEXT PRIMARY KEY,
    routine_id TEXT NOT NULL REFERENCES work_routines(id) ON DELETE CASCADE,
    task_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    branch TEXT,
    status TEXT NOT NULL,
    exit_code INTEGER,
    error TEXT,
    started_at INTEGER NOT NULL,
    finished_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_work_routine_runs_routine
    ON work_routine_runs(routine_id, started_at DESC);
";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutineRunRecord {
    pub id: String,
    pub routine_id: String,
    pub task_id: String,
    pub run_id: String,
    pub branch: Option<String>,
    pub status: String,
    pub exit_code: Option<i64>,
    pub error: Option<String>,
    pub started_at: i64,
    pub finished_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutineTemplate {
    pub id: String,
    pub name: String,
    pub prompt: String,
    pub repository: String,
    pub provider: String,
    pub model: Option<String>,
    pub branch_target: Option<String>,
    pub revision: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_run: Option<RoutineRunRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutineExecutionResult {
    pub routine_id: String,
    pub routine_run_id: String,
    pub task_id: String,
    pub run_id: String,
    pub branch: Option<String>,
    pub worktree_path: Option<String>,
    pub state: String,
    pub exit_code: Option<i64>,
    pub error: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdInput {
    id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListInput {
    #[serde(default)]
    repository: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PutInput {
    id: String,
    name: String,
    prompt: String,
    repository: String,
    provider: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    branch_target: Option<String>,
    #[serde(default)]
    expected_revision: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunInput {
    id: String,
    #[serde(default)]
    wait: bool,
    #[serde(default)]
    timeout_secs: Option<u64>,
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn next_id(prefix: &str) -> String {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{ts:x}-{seq}")
}

pub(crate) fn is_valid_routine_id(id: &str) -> bool {
    super::is_record_id_within(id, MAX_ROUTINE_ID_BYTES)
}

/// Validates an optional Git branch target name (no flag injection, no path
/// traversal, no control characters or ref-breaking metacharacters).
pub(crate) fn is_valid_branch_target(branch: &str) -> bool {
    if branch.is_empty() || branch.len() > MAX_ROUTINE_BRANCH_BYTES {
        return false;
    }
    if branch.starts_with('-')
        || branch.starts_with('/')
        || branch.starts_with('.')
        || branch.ends_with('/')
        || branch.ends_with('.')
        || branch.ends_with(".lock")
        || branch.contains("..")
        || branch.contains("@{")
        || branch.contains("//")
    {
        return false;
    }
    branch.bytes().all(|b| {
        b > 0x20 && b < 0x7f && !matches!(b, b'~' | b'^' | b':' | b'?' | b'*' | b'[' | b'\\')
    })
}

fn is_valid_model_id(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= MAX_ROUTINE_MODEL_BYTES
        && model.bytes().all(|b| b > 0x20 && b < 0x7f)
}

fn is_valid_repo_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= MAX_ROUTINE_REPO_BYTES
        && Path::new(path).is_absolute()
        && !path.chars().any(char::is_control)
}

fn ensure_schema(store: &Store) -> Result<(), WorkbenchError> {
    store
        .connection()
        .execute_batch(ROUTINES_SCHEMA_SQL)
        .map_err(|e| {
            WorkbenchError::new(
                "store_error",
                format!("Failed to initialize routine storage: {e}"),
            )
        })
}

fn latest_run_for(
    store: &Store,
    routine_id: &str,
) -> Result<Option<RoutineRunRecord>, WorkbenchError> {
    store
        .connection()
        .query_row(
            "SELECT id, routine_id, task_id, run_id, branch, status, exit_code, error, started_at, finished_at
             FROM work_routine_runs
             WHERE routine_id = ?1
             ORDER BY started_at DESC, rowid DESC
             LIMIT 1",
            params![routine_id],
            |row| {
                Ok(RoutineRunRecord {
                    id: row.get(0)?,
                    routine_id: row.get(1)?,
                    task_id: row.get(2)?,
                    run_id: row.get(3)?,
                    branch: row.get(4)?,
                    status: row.get(5)?,
                    exit_code: row.get(6)?,
                    error: row.get(7)?,
                    started_at: row.get(8)?,
                    finished_at: row.get(9)?,
                })
            },
        )
        .optional()
        .map_err(|e| WorkbenchError::new("store_error", e.to_string()))
}

fn load_routine_from_store(
    store: &Store,
    id: &str,
) -> Result<Option<RoutineTemplate>, WorkbenchError> {
    ensure_schema(store)?;
    let row = store
        .connection()
        .query_row(
            "SELECT id, name, prompt, repository, provider, model, branch_target, revision, created_at, updated_at
             FROM work_routines
             WHERE id = ?1",
            params![id],
            |r| {
                Ok(RoutineTemplate {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    prompt: r.get(2)?,
                    repository: r.get(3)?,
                    provider: r.get(4)?,
                    model: r.get(5)?,
                    branch_target: r.get(6)?,
                    revision: r.get(7)?,
                    created_at: r.get(8)?,
                    updated_at: r.get(9)?,
                    last_run: None,
                })
            },
        )
        .optional()
        .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
    match row {
        Some(mut routine) => {
            routine.last_run = latest_run_for(store, &routine.id)?;
            Ok(Some(routine))
        }
        None => Ok(None),
    }
}

pub fn list_routines(
    state: &WorkbenchState,
    repository_filter: Option<&str>,
) -> Result<Vec<RoutineTemplate>, WorkbenchError> {
    state.with_store(|store| {
        ensure_schema(store)?;
        let mut stmt = store
            .connection()
            .prepare(
                "SELECT id, name, prompt, repository, provider, model, branch_target, revision, created_at, updated_at
                 FROM work_routines
                 ORDER BY updated_at DESC, id ASC",
            )
            .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(RoutineTemplate {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    prompt: r.get(2)?,
                    repository: r.get(3)?,
                    provider: r.get(4)?,
                    model: r.get(5)?,
                    branch_target: r.get(6)?,
                    revision: r.get(7)?,
                    created_at: r.get(8)?,
                    updated_at: r.get(9)?,
                    last_run: None,
                })
            })
            .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
        let mut items = Vec::new();
        for row in rows {
            let mut routine = row.map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
            if let Some(repo) = repository_filter {
                if routine.repository != repo {
                    continue;
                }
            }
            routine.last_run = latest_run_for(store, &routine.id)?;
            items.push(routine);
        }
        Ok(items)
    })
}

pub fn get_routine(state: &WorkbenchState, id: &str) -> Result<RoutineTemplate, WorkbenchError> {
    if !is_valid_routine_id(id) {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Routine id must be 1..64 ASCII letters, digits, '_' or '-'.",
        ));
    }
    state.with_store(|store| {
        load_routine_from_store(store, id)?.ok_or_else(|| {
            WorkbenchError::new("not_found", format!("Routine `{id}` was not found."))
        })
    })
}

pub(super) fn list(state: &WorkbenchState, input: &str) -> Result<Value, WorkbenchError> {
    if input.len() > 4096 {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Routine list input exceeds limit.",
        ));
    }
    let parsed: ListInput = if input.trim().is_empty() {
        ListInput { repository: None }
    } else {
        serde_json::from_str(input)
            .map_err(|e| WorkbenchError::new("invalid_input", e.to_string()))?
    };
    let items = list_routines(state, parsed.repository.as_deref())?;
    Ok(json!({ "ok": true, "items": items }))
}

pub(super) fn get(state: &WorkbenchState, input: &str) -> Result<Value, WorkbenchError> {
    if input.len() > 1024 {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Routine get input exceeds limit.",
        ));
    }
    let parsed: IdInput = serde_json::from_str(input)
        .map_err(|e| WorkbenchError::new("invalid_input", e.to_string()))?;
    let item = get_routine(state, &parsed.id)?;
    Ok(json!({ "ok": true, "item": item }))
}

pub(super) fn put(state: &WorkbenchState, input: &str) -> Result<Value, WorkbenchError> {
    if input.len() > MAX_ROUTINE_INPUT_BYTES {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Routine template exceeds 64 KiB.",
        ));
    }
    let parsed: PutInput = serde_json::from_str(input)
        .map_err(|e| WorkbenchError::new("invalid_input", e.to_string()))?;
    if !is_valid_routine_id(&parsed.id) {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Routine id must be 1..64 ASCII letters, digits, '_' or '-'.",
        ));
    }
    let name = parsed.name.trim();
    if name.is_empty() || name.len() > MAX_ROUTINE_NAME_BYTES {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Routine name must be 1..120 characters.",
        ));
    }
    let prompt = parsed.prompt.trim();
    if prompt.is_empty() || prompt.len() > MAX_ROUTINE_PROMPT_BYTES {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Routine prompt must be 1..32768 bytes.",
        ));
    }
    let repository = parsed.repository.trim();
    if !is_valid_repo_path(repository) {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Routine repository must be an absolute path without control characters.",
        ));
    }
    let provider = parsed.provider.trim();
    if !terminal_command::is_managed_provider(provider) {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Routine provider must be a supported managed provider (claude, codex, or agy).",
        ));
    }
    let model = parsed
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(ref m) = model {
        if !is_valid_model_id(m) {
            return Err(WorkbenchError::new(
                "invalid_input",
                "Routine model must be printable ASCII without whitespace (max 128 bytes).",
            ));
        }
    }
    let branch_target = parsed
        .branch_target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(ref b) = branch_target {
        if !is_valid_branch_target(b) {
            return Err(WorkbenchError::new(
                "invalid_input",
                "Routine branch_target must be a valid Git branch name without leading '-' or '..'.",
            ));
        }
    }

    let saved = state.with_store(|store| {
        ensure_schema(store)?;
        let now = now_secs();
        let existing = load_routine_from_store(store, &parsed.id)?;
        match existing {
            Some(prev) => {
                if let Some(expected) = parsed.expected_revision {
                    if expected != prev.revision {
                        return Err(WorkbenchError::new(
                            "revision_conflict",
                            format!(
                                "Routine `{}` is at revision {}, expected {expected}.",
                                parsed.id, prev.revision
                            ),
                        ));
                    }
                }
                let next_rev = prev.revision + 1;
                store
                    .connection()
                    .execute(
                        "UPDATE work_routines
                         SET name = ?2, prompt = ?3, repository = ?4, provider = ?5,
                             model = ?6, branch_target = ?7, revision = ?8, updated_at = ?9
                         WHERE id = ?1",
                        params![
                            parsed.id,
                            name,
                            prompt,
                            repository,
                            provider,
                            model,
                            branch_target,
                            next_rev,
                            now
                        ],
                    )
                    .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
            }
            None => {
                if let Some(expected) = parsed.expected_revision {
                    if expected != 0 {
                        return Err(WorkbenchError::new(
                            "revision_conflict",
                            format!(
                                "Routine `{}` does not exist, expected revision {expected}.",
                                parsed.id
                            ),
                        ));
                    }
                }
                store
                    .connection()
                    .execute(
                        "INSERT INTO work_routines
                         (id, name, prompt, repository, provider, model, branch_target, revision, created_at, updated_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, ?8)",
                        params![
                            parsed.id,
                            name,
                            prompt,
                            repository,
                            provider,
                            model,
                            branch_target,
                            now
                        ],
                    )
                    .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
            }
        }
        load_routine_from_store(store, &parsed.id)?
            .ok_or_else(|| WorkbenchError::new("store_error", "Saved routine could not be read back."))
    })?;
    Ok(json!({ "ok": true, "item": saved }))
}

pub(super) fn delete(state: &WorkbenchState, input: &str) -> Result<Value, WorkbenchError> {
    if input.len() > 1024 {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Routine delete input exceeds limit.",
        ));
    }
    let parsed: IdInput = serde_json::from_str(input)
        .map_err(|e| WorkbenchError::new("invalid_input", e.to_string()))?;
    if !is_valid_routine_id(&parsed.id) {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Routine id must be 1..64 ASCII letters, digits, '_' or '-'.",
        ));
    }
    let deleted = state.with_store(|store| {
        ensure_schema(store)?;
        let _ = store.connection().execute(
            "DELETE FROM work_routine_runs WHERE routine_id = ?1",
            params![parsed.id],
        );
        let count = store
            .connection()
            .execute(
                "DELETE FROM work_routines WHERE id = ?1",
                params![parsed.id],
            )
            .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
        Ok(count > 0)
    })?;
    if !deleted {
        return Err(WorkbenchError::new(
            "not_found",
            format!("Routine `{}` was not found.", parsed.id),
        ));
    }
    Ok(json!({ "ok": true, "id": parsed.id }))
}

fn record_routine_run_start(
    state: &WorkbenchState,
    record: &RoutineRunRecord,
) -> Result<(), WorkbenchError> {
    state.with_store(|store| {
        ensure_schema(store)?;
        store
            .connection()
            .execute(
                "INSERT INTO work_routine_runs
                 (id, routine_id, task_id, run_id, branch, status, exit_code, error, started_at, finished_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    record.id,
                    record.routine_id,
                    record.task_id,
                    record.run_id,
                    record.branch,
                    record.status,
                    record.exit_code,
                    record.error,
                    record.started_at,
                    record.finished_at
                ],
            )
            .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
        Ok(())
    })
}

fn update_routine_run_outcome(
    state: &WorkbenchState,
    routine_run_id: &str,
    status: &str,
    exit_code: Option<i64>,
    error: Option<&str>,
    finished_at: Option<i64>,
) -> Result<(), WorkbenchError> {
    state.with_store(|store| {
        ensure_schema(store)?;
        store
            .connection()
            .execute(
                "UPDATE work_routine_runs
                 SET status = ?2, exit_code = ?3, error = ?4, finished_at = ?5
                 WHERE id = ?1",
                params![routine_run_id, status, exit_code, error, finished_at],
            )
            .map_err(|e| WorkbenchError::new("store_error", e.to_string()))?;
        Ok(())
    })
}

/// Prepares a tracked task and isolated `gitpulse/` worktree attempt for a
/// saved routine after enforcing repository trust.
fn prepare_routine_attempt(
    state: &WorkbenchState,
    routine: &RoutineTemplate,
) -> Result<(String, String, Value), WorkbenchError> {
    // 1. Fail closed on untrusted repositories BEFORE creating any task,
    //    worktree, or attempt record.
    crate::repository_trust::require(Path::new(&routine.repository))
        .map_err(|e| WorkbenchError::new("repository_untrusted", e.into_message()))?;

    // 2. Resolve and register the repository in dc-store.
    let local = intake::resolve(&routine.repository)?;
    if local.is_bare {
        return Err(WorkbenchError::new(
            "repository_unavailable",
            "Routine runs require a working checkout; bare repositories are unsupported.",
        ));
    }
    let reg_id = next_id("repo");
    let reg_req = next_id("req");
    let registered =
        state.with_store(|store| intake::register(store, &local, &reg_id, &reg_req))?;
    let repo_id = registered["repository"]["id"]
        .as_str()
        .ok_or_else(|| WorkbenchError::new("store_error", "Registered repository has no id."))?
        .to_owned();
    let repo_revision = registered["repository"]["revision"]
        .as_u64()
        .ok_or_else(|| {
            WorkbenchError::new("store_error", "Registered repository has no revision.")
        })?;

    // 3. Create a tracked workbench task for this routine execution so the
    //    attempt appears on the Task Board and CI notices link back to it.
    let task_id = next_id("rtask");
    let task_req = next_id("req");
    let title = format!("[Routine] {}", routine.name);
    let task_input = json!({
        "id": task_id,
        "request_id": task_req,
        "expected_revision": 0,
        "title": title,
        "description": routine.prompt,
        "status": "in_progress",
        "labels": ["routine", format!("routine:{}", routine.id)],
        "repository_ids": [repo_id],
        "primary_repository_id": repo_id,
    });
    let created_task =
        state.with_store(|store| query(store, "items.put", &task_input.to_string()))?;
    let task_revision = created_task["item"]["revision"].as_u64().ok_or_else(|| {
        WorkbenchError::new("store_error", "Created routine task has no revision.")
    })?;

    // 4. Prepare a managed attempt in an isolated worktree. `agent_worktree`
    //    tags the branch with `gitpulse/<slug>-<short_id>` so `ci_watch.rs`
    //    automatically tracks CI outcomes and delivers Attention Inbox notices.
    let run_id = next_id("rrun");
    let run_req = next_id("req");
    let mut prep = json!({
        "id": run_id,
        "request_id": run_req,
        "task_id": task_id,
        "source_revision": task_revision,
        "repository_id": repo_id,
        "repository_revision": repo_revision,
        "provider": routine.provider,
        "permission_mode": "edit",
        "acknowledge_bypass": false,
        "repo_path": local.path,
        "worktree": true,
    });
    if let Some(ref model) = routine.model {
        prep["model_choice"] = json!({ "model": model });
    }
    if let Some(ref branch_target) = routine.branch_target {
        prep["branch_target"] = json!(branch_target);
    }
    let prepared = terminal_launch::prepare_managed(state, &prep.to_string())?;
    Ok((task_id, run_id, prepared))
}

/// Executes a saved routine by ID.
///
/// When `wait` is `true` (used by `waylode routine run <id>`), polls the
/// managed run in `dc-store` until it reaches a terminal state or `timeout`.
/// When `wait` is `false` (used by the Task Board popover), launches the
/// managed session and returns immediately with its tracking identifiers.
pub fn execute_routine(
    state: &WorkbenchState,
    routine_id: &str,
    wait: bool,
    timeout_secs: Option<u64>,
) -> Result<RoutineExecutionResult, WorkbenchError> {
    let routine = get_routine(state, routine_id)?;
    let (task_id, run_id, prepared) = prepare_routine_attempt(state, &routine)?;

    let head_ref = prepared["item"]["head_ref"].as_str().map(str::to_owned);
    let branch = head_ref
        .as_deref()
        .and_then(|r| r.strip_prefix("refs/heads/"))
        .map(str::to_owned);
    let worktree_path = prepared["item"]["cwd"].as_str().map(str::to_owned);

    let routine_run_id = next_id("rhist");
    let started_at = now_secs();
    record_routine_run_start(
        state,
        &RoutineRunRecord {
            id: routine_run_id.clone(),
            routine_id: routine.id.clone(),
            task_id: task_id.clone(),
            run_id: run_id.clone(),
            branch: branch.clone(),
            status: "starting".to_owned(),
            exit_code: None,
            error: None,
            started_at,
            finished_at: None,
        },
    )?;

    let launch_input = json!({ "id": run_id }).to_string();
    let launched = match managed_run::launch(state, &launch_input) {
        Ok(row) => row,
        Err(err) => {
            let _ = update_routine_run_outcome(
                state,
                &routine_run_id,
                "failed",
                Some(1),
                Some(&err.message),
                Some(now_secs()),
            );
            return Err(err);
        }
    };

    if !wait {
        let current_state = launched["item"]["state"]
            .as_str()
            .unwrap_or("running")
            .to_owned();
        let _ =
            update_routine_run_outcome(state, &routine_run_id, &current_state, None, None, None);
        return Ok(RoutineExecutionResult {
            routine_id: routine.id,
            routine_run_id,
            task_id,
            run_id,
            branch,
            worktree_path,
            state: current_state,
            exit_code: None,
            error: None,
        });
    }

    let timeout = Duration::from_secs(timeout_secs.unwrap_or(DEFAULT_CLI_TIMEOUT_SECS).max(1));
    let deadline = Instant::now() + timeout;
    loop {
        let row = state
            .with_store(|store| query(store, "runs.get", &json!({ "id": run_id }).to_string()))?;
        let run_state = row["item"]["state"].as_str().unwrap_or("unresolved");
        if !matches!(run_state, "prepared" | "starting" | "running") {
            let exit_code = row["item"]["exit_code"].as_i64().or_else(|| {
                if run_state == "exited" {
                    Some(0)
                } else {
                    Some(1)
                }
            });
            let reason = row["item"]["reason"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let _ = update_routine_run_outcome(
                state,
                &routine_run_id,
                run_state,
                exit_code,
                reason.as_deref(),
                Some(now_secs()),
            );
            return Ok(RoutineExecutionResult {
                routine_id: routine.id,
                routine_run_id,
                task_id,
                run_id,
                branch,
                worktree_path,
                state: run_state.to_owned(),
                exit_code,
                error: reason,
            });
        }
        if Instant::now() >= deadline {
            let msg = format!(
                "Routine timed out after {}s while waiting for run `{run_id}`.",
                timeout.as_secs()
            );
            let _ = update_routine_run_outcome(
                state,
                &routine_run_id,
                "timed_out",
                Some(1),
                Some(&msg),
                Some(now_secs()),
            );
            return Ok(RoutineExecutionResult {
                routine_id: routine.id,
                routine_run_id,
                task_id,
                run_id,
                branch,
                worktree_path,
                state: "timed_out".to_owned(),
                exit_code: Some(1),
                error: Some(msg),
            });
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

pub(super) fn run_request(state: &WorkbenchState, input: &str) -> Result<Value, WorkbenchError> {
    if input.len() > 2048 {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Routine run input exceeds limit.",
        ));
    }
    let parsed: RunInput = serde_json::from_str(input)
        .map_err(|e| WorkbenchError::new("invalid_input", e.to_string()))?;
    let outcome = execute_routine(state, &parsed.id, parsed.wait, parsed.timeout_secs)?;
    Ok(json!({ "ok": true, "result": outcome }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn init_git_repo(dir: &Path) {
        for args in [
            &["init", "-b", "main"][..],
            &["config", "user.name", "Waylode Test"],
            &["config", "user.email", "test@waylode.dev"],
        ] {
            let out = Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .expect("run git");
            assert!(out.status.success(), "git {:?} failed: {:?}", args, out);
        }
        std::fs::write(dir.join("README.md"), "hello\n").expect("write readme");
        for args in [&["add", "."][..], &["commit", "-m", "init"]] {
            let out = Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .expect("run git");
            assert!(out.status.success(), "git {:?} failed: {:?}", args, out);
        }
    }

    #[test]
    fn crud_round_trip_and_validation() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let state = WorkbenchState::for_profile(&tmp.path().join("workbench.sqlite"));

        let created = state
            .board_request(
                "routines.put",
                &json!({
                    "id": "nightly-audit",
                    "name": "Nightly Security Audit",
                    "prompt": "Audit recent commits for regressions.",
                    "repository": "/tmp/example-repo",
                    "provider": "claude",
                    "model": "claude-sonnet-4-6",
                    "branch_target": "main"
                })
                .to_string(),
            )
            .expect("create routine");
        assert_eq!(created["item"]["id"], "nightly-audit");
        assert_eq!(created["item"]["revision"], 1);
        assert_eq!(created["item"]["branch_target"], "main");

        let listed = state
            .board_request("routines.list", "{}")
            .expect("list routines");
        assert_eq!(listed["items"].as_array().unwrap().len(), 1);

        let updated = state
            .board_request(
                "routines.put",
                &json!({
                    "id": "nightly-audit",
                    "name": "Nightly Audit v2",
                    "prompt": "Check tests and lint.",
                    "repository": "/tmp/example-repo",
                    "provider": "codex",
                    "expected_revision": 1
                })
                .to_string(),
            )
            .expect("update routine");
        assert_eq!(updated["item"]["revision"], 2);
        assert_eq!(updated["item"]["provider"], "codex");

        // Stale revision is rejected.
        let conflict = state
            .board_request(
                "routines.put",
                &json!({
                    "id": "nightly-audit",
                    "name": "Stale",
                    "prompt": "Stale",
                    "repository": "/tmp/example-repo",
                    "provider": "codex",
                    "expected_revision": 1
                })
                .to_string(),
            )
            .unwrap_err();
        assert_eq!(conflict.code, "revision_conflict");

        // Unsupported provider and unsafe branch target are rejected.
        let bad_provider = state
            .board_request(
                "routines.put",
                &json!({
                    "id": "bad",
                    "name": "Bad",
                    "prompt": "Run",
                    "repository": "/tmp/example-repo",
                    "provider": "bash"
                })
                .to_string(),
            )
            .unwrap_err();
        assert_eq!(bad_provider.code, "invalid_input");

        let bad_branch = state
            .board_request(
                "routines.put",
                &json!({
                    "id": "bad2",
                    "name": "Bad",
                    "prompt": "Run",
                    "repository": "/tmp/example-repo",
                    "provider": "claude",
                    "branch_target": "--upload-pack=evil"
                })
                .to_string(),
            )
            .unwrap_err();
        assert_eq!(bad_branch.code, "invalid_input");

        state
            .board_request(
                "routines.delete",
                &json!({ "id": "nightly-audit" }).to_string(),
            )
            .expect("delete routine");
        let after = state
            .board_request("routines.list", "{}")
            .expect("list after delete");
        assert_eq!(after["items"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn untrusted_repository_fails_closed_and_creates_no_worktree() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo_dir = tmp.path().join("untrusted-repo");
        std::fs::create_dir_all(&repo_dir).expect("mkdir");
        init_git_repo(&repo_dir);

        let state = WorkbenchState::for_profile(&tmp.path().join("workbench.sqlite"));
        state
            .board_request(
                "routines.put",
                &json!({
                    "id": "untrusted-check",
                    "name": "Untrusted Check",
                    "prompt": "Should never run",
                    "repository": repo_dir.to_string_lossy(),
                    "provider": "claude"
                })
                .to_string(),
            )
            .expect("save routine");

        let err = execute_routine(&state, "untrusted-check", false, None).unwrap_err();
        assert_eq!(err.code, "repository_untrusted");
        assert!(
            !repo_dir.join(".gitpulse").join("worktrees").exists(),
            "no worktree directory may be created for an untrusted repository"
        );
    }

    #[test]
    fn trusted_routine_prepares_gitpulse_branch_watched_by_ci_watch() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo_dir = tmp.path().join("trusted-repo");
        std::fs::create_dir_all(&repo_dir).expect("mkdir");
        init_git_repo(&repo_dir);
        let canon = repo_dir.canonicalize().expect("canon");

        let canon_str = canon.to_string_lossy().to_string();
        let preview =
            crate::repository_trust::inspect(&canon_str).expect("inspect repo for session trust");
        crate::repository_trust::grant(&canon_str, &preview.identity, false)
            .expect("trust repo for session");

        let state = WorkbenchState::for_profile(&tmp.path().join("workbench.sqlite"));
        state
            .board_request(
                "routines.put",
                &json!({
                    "id": "nightly-ci",
                    "name": "Nightly CI",
                    "prompt": "Run tests and fix failures.",
                    "repository": canon.to_string_lossy(),
                    "provider": "claude",
                    "branch_target": "main"
                })
                .to_string(),
            )
            .expect("save routine");

        let routine = get_routine(&state, "nightly-ci").expect("get routine");
        let (task_id, run_id, prepared) =
            prepare_routine_attempt(&state, &routine).expect("prepare routine attempt");

        assert!(!task_id.is_empty());
        assert!(!run_id.is_empty());
        let head_ref = prepared["item"]["head_ref"].as_str().expect("head_ref");
        assert!(
            head_ref.starts_with("refs/heads/gitpulse/"),
            "routine attempt branch must carry gitpulse/ prefix for ci_watch, got: {head_ref}"
        );

        // Verify ci_watch::candidate_of recognizes this prepared attempt as a watched attempt branch.
        let now = now_secs();
        let candidate = super::super::ci_watch::candidate_of(&prepared["item"], now)
            .expect("ci_watch candidate");
        assert!(
            candidate.attempt,
            "ci_watch must mark routine branch as attempt"
        );
        assert_eq!(candidate.task_id, task_id);
        assert_eq!(candidate.run_id, run_id);
    }

    #[test]
    fn branch_target_validation_rejects_unsafe_refs() {
        assert!(is_valid_branch_target("main"));
        assert!(is_valid_branch_target("release/v1.2"));
        assert!(!is_valid_branch_target(""));
        assert!(!is_valid_branch_target("-flag"));
        assert!(!is_valid_branch_target("a..b"));
        assert!(!is_valid_branch_target("main@{0}"));
        assert!(!is_valid_branch_target("has space"));
        assert!(!is_valid_branch_target("foo.lock"));
    }
}
