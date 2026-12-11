//! Host coordinator for desktop Routines requests over `cmd_workbench_request`.
//!
//! Shares the exact same `RoutinesStore`, `service` manager, `scheduler`, and
//! `resolve_trusted_repo` trust gate as the headless `waylode daemon`, so the
//! desktop Work surface and background daemon operate on one SQLite profile
//! without lock errors or diverging validation rules.

use super::{WorkbenchError, WorkbenchState};
use crate::daemon::protocol::{
    RoutinesDeleteParams, RoutinesListParams, RoutinesListResult, RoutinesPutParams,
    RoutinesRunNowParams, RoutinesStatusParams, RoutinesStatusResult,
};
use crate::daemon::resolve_trusted_repo;
use crate::daemon::routines_store::{now_unix_secs, RoutineUpsert, RoutinesStore};
use crate::daemon::scheduler::execute_routine_now;
use crate::daemon::service::{
    inspect_service_status, install_service, start_service, stop_service,
};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::path::PathBuf;

fn profile_dir(state: &WorkbenchState) -> Result<PathBuf, WorkbenchError> {
    let db = state.profile_path()?;
    db.parent()
        .map(PathBuf::from)
        .ok_or_else(|| WorkbenchError::new("store_error", "Invalid profile directory."))
}

fn parse_input<T: DeserializeOwned>(raw: &str) -> Result<T, WorkbenchError> {
    serde_json::from_str(raw).map_err(|e| WorkbenchError::new("invalid_input", e.to_string()))
}

fn map_rpc_error(err: crate::daemon::RpcError) -> WorkbenchError {
    WorkbenchError::new(&err.kind, err.message)
}

