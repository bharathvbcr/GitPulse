//! RPC method handlers, fail-closed repository validation, and host probes
//! for `waylode daemon --serve-stdio`.

use super::broker::StorageBroker;
#[cfg(unix)]
use super::protocol::LegacyPtydSummary;
use super::protocol::{
    clamp_timeout_ms, CodeintelAskEvidenceParams, CodeintelBlastParams, CodeintelBudgetParams,
    CodeintelDependenciesParams, CodeintelExploreParams, CodeintelImpactParams,
    CodeintelSearchParams, CodeintelSuspectsParams, CodeintelTargetsParams, CodeintelTraceParams,
    DaemonCapabilities, HandshakeParams, HandshakeResult, HostPressureSummary,
    LedgerQueryPageParams, PingResult, ProvenanceSearchParams, PtydAvailability,
    PtydSessionsResult, RepoParams, RpcError, RpcRequest, RpcResponse, ToolAvailability,
    WorkbenchAddTaskParams, WorkbenchBoardViewParams, WorkbenchCompleteTaskParams,
    WorkbenchDeleteTaskParams, WorkbenchGetTaskParams, WorkbenchImportTasksParams,
    WorkbenchListTasksParams, WorkbenchMergeTasksParams, WorkbenchRunTaskIdParams, WorktreesResult,
    PROTOCOL_VERSION, SUPPORTED_METHODS,
};
use super::DaemonConfig;
use crate::codeintel::{self, NameQueryOptions, WalkBounds};
use crate::engine::git_cli::validate_repo;
use crate::engine::worktree;
use crate::insights;
use crate::ipc_error::{CommandError, IpcErrorKind};
use crate::ledger::transcript_fts::{DEFAULT_FTS_LIMIT, MAX_FTS_LIMIT};
use crate::procguard::sandbox::probe_sandbox_support;
use crate::sysload::{self, OsSensor, Reading, Sensor};
use crate::workbench::{intake, WorkbenchError};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const NO_BOARD_MSG: &str = "GitPulse has no task board on this machine yet: nothing has been filed";

/// Outcome of handling a single RPC request.
pub(crate) struct DispatchOutcome {
    pub response: RpcResponse,
    pub should_exit: bool,
}

/// Dispatches a parsed [`RpcRequest`] against `config` using an ephemeral
/// [`StorageBroker`]. Prefer [`dispatch_request_with_broker`] for persistent
/// sessions so SQLite handles remain warm across requests.
#[cfg(test)]
pub(crate) fn dispatch_request(
    req: RpcRequest,
    config: &DaemonConfig,
    started: Instant,
) -> DispatchOutcome {
    let broker = StorageBroker::new();
    dispatch_request_with_broker(req, config, &broker, started)
}

/// Dispatches a parsed [`RpcRequest`] against `config` and a persistent
/// [`StorageBroker`], returning the JSON-RPC response plus whether the daemon
/// should terminate cleanly.
pub(crate) fn dispatch_request_with_broker(
    req: RpcRequest,
    config: &DaemonConfig,
    broker: &StorageBroker,
    started: Instant,
) -> DispatchOutcome {
    if let Some(proto) = req.protocol.as_deref() {
        if proto != PROTOCOL_VERSION {
            return DispatchOutcome {
                response: RpcResponse::err(req.id, RpcError::protocol_mismatch(proto)),
                should_exit: false,
            };
        }
    }

    let id = req.id.clone();
    let timeout = clamp_timeout_ms(req.timeout_ms);
    let mut should_exit = false;

    let result = match req.method.as_str() {
        "daemon.handshake" => handle_handshake(req.params, config),
        "daemon.ping" => handle_ping(started),
        "daemon.capabilities" => Ok(json!(collect_capabilities(config))),
        "daemon.shutdown" => {
            should_exit = true;
            Ok(json!({ "ok": true, "shutting_down": true }))
        }
        "workspace.insights" => handle_workspace_insights(req.params, config, timeout),
        "workspace.worktrees" => handle_workspace_worktrees(req.params, config),
        "codeintel.status" => handle_codeintel_status(req.params, config, broker),
        "codeintel.search" => handle_codeintel_search(req.params, config, broker),
        "codeintel.impact" => handle_codeintel_impact(req.params, config, broker, timeout),
        "codeintel.dependencies" => handle_codeintel_dependencies(req.params, config, broker),
        "codeintel.trace" => handle_codeintel_trace(req.params, config, broker),
        "codeintel.neighbors" => handle_codeintel_neighbors(req.params, config, broker),
        "codeintel.dead_symbols" => handle_codeintel_dead_symbols(req.params, config, broker),
        "codeintel.clones" => handle_codeintel_clones(req.params, config, broker),
        "codeintel.explore" => handle_codeintel_explore(req.params, config, broker),
        "codeintel.affected_tests" => handle_codeintel_affected_tests(req.params, config, broker),
        "codeintel.ask_evidence" => handle_codeintel_ask_evidence(req.params, config, broker),
        "codeintel.suspects" => handle_codeintel_suspects(req.params, config, broker),
        "codeintel.blast" => handle_codeintel_blast(req.params, config, broker),
        "workbench.add_task" => handle_workbench_add_task(req.params, config, broker),
        "workbench.import_tasks" => handle_workbench_import_tasks(req.params, config, broker),
        "workbench.list_tasks" => handle_workbench_list_tasks(req.params, config, broker),
        "workbench.get_task" => handle_workbench_get_task(req.params, config, broker),
        "workbench.complete_task" => handle_workbench_complete_task(req.params, config, broker),
        "workbench.delete_task" => handle_workbench_delete_task(req.params, config, broker),
        "workbench.merge_tasks" => handle_workbench_merge_tasks(req.params, config, broker),
        "workbench.board_view" => handle_workbench_board_view(req.params, config, broker),
        "workbench.run_task_id" => handle_workbench_run_task_id(req.params, config, broker),
        "ledger.query_page" => handle_ledger_query_page(req.params, config, broker),
        "provenance.search" => handle_provenance_search(req.params, config, broker),
        "broker.stats" => {
            serde_json::to_value(broker.stats()).map_err(|e| RpcError::internal(e.to_string()))
        }
        "ptyd.list_sessions" => handle_ptyd_list_sessions(config, timeout),
        other => Err(RpcError::method_not_found(other)),
    };

    let response = match result {
        Ok(value) => RpcResponse::ok(id, value),
        Err(err) => RpcResponse::err(id, err),
    };
    DispatchOutcome {
        response,
        should_exit,
    }
}