pub(super) fn dispatch(
    state: &WorkbenchState,
    method: &str,
    input: &str,
) -> Result<Value, WorkbenchError> {
    let dir = profile_dir(state)?;
    match method {
        "routines.list" => {
            let req: RoutinesListParams = if input.trim().is_empty() || input.trim() == "{}" {
                RoutinesListParams::default()
            } else {
                parse_input(input)?
            };
            let repo_filter = match req.repo_path.as_deref() {
                Some(raw) => {
                    let canon = resolve_trusted_repo(Some(raw), None).map_err(map_rpc_error)?;
                    Some(canon.to_string_lossy().into_owned())
                }
                None => None,
            };
            let store = RoutinesStore::open_in_profile(&dir)
                .map_err(|e| WorkbenchError::new("store_error", e))?;
            let routines = store
                .list_routines(repo_filter.as_deref())
                .map_err(|e| WorkbenchError::new("store_error", e))?;
            let runs = if req.include_runs {
                store
                    .list_runs(repo_filter.as_deref(), req.run_limit)
                    .map_err(|e| WorkbenchError::new("store_error", e))?
            } else {
                Vec::new()
            };
            let result = RoutinesListResult {
                repo_path: repo_filter.unwrap_or_default(),
                routines,
                runs,
            };
            serde_json::to_value(result)
                .map_err(|e| WorkbenchError::new("store_error", e.to_string()))
        }
        "routines.put" => {
            let req: RoutinesPutParams = parse_input(input)?;
            let canon =
                resolve_trusted_repo(req.repo_path.as_deref(), None).map_err(map_rpc_error)?;
            let repo_str = canon.to_string_lossy().into_owned();
            let store = RoutinesStore::open_in_profile(&dir)
                .map_err(|e| WorkbenchError::new("store_error", e))?;
            let saved = store
                .put_routine(
                    &RoutineUpsert {
                        id: req.id,
                        name: req.name,
                        repo_path: repo_str,
                        schedule_kind: req.schedule_kind,
                        cron_expr: req.cron_expr,
                        github_filter: req.github_filter,
                        prompt: req.prompt,
                        provider: req.provider,
                        worktree: req.worktree,
                        enabled: req.enabled,
                    },
                    now_unix_secs(),
                )
                .map_err(|e| WorkbenchError::new("invalid_input", e))?;
            serde_json::to_value(saved)
                .map_err(|e| WorkbenchError::new("store_error", e.to_string()))
        }
        "routines.delete" => {
            let req: RoutinesDeleteParams = parse_input(input)?;
            let store = RoutinesStore::open_in_profile(&dir)
                .map_err(|e| WorkbenchError::new("store_error", e))?;
            let Some(existing) = store
                .get_routine(&req.id)
                .map_err(|e| WorkbenchError::new("store_error", e))?
            else {
                return Ok(json!({ "ok": true, "deleted": false, "id": req.id }));
            };
            let _ = resolve_trusted_repo(Some(&existing.repo_path), None).map_err(map_rpc_error)?;
            let deleted = store
                .delete_routine(&req.id)
                .map_err(|e| WorkbenchError::new("store_error", e))?;
            Ok(json!({ "ok": true, "deleted": deleted, "id": req.id }))
        }
        "routines.run_now" => {
            let req: RoutinesRunNowParams = parse_input(input)?;
            let store = RoutinesStore::open_in_profile(&dir)
                .map_err(|e| WorkbenchError::new("store_error", e))?;
            let routine = store
                .get_routine(&req.id)
                .map_err(|e| WorkbenchError::new("store_error", e))?
                .ok_or_else(|| {
                    WorkbenchError::new("not_found", format!("Routine '{}' not found.", req.id))
                })?;
            let _ = resolve_trusted_repo(Some(&routine.repo_path), None).map_err(map_rpc_error)?;
            let run = execute_routine_now(&dir, &routine, None, "manual")
                .map_err(|e| WorkbenchError::new("worker_error", e))?;
            serde_json::to_value(run).map_err(|e| WorkbenchError::new("store_error", e.to_string()))
        }
        "routines.status" => {
            let req: RoutinesStatusParams = if input.trim().is_empty() || input.trim() == "{}" {
                RoutinesStatusParams::default()
            } else {
                parse_input(input)?
            };
            let repo_filter = match req.repo_path.as_deref() {
                Some(raw) => {
                    let canon = resolve_trusted_repo(Some(raw), None).map_err(map_rpc_error)?;
                    Some(canon.to_string_lossy().into_owned())
                }
                None => None,
            };
            let store = RoutinesStore::open_in_profile(&dir)
                .map_err(|e| WorkbenchError::new("store_error", e))?;
            let routines = store
                .list_routines(repo_filter.as_deref())
                .map_err(|e| WorkbenchError::new("store_error", e))?;
            let enabled_count = routines.iter().filter(|r| r.enabled).count();
            let next_wake_at = routines
                .iter()
                .filter(|r| r.enabled)
                .filter_map(|r| r.next_run_at)
                .min();
            let active_runs = store
                .active_run_count()
                .map_err(|e| WorkbenchError::new("store_error", e))?;
            let recent_runs = store
                .list_runs(repo_filter.as_deref(), req.run_limit.or(Some(25)))
                .map_err(|e| WorkbenchError::new("store_error", e))?;
            let service = inspect_service_status(&dir);
            let result = RoutinesStatusResult {
                repo_path: repo_filter.unwrap_or_default(),
                service,
                routine_count: routines.len(),
                enabled_count,
                active_runs,
                next_wake_at,
                recent_runs,
            };
            serde_json::to_value(result)
                .map_err(|e| WorkbenchError::new("store_error", e.to_string()))
        }
        "routines.service.install" => {
            let service =
                install_service(&dir).map_err(|e| WorkbenchError::new("worker_error", e))?;
            Ok(json!({ "ok": true, "service": service }))
        }
        "routines.service.start" => {
            let service =
                start_service(&dir).map_err(|e| WorkbenchError::new("worker_error", e))?;
            Ok(json!({ "ok": true, "service": service }))
        }
        "routines.service.stop" => {
            let service = stop_service(&dir).map_err(|e| WorkbenchError::new("worker_error", e))?;
            Ok(json!({ "ok": true, "service": service }))
        }
        _ => Err(WorkbenchError::new(
            "invalid_input",
            format!("Unsupported routines method '{method}'."),
        )),
    }
}