fn parse_params<T: DeserializeOwned + Default>(
    params: Value,
    allow_null: bool,
) -> Result<T, RpcError> {
    if params.is_null() && allow_null {
        return Ok(T::default());
    }
    serde_json::from_value(params)
        .map_err(|e| RpcError::invalid_params(format!("invalid RPC params: {e}")))
}

fn parse_required_params<T: DeserializeOwned>(params: Value) -> Result<T, RpcError> {
    if params.is_null() {
        return Err(RpcError::invalid_params(
            "missing required RPC params object",
        ));
    }
    serde_json::from_value(params)
        .map_err(|e| RpcError::invalid_params(format!("invalid RPC params: {e}")))
}

fn handle_handshake(params: Value, config: &DaemonConfig) -> Result<Value, RpcError> {
    let hs: HandshakeParams = parse_params(params, true)?;
    if !hs.supported_protocols.is_empty()
        && !hs.supported_protocols.iter().any(|p| p == PROTOCOL_VERSION)
    {
        let offered = hs.supported_protocols.join(", ");
        return Err(RpcError::protocol_mismatch(&offered));
    }
    let result = HandshakeResult {
        protocol: PROTOCOL_VERSION.to_string(),
        client_accepted: true,
        capabilities: collect_capabilities(config),
    };
    serde_json::to_value(result).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_ping(started: Instant) -> Result<Value, RpcError> {
    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    let reply = PingResult {
        ok: true,
        protocol: PROTOCOL_VERSION.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        uptime_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        timestamp_ms,
    };
    serde_json::to_value(reply).map_err(|e| RpcError::internal(e.to_string()))
}

/// Whether `raw` has a `..` segment, split at every separator a path of this
/// platform uses. `Path::components` alone is not enough on Windows: it does
/// not split a verbatim path (`\\?\C:\repo/../other`, what `canonicalize`
/// returns) at `/`, so the `..` behind a canonical prefix is never seen.
fn has_parent_segment(raw: &str, windows: bool) -> bool {
    raw.split(|c| c == '/' || (windows && c == '\\'))
        .any(|segment| segment == "..")
}

/// Validates and canonicalizes a repository path, strictly refusing traversal
/// segments (`..`), relative paths, control characters, and untrusted repos.
pub fn resolve_trusted_repo(
    requested_repo: Option<&str>,
    default_repo: Option<&Path>,
) -> Result<PathBuf, RpcError> {
    let candidate = match requested_repo.map(str::trim) {
        Some(raw) => {
            if raw.is_empty() {
                return Err(RpcError::path_traversal_refused(
                    "repository path must not be empty",
                ));
            }
            if raw.contains('\0') || raw.chars().any(char::is_control) {
                return Err(RpcError::path_traversal_refused(
                    "repository path contains forbidden control characters",
                ));
            }
            let p = Path::new(raw);
            if !p.is_absolute() {
                return Err(RpcError::path_traversal_refused(format!(
                    "repository path '{raw}' must be absolute"
                )));
            }
            if has_parent_segment(raw, cfg!(windows))
                || p.components().any(|c| matches!(c, Component::ParentDir))
            {
                return Err(RpcError::path_traversal_refused(format!(
                    "repository path '{raw}' contains forbidden '..' traversal component"
                )));
            }
            raw.to_string()
        }
        None => {
            let Some(default_path) = default_repo else {
                return Err(RpcError::invalid_params(
                    "missing 'repo_path' and daemon was started without '--repo'",
                ));
            };
            default_path.to_string_lossy().into_owned()
        }
    };

    validate_repo(&candidate).map_err(command_error_to_rpc)
}

fn command_error_to_rpc(err: CommandError) -> RpcError {
    let is_trust = err.kind() == IpcErrorKind::RepositoryTrustRequired;
    let msg = err.into_message();
    if is_trust || msg.contains(crate::repository_trust::REQUIRED) {
        RpcError::trust_required(msg, None)
    } else {
        RpcError::invalid_params(msg)
    }
}

fn handle_workspace_insights(
    params: Value,
    config: &DaemonConfig,
    timeout: Duration,
) -> Result<Value, RpcError> {
    let req: RepoParams = parse_params(params, true)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let started = Instant::now();

    let snapshot = match insights::serve_facets(&repo_str) {
        Ok(facets) => {
            match insights::snapshot_from_app_partial(&repo_str, started, timeout, facets) {
                Ok(snap) => snap,
                Err(_) => insights::snapshot(&repo_str),
            }
        }
        Err(_) => insights::snapshot(&repo_str),
    };

    serde_json::to_value(snapshot).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_workspace_worktrees(params: Value, config: &DaemonConfig) -> Result<Value, RpcError> {
    let req: RepoParams = parse_params(params, true)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();

    let worktrees = worktree::list_worktrees_lite(&repo_str).map_err(command_error_to_rpc)?;
    let reply = WorktreesResult {
        repo_path: repo_str,
        count: worktrees.len(),
        worktrees,
    };
    serde_json::to_value(reply).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_codeintel_status(
    params: Value,
    config: &DaemonConfig,
    broker: &StorageBroker,
) -> Result<Value, RpcError> {
    let req: RepoParams = parse_params(params, true)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let response = broker.with_devmap(|| codeintel::status(&repo_str));
    serde_json::to_value(response).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_codeintel_search(
    params: Value,
    config: &DaemonConfig,
    broker: &StorageBroker,
) -> Result<Value, RpcError> {
    let req: CodeintelSearchParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();

    let options = NameQueryOptions {
        paths: req.paths,
        languages: req.languages,
        kinds: req.kinds,
        verify_freshness: req.verify_freshness,
        neighborhood: req.neighborhood,
    };
    let response = broker
        .with_devmap(|| codeintel::search_with(&repo_str, &req.query, req.token_budget, &options));
    serde_json::to_value(response).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_codeintel_impact(
    params: Value,
    config: &DaemonConfig,
    broker: &StorageBroker,
    _timeout: Duration,
) -> Result<Value, RpcError> {
    let req: CodeintelImpactParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();

    let bounds = WalkBounds {
        max_depth: req.max_depth,
        min_confidence: req.min_confidence,
    };
    let cancel_token = format!("daemon-impact-{}", req.target);
    let cancel = codeintel::begin_cancellable_query(Some(&cancel_token));
    let response = broker.with_devmap(|| {
        codeintel::impact_at_rung(
            &repo_str,
            &req.target,
            req.token_budget,
            req.min_rung.as_deref(),
            bounds,
            Some(cancel),
        )
    });
    codeintel::finish_cancellable_query(Some(&cancel_token));
    serde_json::to_value(response).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_codeintel_dependencies(
    params: Value,
    config: &DaemonConfig,
    broker: &StorageBroker,
) -> Result<Value, RpcError> {
    let req: CodeintelDependenciesParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let bounds = WalkBounds {
        max_depth: req.max_depth,
        min_confidence: req.min_confidence,
    };
    let response = broker.with_devmap(|| {
        codeintel::dependencies_at_rung(
            &repo_str,
            &req.target,
            req.token_budget,
            req.min_rung.as_deref(),
            bounds,
            None,
        )
    });
    serde_json::to_value(response).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_codeintel_trace(
    params: Value,
    config: &DaemonConfig,
    broker: &StorageBroker,
) -> Result<Value, RpcError> {
    let req: CodeintelTraceParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let bounds = WalkBounds {
        max_depth: req.max_depth,
        min_confidence: req.min_confidence,
    };
    let response = broker.with_devmap(|| {
        codeintel::trace_between_at_rung(
            &repo_str,
            &req.from,
            &req.to,
            req.token_budget,
            req.min_rung.as_deref(),
            bounds,
            None,
        )
    });
    serde_json::to_value(response).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_codeintel_neighbors(
    params: Value,
    config: &DaemonConfig,
    broker: &StorageBroker,
) -> Result<Value, RpcError> {
    let req: CodeintelTargetsParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let bounds = WalkBounds {
        max_depth: req.max_depth,
        min_confidence: req.min_confidence,
    };
    let response = broker.with_devmap(|| {
        codeintel::neighbors_envelope(codeintel::neighbors(
            &repo_str,
            &req.targets,
            req.token_budget,
            None,
            bounds,
        ))
    });
    serde_json::to_value(response).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_codeintel_dead_symbols(
    params: Value,
    config: &DaemonConfig,
    broker: &StorageBroker,
) -> Result<Value, RpcError> {
    let req: CodeintelBudgetParams = parse_params(params, true)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let response = broker.with_devmap(|| codeintel::dead_symbols(&repo_str, req.token_budget));
    serde_json::to_value(response).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_codeintel_clones(
    params: Value,
    config: &DaemonConfig,
    broker: &StorageBroker,
) -> Result<Value, RpcError> {
    let req: CodeintelBudgetParams = parse_params(params, true)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let response = broker.with_devmap(|| codeintel::clones(&repo_str, req.token_budget));
    serde_json::to_value(response).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_codeintel_explore(
    params: Value,
    config: &DaemonConfig,
    broker: &StorageBroker,
) -> Result<Value, RpcError> {
    let req: CodeintelExploreParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let bounds = WalkBounds {
        max_depth: req.max_depth,
        min_confidence: req.min_confidence,
    };
    let options = NameQueryOptions {
        paths: req.paths,
        languages: req.languages,
        kinds: req.kinds,
        verify_freshness: false,
        neighborhood: true,
    };
    let response = broker.with_devmap(|| {
        codeintel::explore_with(
            &repo_str,
            &req.query,
            req.token_budget,
            req.limit,
            bounds,
            &options,
        )
    });
    serde_json::to_value(response).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_codeintel_affected_tests(
    params: Value,
    config: &DaemonConfig,
    broker: &StorageBroker,
) -> Result<Value, RpcError> {
    let req: CodeintelTargetsParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let bounds = WalkBounds {
        max_depth: req.max_depth,
        min_confidence: req.min_confidence,
    };
    let response = broker.with_devmap(|| {
        codeintel::affected_tests(&repo_str, &req.targets, req.token_budget, bounds)
    });
    serde_json::to_value(response).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_codeintel_ask_evidence(
    params: Value,
    config: &DaemonConfig,
    broker: &StorageBroker,
) -> Result<Value, RpcError> {
    let req: CodeintelAskEvidenceParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let response = broker.with_devmap(|| {
        codeintel::ask_evidence_with(
            &repo_str,
            &req.query,
            req.token_budget,
            req.min_confidence,
            &req.paths,
            &req.languages,
            true,
        )
    });
    serde_json::to_value(response).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_codeintel_suspects(
    params: Value,
    config: &DaemonConfig,
    broker: &StorageBroker,
) -> Result<Value, RpcError> {
    let req: CodeintelSuspectsParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let response =
        broker.with_devmap(|| codeintel::suspects(&repo_str, &req.symptom, &req.since, req.depth));
    serde_json::to_value(response).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_codeintel_blast(
    params: Value,
    config: &DaemonConfig,
    broker: &StorageBroker,
) -> Result<Value, RpcError> {
    let req: CodeintelBlastParams = parse_params(params, true)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let response = broker.with_devmap(|| {
        codeintel::blast::blast_report(
            &repo_str,
            req.since.as_deref(),
            req.at.as_deref(),
            req.depth,
        )
    });
    serde_json::to_value(response).map_err(|e| RpcError::internal(e.to_string()))
}

fn resolve_workbench_profile(config: &DaemonConfig) -> Result<PathBuf, RpcError> {
    if let Some(path) = &config.workbench_profile_path {
        return Ok(path.clone());
    }
    intake::default_profile_path().map_err(|e| RpcError::internal(e.message))
}

fn workbench_err_msg(err: WorkbenchError) -> String {
    format!("{}: {}", err.code, err.message)
}

fn handle_workbench_add_task(
    params: Value,
    config: &DaemonConfig,
    broker: &StorageBroker,
) -> Result<Value, RpcError> {
    let req: WorkbenchAddTaskParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let profile = resolve_workbench_profile(config)?;
    let key = req.key.clone();
    let task = intake::ExternalTask {
        key: req.key,
        title: req.title,
        description: req.description,
        status: req.status,
        priority: req.priority,
        severity: req.severity,
        kind: req.kind,
        owner: req.owner,
        due: req.due,
        labels: req.labels,
        acceptance_criteria: req.acceptance_criteria,
        planned_files: req.planned_files,
        repositories: req.repositories,
        logs: req.logs,
        parent: req.parent,
    };
    broker
        .with_workbench_write(&profile, true, |store| {
            let mut result = intake::add_task_guarded(
                store,
                &repo_str,
                task,
                req.overwrite,
                &req.reviewed_related,
                req.expected_revision,
            )
            .map_err(workbench_err_msg)?;
            if let Some(subtasks) = req.subtasks {
                let mut created_subtasks = Vec::new();
                let mut created_sibling_ids: Vec<String> = Vec::new();
                let parent_ref = result
                    .get("item_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&key);
                for (idx, sub_title) in subtasks.into_iter().enumerate() {
                    let sub_key = format!("{}-sub-{}", key, idx + 1);
                    let sub_task = intake::ExternalTask {
                        key: sub_key,
                        title: sub_title,
                        description: String::new(),
                        status: Some("ready".to_string()),
                        priority: None,
                        severity: None,
                        kind: Some("subtask".to_string()),
                        owner: None,
                        due: None,
                        labels: Vec::new(),
                        acceptance_criteria: Vec::new(),
                        planned_files: Vec::new(),
                        repositories: Vec::new(),
                        logs: None,
                        parent: Some(parent_ref.to_string()),
                    };
                    let sub_res =
                        intake::add_task(store, &repo_str, sub_task, false, &created_sibling_ids)
                            .map_err(workbench_err_msg)?;
                    if let Some(sub_id) = sub_res.get("item_id").and_then(|v| v.as_str()) {
                        created_sibling_ids.push(sub_id.to_string());
                    }
                    created_subtasks.push(sub_res);
                }
                if let Value::Object(ref mut map) = result {
                    map.insert("subtasks".to_string(), Value::Array(created_subtasks));
                }
            }
            Ok(result)
        })
        .map_err(RpcError::internal)?
        .ok_or_else(|| RpcError::internal("the GitPulse task profile could not be created"))
}

fn handle_workbench_import_tasks(
    params: Value,
    config: &DaemonConfig,
    broker: &StorageBroker,
) -> Result<Value, RpcError> {
    let req: WorkbenchImportTasksParams = parse_params(params, true)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let profile = resolve_workbench_profile(config)?;
    broker
        .with_workbench_write(&profile, true, |store| {
            intake::import_briefs(store, &repo_str, req.tasks_dir.as_deref(), req.replace)
                .map(|report| json!(report))
                .map_err(workbench_err_msg)
        })
        .map_err(RpcError::internal)?
        .ok_or_else(|| RpcError::internal("the GitPulse task profile could not be created"))
}

fn handle_workbench_list_tasks(
    params: Value,
    config: &DaemonConfig,
    broker: &StorageBroker,
) -> Result<Value, RpcError> {
    let req: WorkbenchListTasksParams = parse_params(params, true)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let profile = resolve_workbench_profile(config)?;
    match broker
        .with_workbench_read(&profile, |store| {
            intake::list_tasks(
                store,
                &repo_str,
                req.status.as_deref(),
                req.archived,
                req.limit.unwrap_or(50),
                req.cursor.as_deref(),
            )
            .map_err(workbench_err_msg)
        })
        .map_err(RpcError::internal)?
    {
        Some(value) => Ok(value),
        None => Ok(json!({
            "ok": true, "repository": null, "returned": 0, "total": 0, "has_more": false,
            "next_cursor": null, "tasks": [],
            "note": "GitPulse has no task board on this machine yet: nothing has been filed. That is not the same as a board whose tasks are all done.",
        })),
    }
}

fn handle_workbench_get_task(
    params: Value,
    config: &DaemonConfig,
    broker: &StorageBroker,
) -> Result<Value, RpcError> {
    let req: WorkbenchGetTaskParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let profile = resolve_workbench_profile(config)?;
    broker
        .with_workbench_read(&profile, |store| {
            intake::get_task(store, &repo_str, &req.task_id).map_err(workbench_err_msg)
        })
        .map_err(RpcError::internal)?
        .ok_or_else(|| RpcError::internal(NO_BOARD_MSG))
}

fn handle_workbench_complete_task(
    params: Value,
    config: &DaemonConfig,
    broker: &StorageBroker,
) -> Result<Value, RpcError> {
    let req: WorkbenchCompleteTaskParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let profile = resolve_workbench_profile(config)?;
    broker
        .with_workbench_write(&profile, false, |store| {
            intake::complete_task(
                store,
                &repo_str,
                &req.task_id,
                req.status.as_deref().unwrap_or("done"),
                req.expected_revision,
                req.summary.as_deref(),
                req.request_id.as_deref(),
            )
            .map_err(workbench_err_msg)
        })
        .map_err(RpcError::internal)?
        .ok_or_else(|| RpcError::internal(NO_BOARD_MSG))
}

fn handle_workbench_delete_task(
    params: Value,
    config: &DaemonConfig,
    broker: &StorageBroker,
) -> Result<Value, RpcError> {
    let req: WorkbenchDeleteTaskParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let profile = resolve_workbench_profile(config)?;
    broker
        .with_workbench_write(&profile, false, |store| {
            intake::delete_task(
                store,
                &repo_str,
                &req.task_id,
                req.expected_revision,
                &req.reason,
                req.even_if_running,
                req.request_id.as_deref(),
            )
            .map_err(workbench_err_msg)
        })
        .map_err(RpcError::internal)?
        .ok_or_else(|| RpcError::internal(NO_BOARD_MSG))
}

fn handle_workbench_merge_tasks(
    params: Value,
    config: &DaemonConfig,
    broker: &StorageBroker,
) -> Result<Value, RpcError> {
    let req: WorkbenchMergeTasksParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let profile = resolve_workbench_profile(config)?;
    let into = intake::MergeTask {
        task: req.into.task_id,
        expected_revision: req.into.expected_revision,
    };
    let sources: Vec<intake::MergeTask> = req
        .sources
        .into_iter()
        .map(|s| intake::MergeTask {
            task: s.task_id,
            expected_revision: s.expected_revision,
        })
        .collect();
    broker
        .with_workbench_write(&profile, false, |store| {
            intake::merge_tasks(
                store,
                &repo_str,
                &into,
                &sources,
                &req.reason,
                req.even_if_running,
            )
            .map_err(workbench_err_msg)
        })
        .map_err(RpcError::internal)?
        .ok_or_else(|| RpcError::internal(NO_BOARD_MSG))
}

fn handle_workbench_board_view(
    params: Value,
    config: &DaemonConfig,
    broker: &StorageBroker,
) -> Result<Value, RpcError> {
    let req: WorkbenchBoardViewParams = parse_params(params, true)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let profile = resolve_workbench_profile(config)?;
    let profile_str = profile.to_string_lossy().into_owned();

    match broker.with_workbench_read(&profile, |store| {
        let (tasks, total, mut error) = match req
            .task_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(tid) => match intake::get_task(store, &repo_str, tid) {
                Ok(val) => {
                    let task = val.get("task").cloned().unwrap_or(val);
                    (vec![task], 1usize, String::new())
                }
                Err(err) if err.code == "not_found" => (Vec::new(), 0usize, String::new()),
                Err(err) => (Vec::new(), 0usize, workbench_err_msg(err)),
            },
            None => match intake::list_tasks(store, &repo_str, None, false, 50, None) {
                Ok(val) => {
                    let items = val
                        .get("tasks")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    let total = val
                        .get("total")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize)
                        .unwrap_or(items.len());
                    (items, total, String::new())
                }
                Err(err) => (Vec::new(), 0usize, workbench_err_msg(err)),
            },
        };

        let mut matched_task_ids: std::collections::HashSet<String> = tasks
            .iter()
            .filter_map(|t| t.get("id").and_then(Value::as_str).map(str::to_string))
            .collect();
        if let Some(tid) = req
            .task_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            matched_task_ids.insert(tid.to_string());
        }
        let repo_common = crate::harness::steward::canonical_common_dir(&repo_str);
        let runs: Vec<Value> =
            match store.workbench_request("runs.list", &json!({ "limit": 50 }).to_string()) {
                Ok(raw) => serde_json::from_str::<Value>(&raw)
                    .ok()
                    .and_then(|v| v.get("items").and_then(Value::as_array).cloned())
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|run| {
                        if let Some(tid) = req
                            .task_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            let run_tid = run.get("task_id").and_then(Value::as_str).unwrap_or("");
                            return run_tid == tid || matched_task_ids.contains(run_tid);
                        }
                        if let Some(run_tid) = run.get("task_id").and_then(Value::as_str) {
                            if matched_task_ids.contains(run_tid) {
                                return true;
                            }
                        }
                        if let (Some(ref want), Some(cwd)) = (
                            &repo_common,
                            run.get("cwd")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty()),
                        ) {
                            return crate::harness::steward::canonical_common_dir(cwd).as_ref()
                                == Some(want);
                        }
                        false
                    })
                    .take(20)
                    .collect(),
                Err(e) => {
                    if error.is_empty() {
                        error = format!("runs.list failed: {e}");
                    }
                    Vec::new()
                }
            };

        Ok(json!({
            "available": true,
            "profile_path": profile_str,
            "tasks": tasks,
            "runs": runs,
            "total": total,
            "error": error
        }))
    }) {
        Ok(Some(v)) => Ok(v),
        Ok(None) => Ok(json!({
            "available": false,
            "profile_path": profile_str,
            "tasks": [],
            "runs": [],
            "total": 0,
            "error": ""
        })),
        Err(err) => Ok(json!({
            "available": false,
            "profile_path": profile_str,
            "tasks": [],
            "runs": [],
            "total": 0,
            "error": err
        })),
    }
}

fn handle_workbench_run_task_id(
    params: Value,
    config: &DaemonConfig,
    broker: &StorageBroker,
) -> Result<Value, RpcError> {
    let req: WorkbenchRunTaskIdParams = parse_required_params(params)?;
    if !crate::workbench::is_record_id(&req.run_id) {
        return Err(RpcError::invalid_params("invalid run_id"));
    }
    let profile = resolve_workbench_profile(config)?;
    let task_id = broker
        .with_workbench_read(&profile, |store| {
            let raw = match store
                .workbench_request("runs.get", &json!({ "id": req.run_id }).to_string())
            {
                Ok(raw) => raw,
                Err(_) => return Ok(None),
            };
            let res: Value = match serde_json::from_str(&raw) {
                Ok(v) => v,
                Err(_) => return Ok(None),
            };
            let tid = res
                .get("item")
                .and_then(|item| item.get("task_id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            Ok(tid)
        })
        .ok()
        .flatten()
        .flatten();
    Ok(json!({ "task_id": task_id }))
}

fn handle_ledger_query_page(
    params: Value,
    config: &DaemonConfig,
    broker: &StorageBroker,
) -> Result<Value, RpcError> {
    let req: LedgerQueryPageParams = parse_params(params, true)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let query = crate::ledger::EventQuery {
        after: req.after,
        before: req.before,
        limit: if req.limit == 0 { 50 } else { req.limit },
        descending: req.descending,
        since_ts: req.since_ts,
        action: req.action,
        object: req.object,
        worktree_path: req.worktree_path,
        task_id: req.task_id,
        session_id: req.session_id,
        after_ref: req.after_ref,
    };
    let (page_opt, status) = broker
        .query_ledger_page_with_status(&repo_str, &query, crate::ledger::PAGE_MAX_BYTES)
        .map_err(|e| RpcError::internal(e.to_string()))?;
    Ok(crate::mcp::resources::format_ledger_query_page(
        page_opt,
        status,
        req.caveat.as_deref(),
    ))
}

fn handle_provenance_search(
    params: Value,
    config: &DaemonConfig,
    broker: &StorageBroker,
) -> Result<Value, RpcError> {
    let req: ProvenanceSearchParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let limit = req
        .limit
        .unwrap_or(DEFAULT_FTS_LIMIT)
        .clamp(1, MAX_FTS_LIMIT);
    let hits = broker
        .search_provenance(&repo_str, &req.query, limit)
        .map_err(RpcError::internal)?;
    serde_json::to_value(hits).map_err(|e| RpcError::internal(e.to_string()))
}

#[cfg(unix)]
fn handle_ptyd_list_sessions(config: &DaemonConfig, timeout: Duration) -> Result<Value, RpcError> {
    use crate::remote::ptyd_handoff::connect_and_hello_once;
    use crate::terminal::host::legacy::{discover_with_legacy, LegacyStatus};
    use crate::terminal::host::proto::{self, Envelope, HostFrame, Request, PROTOCOL};
    use crate::terminal::host::{default_dir, legacy_dir, socket_name};
    use crate::terminal::TerminalListing;
    use std::io::BufReader;
    use std::net::Shutdown;

    let Some(host_dir) = config.ptyd_dir.clone().or_else(default_dir) else {
        let reply = PtydSessionsResult {
            available: false,
            occupied: false,
            socket_path: None,
            sessions: Vec::new(),
            legacy_hosts: Vec::new(),
            note: Some("per-user config directory is unavailable".to_string()),
        };
        return serde_json::to_value(reply).map_err(|e| RpcError::internal(e.to_string()));
    };

    let legacy_hosts: Vec<LegacyPtydSummary> =
        discover_with_legacy(&host_dir, legacy_dir().as_deref(), PROTOCOL)
            .hosts
            .into_iter()
            .map(|h| LegacyPtydSummary {
                protocol: h.protocol,
                socket: h.socket.to_string_lossy().into_owned(),
                status: match h.status {
                    LegacyStatus::Listed { sessions, .. } => {
                        format!("{} session(s)", sessions.len())
                    }
                    LegacyStatus::Refused { reason } => format!("refused: {reason}"),
                    LegacyStatus::Unreachable { reason } => format!("unreachable: {reason}"),
                    LegacyStatus::NoCompat => "unsupported protocol".to_string(),
                    LegacyStatus::Failed { reason } => format!("failed: {reason}"),
                },
            })
            .collect();

    let sock_path = host_dir.join(socket_name(PROTOCOL));
    if !sock_path.exists() {
        let reply = PtydSessionsResult {
            available: false,
            occupied: false,
            socket_path: Some(sock_path.to_string_lossy().into_owned()),
            sessions: Vec::new(),
            legacy_hosts,
            note: Some("no active waylode-ptyd socket found".to_string()),
        };
        return serde_json::to_value(reply).map_err(|e| RpcError::internal(e.to_string()));
    }

    let io_timeout = timeout.min(Duration::from_secs(3));
    let (mut stream, _hello) =
        match connect_and_hello_once(&sock_path, env!("CARGO_PKG_VERSION"), io_timeout) {
            Ok(pair) => pair,
            Err(err) => {
                let lower = err.to_ascii_lowercase();
                let occupied = lower.contains("another waylode window is connected")
                    || lower.contains("another gitpulse window is connected")
                    || lower.contains("already connected");
                let reply = PtydSessionsResult {
                    available: true,
                    occupied,
                    socket_path: Some(sock_path.to_string_lossy().into_owned()),
                    sessions: Vec::new(),
                    legacy_hosts,
                    note: Some(err),
                };
                return serde_json::to_value(reply).map_err(|e| RpcError::internal(e.to_string()));
            }
        };

    let _ = stream.set_read_timeout(Some(io_timeout));
    let _ = stream.set_write_timeout(Some(io_timeout));
    let req_id = 2u64;
    let write_res = proto::write_frame(
        &mut stream,
        &Envelope {
            id: req_id,
            request: Request::List,
        },
        &[],
    );
    if let Err(err) = write_res {
        let _ = stream.shutdown(Shutdown::Both);
        return Err(RpcError::internal(format!(
            "failed to query waylode-ptyd sessions: {err}"
        )));
    }

    let mut reader = BufReader::new(
        stream
            .try_clone()
            .map_err(|e| RpcError::internal(format!("clone ptyd stream: {e}")))?,
    );
    let read_res = proto::read_frame(&mut reader);
    let _ = stream.shutdown(Shutdown::Both);

    let Some((header, _payload)) =
        read_res.map_err(|e| RpcError::internal(format!("read ptyd list reply: {e}")))?
    else {
        return Err(RpcError::internal(
            "unexpected EOF reading waylode-ptyd session list",
        ));
    };

    let frame: HostFrame = proto::decode(&header)
        .map_err(|e| RpcError::internal(format!("decode ptyd reply: {e}")))?;
    match frame {
        HostFrame::Reply {
            id,
            ok: Some(val),
            error: None,
        } if id == req_id => {
            let sessions: Vec<TerminalListing> = serde_json::from_value(val)
                .map_err(|e| RpcError::internal(format!("parse ptyd session list: {e}")))?;
            let reply = PtydSessionsResult {
                available: true,
                occupied: false,
                socket_path: Some(sock_path.to_string_lossy().into_owned()),
                sessions,
                legacy_hosts,
                note: None,
            };
            serde_json::to_value(reply).map_err(|e| RpcError::internal(e.to_string()))
        }
        HostFrame::Reply {
            error: Some(reason),
            ..
        } => Err(RpcError::internal(format!(
            "waylode-ptyd refused List: {reason}"
        ))),
        other => Err(RpcError::internal(format!(
            "unexpected waylode-ptyd reply frame: {other:?}"
        ))),
    }
}

#[cfg(not(unix))]
fn handle_ptyd_list_sessions(
    _config: &DaemonConfig,
    _timeout: Duration,
) -> Result<Value, RpcError> {
    let reply = PtydSessionsResult {
        available: false,
        occupied: false,
        socket_path: None,
        sessions: Vec::new(),
        legacy_hosts: Vec::new(),
        note: Some("waylode-ptyd Unix socket host is not used on this platform".to_string()),
    };
    serde_json::to_value(reply).map_err(|e| RpcError::internal(e.to_string()))
}

/// Collects host platform, pressure summary, and companion tool availability.
pub fn collect_capabilities(config: &DaemonConfig) -> DaemonCapabilities {
    let devmap = probe_devmap();
    let ptyd = probe_ptyd(config);
    let sandbox = probe_sandbox_support();
    let pressure = sample_pressure_summary(config.default_repo.as_deref());
    let hostname = std::env::var("HOSTNAME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });

    DaemonCapabilities {
        protocol: PROTOCOL_VERSION.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        hostname,
        default_repo: config
            .default_repo
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned()),
        methods: SUPPORTED_METHODS.iter().map(|s| (*s).to_string()).collect(),
        pressure,
        devmap,
        ptyd,
        sandbox,
    }
}

fn probe_devmap() -> ToolAvailability {
    match crate::devmap::resolve_binary() {
        Ok(resolved) => ToolAvailability {
            available: true,
            binary: Some(resolved.path),
            reason: None,
        },
        Err(reason) => ToolAvailability {
            available: false,
            binary: None,
            reason: Some(reason),
        },
    }
}

#[cfg(unix)]
fn probe_ptyd(config: &DaemonConfig) -> PtydAvailability {
    use crate::terminal::host::{
        default_dir, socket_name, BINARY, BINARY_ENV, LEGACY_BINARY_ENV, PROTOCOL,
    };

    let host_dir = config.ptyd_dir.clone().or_else(default_dir);
    let socket_exists = host_dir
        .as_ref()
        .is_some_and(|dir| dir.join(socket_name(PROTOCOL)).exists());
    match insights::bundled_binary_compat(BINARY_ENV, LEGACY_BINARY_ENV, BINARY) {
        Ok(path) => PtydAvailability {
            available: true,
            binary: Some(path.to_string_lossy().into_owned()),
            socket_dir: host_dir.map(|d| d.to_string_lossy().into_owned()),
            socket_exists,
            reason: None,
        },
        Err(reason) => PtydAvailability {
            available: false,
            binary: None,
            socket_dir: host_dir.map(|d| d.to_string_lossy().into_owned()),
            socket_exists,
            reason: Some(reason),
        },
    }
}

#[cfg(not(unix))]
fn probe_ptyd(_config: &DaemonConfig) -> PtydAvailability {
    PtydAvailability {
        available: false,
        binary: None,
        socket_dir: None,
        socket_exists: false,
        reason: Some("waylode-ptyd Unix socket host is not used on this platform".to_string()),
    }
}

fn sample_pressure_summary(default_repo: Option<&Path>) -> HostPressureSummary {
    if let Some(cfg_dir) = crate::tool_config::default_config_dir() {
        let snap_path = cfg_dir.join(sysload::SNAPSHOT_FILE_NAME);
        if let Ok(snap) = sysload::read(&snap_path) {
            return HostPressureSummary {
                pressure_level: reading_opt(&snap.host.pressure).map(level_str),
                load_avg: reading_opt(&snap.host.load),
                cpu_total_pct: reading_opt(&snap.host.cpu_usage).map(|c| c.total_pct),
                cores_logical: reading_opt(&snap.host.cores).map(|c| c.logical),
                mem_total_bytes: reading_opt(&snap.host.memsize),
                mem_used_bytes: reading_opt(&snap.host.memory).map(|m| m.used_bytes),
                free_disk_bytes: reading_opt(&snap.host.free_disk),
                total_disk_bytes: reading_opt(&snap.host.total_disk),
                source: "host-load.v1".to_string(),
            };
        }
    }

    let probe_path = default_repo
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(std::env::temp_dir);
    let mut sensor = OsSensor::new(&probe_path);
    let sample = sensor.sample();
    HostPressureSummary {
        pressure_level: reading_opt(&sample.pressure).map(level_str),
        load_avg: reading_opt(&sample.load),
        cpu_total_pct: reading_opt(&sample.cpu_usage).map(|c| c.total_pct),
        cores_logical: reading_opt(&sample.cores).map(|c| c.logical),
        mem_total_bytes: reading_opt(&sample.memsize),
        mem_used_bytes: reading_opt(&sample.memory).map(|m| m.used_bytes),
        free_disk_bytes: reading_opt(&sample.free_disk),
        total_disk_bytes: reading_opt(&sample.total_disk),
        source: "os_sensor".to_string(),
    }
}

fn reading_opt<T: Copy>(reading: &Reading<T>) -> Option<T> {
    reading.value()
}

fn level_str(level: sysload::Level) -> String {
    match level {
        sysload::Level::Normal => "normal".to_string(),
        sysload::Level::Warn => "warn".to_string(),
        sysload::Level::Critical => "critical".to_string(),
    }
}

#[cfg(test)]
mod parent_segment_tests {
    use super::has_parent_segment;

    #[test]
    fn a_parent_segment_is_found_behind_a_windows_verbatim_prefix() {
        // What `canonicalize` returns on Windows, then `/../` appended with a
        // forward slash: `Path::components` sees no `..` in it.
        assert!(has_parent_segment(
            r"\\?\C:\repos\trusted/../untrusted",
            true
        ));
        assert!(has_parent_segment(r"C:\repos\trusted\..\untrusted", true));
        assert!(has_parent_segment("/repos/trusted/../untrusted", true));
        assert!(has_parent_segment("/repos/trusted/../untrusted", false));
    }

    #[test]
    fn a_backslash_is_a_separator_only_where_the_platform_says_so() {
        // On Unix a backslash is an ordinary file name character.
        assert!(!has_parent_segment(r"/repos/a\..\b", false));
        assert!(has_parent_segment(r"C:\repos\a\..\b", true));
    }

    #[test]
    fn names_that_merely_contain_dots_are_not_traversal() {
        for ok in [
            "/repos/..hidden",
            "/repos/a..b",
            "/repos/...",
            "C:\\repos\\.git",
        ] {
            assert!(!has_parent_segment(ok, true), "{ok}");
        }
    }
}
