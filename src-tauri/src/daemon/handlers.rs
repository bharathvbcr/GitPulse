// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! RPC method handlers, fail-closed repository validation, and host probes
//! for `waylode daemon --serve-stdio`.

#[cfg(unix)]
use super::protocol::LegacyPtydSummary;
use super::protocol::{
    clamp_timeout_ms, BestOfNRaceParams, CampaignCancelParams, CampaignCreateParams,
    CampaignLandParams, CampaignStartParams, CampaignStatusParams, CodeintelImpactParams,
    CodeintelSearchParams, DaemonCapabilities, DaemonLifecyclePhase, DaemonWorkloadStatusResult,
    DrainAndShutdownParams, DrainAndShutdownResult, HandshakeParams, HandshakeResult,
    HostPressureSummary, PingResult, PtydAvailability, PtydSessionsResult, RepoParams, RpcError,
    RpcRequest, RpcResponse, ToolAvailability, UpdaterApplyStagedParams, UpdaterApplyStagedResult,
    WorktreesResult, PROTOCOL_VERSION, SUPPORTED_METHODS,
};
use super::{
    is_systemd_supervised, ActiveRpcGuard, DaemonConfig, DaemonLifecycle, DaemonTransport,
    PendingRestart,
};
use crate::campaigns::runner::{
    shared_campaign_runner, CampaignConsent, CampaignLaunch, CampaignNodeLauncher, CampaignRunner,
    HeadlessCampaignLauncher,
};
use crate::campaigns::{
    create_campaign, list_supervisor_records, load_supervisor, to_dag_view, CampaignDagView,
};
use crate::codeintel::{self, NameQueryOptions, WalkBounds};
use crate::desktop::updater::{
    apply_staged_update_with_health_check, authenticate_staged_suite,
    collect_host_busy_workload_snapshot, compiled_updater_keyring, default_staging_dir,
    ensure_private_staging_dir, updates_disabled_by_policy, BusyWorkloadSnapshot, InstallKind,
    UpdaterError, UpdaterKeyring, CURRENT_VERSION,
};
use crate::engine::best_of_n::{person_only_race_refusal, BestOfNCoordinator, BestOfNRaceView};
use crate::engine::git_cli::validate_repo;
use crate::engine::worktree;
use crate::enterprise_policy::{load_enterprise_policy, PolicyLoadOutcome};
use crate::harness::HostRoute;
use crate::insights;
use crate::ipc_error::{CommandError, IpcErrorKind};
use crate::procguard::sandbox::probe_sandbox_support;
use crate::sysload::{self, OsSensor, Reading, Sensor};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Default timeout spent waiting for in-flight RPC handlers to finish draining
/// before `updater.apply_staged` defers with `DeferredBusy`.
const DEFAULT_DRAIN_TIMEOUT_MS: u64 = 5_000;
const MIN_DRAIN_TIMEOUT_MS: u64 = 50;
const MAX_DRAIN_TIMEOUT_MS: u64 = 30_000;
/// Longest a forced update waits for running campaigns to stop their agents.
const CAMPAIGN_STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// Outcome of handling a single RPC request.
pub(crate) struct DispatchOutcome {
    pub response: RpcResponse,
    pub should_exit: bool,
    /// Keeps the request counted as running until its reply was written, so a
    /// drain never cuts one off. Dropped with the outcome.
    pub _active: Option<ActiveRpcGuard>,
}

/// Dispatches a parsed [`RpcRequest`] against `config` and returns the
/// JSON-RPC response plus whether the daemon should terminate cleanly.
pub(crate) fn dispatch_request(
    req: RpcRequest,
    config: &DaemonConfig,
    started: Instant,
    lifecycle: &Arc<DaemonLifecycle>,
    transport: DaemonTransport,
) -> DispatchOutcome {
    if let Some(proto) = req.protocol.as_deref() {
        if proto != PROTOCOL_VERSION {
            return DispatchOutcome {
                response: RpcResponse::err(req.id, RpcError::protocol_mismatch(proto)),
                should_exit: false,
                _active: None,
            };
        }
    }

    let id = req.id.clone();
    let timeout = clamp_timeout_ms(req.timeout_ms);
    let mut should_exit = false;

    // Decided from the method name alone, before the params are looked at. Every
    // transport (stdio and the socket) comes through here.
    if let Some(refusal) = req
        .method
        .strip_prefix("best_of_n.")
        .and_then(person_only_race_refusal)
    {
        return DispatchOutcome {
            response: RpcResponse::err(id, RpcError::person_only(refusal)),
            should_exit: false,
            _active: None,
        };
    }

    // These two wait for every other request, so neither counts as one.
    if matches!(
        req.method.as_str(),
        "updater.apply_staged" | "daemon.drain_and_shutdown"
    ) {
        let result = if req.method == "updater.apply_staged" {
            handle_updater_apply_staged(req.params, config, lifecycle, transport)
        } else {
            handle_drain_and_shutdown(req.params, config, lifecycle)
        };
        let response = match result {
            Ok(value) => {
                should_exit = true;
                RpcResponse::ok(id, value)
            }
            Err(err) => RpcResponse::err(id, err),
        };
        return DispatchOutcome {
            response,
            should_exit,
            _active: None,
        };
    }

    let active = match lifecycle.try_enter_rpc(&req.method) {
        Ok(guard) => guard,
        Err(err) => {
            return DispatchOutcome {
                response: RpcResponse::err(id, err),
                should_exit: false,
                _active: None,
            };
        }
    };

    let result = match req.method.as_str() {
        "daemon.handshake" => handle_handshake(req.params, config),
        "daemon.ping" => handle_ping(started),
        "daemon.capabilities" => Ok(json!(collect_capabilities(config))),
        "daemon.workload_status" => handle_workload_status(config, lifecycle),
        "daemon.shutdown" => {
            campaign_runner_for(config).shut_down();
            lifecycle.request_shutdown();
            should_exit = true;
            Ok(json!({ "ok": true, "shutting_down": true }))
        }
        "workspace.insights" => handle_workspace_insights(req.params, config, timeout),
        "workspace.worktrees" => handle_workspace_worktrees(req.params, config),
        "codeintel.search" => handle_codeintel_search(req.params, config),
        "codeintel.impact" => handle_codeintel_impact(req.params, config, timeout),
        "ptyd.list_sessions" => handle_ptyd_list_sessions(config, timeout),
        "best_of_n.list" => handle_best_of_n_list(req.params, config),
        "best_of_n.compare" => handle_best_of_n_compare(req.params, config),
        "campaign.create" => handle_campaign_create(req.params, config),
        "campaign.list" => handle_campaign_list(req.params, config),
        "campaign.status" => handle_campaign_status(req.params, config),
        "campaign.start" => handle_campaign_start(req.params, config, false),
        "campaign.resume" => handle_campaign_start(req.params, config, true),
        "campaign.cancel" => handle_campaign_cancel(req.params, config),
        "campaign.land" => handle_campaign_land(req.params, config),
        other => Err(RpcError::method_not_found(other)),
    };

    let response = match result {
        Ok(value) => RpcResponse::ok(id, value),
        Err(err) => RpcResponse::err(id, err),
    };
    DispatchOutcome {
        response,
        should_exit,
        _active: active,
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

/// What the host is doing, with the campaigns that run inside this daemon: no
/// file shows those as agent work, and a restart would cut them off.
fn live_workload(config: &DaemonConfig) -> BusyWorkloadSnapshot {
    let mut workload = collect_host_busy_workload_snapshot(0);
    workload.active_agent_runs = workload
        .active_agent_runs
        .saturating_add(campaign_runner_for(config).live_count());
    workload
}

fn handle_workload_status(
    config: &DaemonConfig,
    lifecycle: &DaemonLifecycle,
) -> Result<Value, RpcError> {
    let phase = lifecycle.phase();
    let active_rpcs = lifecycle.active_rpcs();
    let workload = live_workload(config);
    let mut defer_reasons = Vec::new();
    if phase != DaemonLifecyclePhase::Running {
        defer_reasons.push(format!("daemon is currently {phase:?}"));
    }
    if active_rpcs > 0 {
        defer_reasons.push(format!("{active_rpcs} active daemon RPC handler(s)"));
    }
    if workload.active_build_leases > 0 {
        defer_reasons.push(format!(
            "{} active build lease(s)",
            workload.active_build_leases
        ));
    }
    if workload.active_agent_runs > 0 {
        defer_reasons.push(format!(
            "{} active agent run(s)",
            workload.active_agent_runs
        ));
    }
    if workload.active_git_mutations > 0 {
        defer_reasons.push(format!(
            "{} git mutation(s) in progress",
            workload.active_git_mutations
        ));
    }
    let reply = DaemonWorkloadStatusResult {
        version: CURRENT_VERSION.to_string(),
        pid: std::process::id(),
        phase,
        active_rpcs,
        workload,
        ready_for_update: defer_reasons.is_empty(),
        defer_reasons,
    };
    serde_json::to_value(reply).map_err(|e| RpcError::internal(e.to_string()))
}

/// Takes no new work, waits up to the limit for what runs, and stops the daemon.
fn handle_drain_and_shutdown(
    params: Value,
    config: &DaemonConfig,
    lifecycle: &Arc<DaemonLifecycle>,
) -> Result<Value, RpcError> {
    let req: DrainAndShutdownParams = parse_params(params, true)?;
    let limit = Duration::from_millis(
        req.timeout_ms
            .unwrap_or(DEFAULT_DRAIN_TIMEOUT_MS)
            .clamp(MIN_DRAIN_TIMEOUT_MS, MAX_DRAIN_TIMEOUT_MS),
    );
    let deadline = Instant::now() + limit;
    let mut drain_guard = lifecycle.begin_drain()?;
    let remaining_active_rpcs = lifecycle.wait_for_idle(limit).err().unwrap_or(0);
    let git_mutations = crate::engine::git_writer::active_git_mutation_count;
    while git_mutations() > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let campaigns = campaign_runner_for(config);
    campaigns.shut_down_and_wait(deadline.saturating_duration_since(Instant::now()));
    drain_guard.commit_shutdown();

    let remaining_git_mutations = git_mutations();
    let remaining_campaigns = campaigns.live_count();
    let reply = DrainAndShutdownResult {
        ok: true,
        drained: remaining_active_rpcs == 0
            && remaining_git_mutations == 0
            && remaining_campaigns == 0,
        shutting_down: true,
        remaining_active_rpcs,
        remaining_git_mutations,
        remaining_campaigns,
    };
    serde_json::to_value(reply).map_err(|e| RpcError::internal(e.to_string()))
}

/// Validates that `candidate` is an absolute path without traversal segments or
/// symlinks and resides strictly inside `staging_dir`.
fn validate_staged_path_inside_staging_dir(
    staging_dir: &Path,
    candidate: &Path,
) -> Result<PathBuf, RpcError> {
    let raw = candidate.to_string_lossy();
    if raw.trim().is_empty() || raw.contains('\0') || raw.chars().any(char::is_control) {
        return Err(RpcError::path_traversal_refused(
            "staged_path must be non-empty and free of control characters",
        ));
    }
    if !candidate.is_absolute() {
        return Err(RpcError::path_traversal_refused(format!(
            "staged_path '{raw}' must be absolute"
        )));
    }
    if has_parent_segment(&raw, cfg!(windows))
        || candidate
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(RpcError::path_traversal_refused(format!(
            "staged_path '{raw}' contains forbidden '..' traversal component"
        )));
    }

    ensure_private_staging_dir(staging_dir).map_err(|e| match e {
        UpdaterError::SymlinkRefused(msg) => RpcError::path_traversal_refused(msg),
        other => RpcError::internal(other.to_string()),
    })?;

    let canonical_staging = std::fs::canonicalize(staging_dir).map_err(|e| {
        RpcError::internal(format!(
            "failed to canonicalize staging dir '{}': {e}",
            staging_dir.display()
        ))
    })?;

    // Reject symlinks on the staged target and on every component up to
    // staging_dir before canonicalizing so a symlink pointing inside
    // staging_dir cannot bypass containment.
    let meta = std::fs::symlink_metadata(candidate).map_err(|e| {
        RpcError::invalid_params(format!("staged_path '{raw}' is not accessible: {e}"))
    })?;
    if meta.file_type().is_symlink() {
        return Err(RpcError::path_traversal_refused(format!(
            "refusing symlink staged_path '{raw}'"
        )));
    }

    let mut cursor = candidate.parent();
    while let Some(dir) = cursor {
        let dir_meta = std::fs::symlink_metadata(dir).map_err(|e| {
            RpcError::path_traversal_refused(format!(
                "cannot inspect staged_path ancestor '{}': {e}",
                dir.display()
            ))
        })?;
        if dir_meta.file_type().is_symlink() {
            return Err(RpcError::path_traversal_refused(format!(
                "refusing symlink component '{}' in staged_path",
                dir.display()
            )));
        }
        if dir == staging_dir {
            break;
        }
        cursor = dir.parent();
    }

    let canonical_staged = std::fs::canonicalize(candidate).map_err(|e| {
        RpcError::invalid_params(format!("failed to canonicalize staged_path '{raw}': {e}"))
    })?;
    if !canonical_staged.starts_with(&canonical_staging) || canonical_staged == canonical_staging {
        return Err(RpcError::path_traversal_refused(format!(
            "staged_path '{raw}' must reside strictly inside '{}'",
            staging_dir.display()
        )));
    }
    Ok(canonical_staged)
}

fn validate_install_target_path(raw: &str) -> Result<PathBuf, RpcError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.chars().any(char::is_control) {
        return Err(RpcError::path_traversal_refused(
            "install_target must be non-empty and free of control characters",
        ));
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err(RpcError::path_traversal_refused(format!(
            "install_target '{trimmed}' must be absolute"
        )));
    }
    if has_parent_segment(trimmed, cfg!(windows))
        || path.components().any(|c| matches!(c, Component::ParentDir))
    {
        return Err(RpcError::path_traversal_refused(format!(
            "install_target '{trimmed}' contains forbidden '..' traversal component"
        )));
    }
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(RpcError::path_traversal_refused(format!(
                "refusing symlink install_target '{trimmed}'"
            )));
        }
    }
    Ok(path.to_path_buf())
}

fn resolve_daemon_updater_keyring(
    pubkey_override: Option<&str>,
) -> Result<UpdaterKeyring, RpcError> {
    match pubkey_override {
        Some(pk) if cfg!(debug_assertions) => UpdaterKeyring::single(pk)
            .map_err(|e| RpcError::invalid_params(format!("invalid pubkey_override: {e}"))),
        Some(_) => Err(RpcError::invalid_params(
            "pubkey_override is a test-only override and is refused in release builds",
        )),
        None => compiled_updater_keyring().map_err(|e| RpcError::internal(e.to_string())),
    }
}

fn handle_updater_apply_staged(
    params: Value,
    config: &DaemonConfig,
    lifecycle: &Arc<DaemonLifecycle>,
    transport: DaemonTransport,
) -> Result<Value, RpcError> {
    if transport == DaemonTransport::Stdio {
        return Err(RpcError::unsupported_transport(
            "updater.apply_staged is refused over --serve-stdio; run `wayloded --listen` over a local Unix socket",
        ));
    }

    let req: UpdaterApplyStagedParams = parse_required_params(params)?;
    let keyring = resolve_daemon_updater_keyring(req.pubkey_override.as_deref())?;

    // Enterprise policy is checked fail-closed before draining or touching disk.
    let policy = load_enterprise_policy();
    if let Some(refused) = updates_disabled_by_policy(&policy) {
        return Err(RpcError::disabled_by_policy(refused.to_string()));
    }

    let staging_dir = default_staging_dir().map_err(|e| RpcError::internal(e.to_string()))?;
    let canonical_staged_path =
        validate_staged_path_inside_staging_dir(&staging_dir, &req.staged.staged_path)?;
    let install_target = validate_install_target_path(&req.install_target)?;

    let mut staged = req.staged;
    staged.staged_path = canonical_staged_path;
    // Nothing in the request proves itself. `wl update apply` never stages an
    // older version, so a request that says it does is not one of its own.
    staged.is_downgrade = false;
    let custom_base = match &policy {
        PolicyLoadOutcome::Loaded { policy, .. } => policy.custom_update_base_url.as_deref(),
        _ => None,
    };
    authenticate_staged_suite(&staging_dir, &staged, custom_base)
        .map_err(|e| RpcError::internal(e.to_string()))?;

    let drain_timeout = Duration::from_millis(
        req.drain_timeout_ms
            .unwrap_or(DEFAULT_DRAIN_TIMEOUT_MS)
            .clamp(MIN_DRAIN_TIMEOUT_MS, MAX_DRAIN_TIMEOUT_MS),
    );

    // Enter Draining mode atomically; dropping `drain_guard` restores Running
    // on any deferral, validation failure, or rollback.
    let mut drain_guard = lifecycle.begin_drain()?;
    if let Err(remaining) = lifecycle.wait_for_idle(drain_timeout) {
        let workload = live_workload(config);
        let reason = format!(
            "{remaining} active daemon RPC handler(s) did not drain within {}ms",
            drain_timeout.as_millis()
        );
        return Err(RpcError::deferred_busy(
            format!("update deferred: {reason}"),
            vec![reason],
            workload,
        ));
    }

    drain_guard.enter_applying_update();

    let live_workload = live_workload(config);
    // `--force` overrides busy deferral only; enterprise policy and all
    // cryptographic + downgrade + symlink checks remain strictly enforced.
    let effective_workload = if req.force {
        BusyWorkloadSnapshot::default()
    } else {
        live_workload
    };

    // Asked before the swap: afterwards the system names the backup this file
    // was moved to.
    let running_binary = std::env::current_exe().ok();
    let outcome = apply_staged_update_with_health_check(
        &staging_dir,
        &staged,
        InstallKind::LinuxHeadlessSuite,
        &install_target,
        CURRENT_VERSION,
        &keyring,
        &effective_workload,
        &policy,
        crate::cli::update::verify_swapped_suite_health,
    )
    .map_err(|err| match err {
        UpdaterError::DeferredBusy(reasons) => RpcError::deferred_busy(
            format!("update deferred: {}", reasons.join(", ")),
            reasons,
            live_workload,
        ),
        UpdaterError::UpdatesDisabledByPolicy(reason) => RpcError::disabled_by_policy(reason),
        UpdaterError::SwapRolledBack {
            reason,
            rollback_succeeded,
        } => RpcError::swap_rolled_back(reason, rollback_succeeded),
        UpdaterError::SymlinkRefused(msg) => RpcError::path_traversal_refused(msg),
        other => RpcError::internal(other.to_string()),
    })?;

    let swapped_wayloded = install_target.join("wayloded");
    let binary_path = if swapped_wayloded.exists() {
        swapped_wayloded
    } else {
        running_binary.unwrap_or(swapped_wayloded)
    };
    let restart_mode = if is_systemd_supervised() {
        "supervised_exit"
    } else {
        "exec"
    };

    // Only reached with campaigns running when forced. Each is told to stop and
    // records where it was, so it can be resumed.
    campaign_runner_for(config).shut_down_and_wait(CAMPAIGN_STOP_TIMEOUT);

    drain_guard.commit_restart(PendingRestart {
        binary_path,
        target_version: outcome.version.clone(),
    });

    let reply = UpdaterApplyStagedResult {
        pid: std::process::id(),
        outcome,
        restarting: true,
        restart_mode: restart_mode.to_string(),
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

fn handle_codeintel_search(params: Value, config: &DaemonConfig) -> Result<Value, RpcError> {
    let req: CodeintelSearchParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();

    let options = NameQueryOptions {
        paths: req.paths,
        languages: req.languages,
        kinds: req.kinds,
        verify_freshness: req.verify_freshness,
        neighborhood: false,
    };
    let response = codeintel::search_with(&repo_str, &req.query, req.token_budget, &options);
    serde_json::to_value(response).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_codeintel_impact(
    params: Value,
    config: &DaemonConfig,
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
    let response = codeintel::impact_at_rung(
        &repo_str,
        &req.target,
        req.token_budget,
        req.min_rung.as_deref(),
        bounds,
        Some(cancel),
    );
    codeintel::finish_cancellable_query(Some(&cancel_token));
    serde_json::to_value(response).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_best_of_n_list(params: Value, config: &DaemonConfig) -> Result<Value, RpcError> {
    let req: RepoParams = parse_params(params, true)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let views: Vec<BestOfNRaceView> = BestOfNCoordinator::read_recorded(&repo_str)
        .map_err(command_error_to_rpc)?
        .list_races(Some(&repo_str))
        .into_iter()
        .map(|r| r.to_view())
        .collect();
    serde_json::to_value(views).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_best_of_n_compare(params: Value, config: &DaemonConfig) -> Result<Value, RpcError> {
    let req: BestOfNRaceParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let matrix = BestOfNCoordinator::read_recorded(&repo_str)
        .and_then(|races| races.comparison_matrix_in_repo(&repo_str, &req.race_id))
        .map_err(command_error_to_rpc)?;
    serde_json::to_value(matrix).map_err(|e| RpcError::internal(e.to_string()))
}

#[cfg(unix)]
fn handle_ptyd_list_sessions(config: &DaemonConfig, timeout: Duration) -> Result<Value, RpcError> {
    use crate::daemon::ptyd_handoff::connect_and_hello_once;
    use crate::terminal::host::legacy::{discover_with_legacy, LegacyStatus};
    use crate::terminal::host::proto::{self, Envelope, HostFrame, Request, PROTOCOL};
    use crate::terminal::host::{default_dir, earlier_dirs, socket_name};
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

    let earlier = earlier_dirs().dirs;
    let legacy_hosts: Vec<LegacyPtydSummary> = discover_with_legacy(
        &host_dir,
        earlier.iter().map(std::path::PathBuf::as_path),
        PROTOCOL,
    )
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
    if let Some(cfg_dir) = crate::path_layout::state_dir() {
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

fn campaign_runner_for(config: &DaemonConfig) -> std::sync::Arc<CampaignRunner> {
    config
        .campaign_runner
        .clone()
        .unwrap_or_else(|| std::sync::Arc::clone(shared_campaign_runner()))
}

fn campaign_launcher_for(config: &DaemonConfig) -> std::sync::Arc<dyn CampaignNodeLauncher> {
    config
        .campaign_launcher
        .clone()
        .unwrap_or_else(|| std::sync::Arc::new(HeadlessCampaignLauncher::new()))
}

fn campaign_view_for(
    runner: &CampaignRunner,
    sup: &crate::campaigns::CampaignDagSupervisor,
) -> CampaignDagView {
    let live = runner.is_live(&sup.dag.repo_path, &sup.dag.id);
    to_dag_view(sup, live)
}

fn handle_campaign_create(params: Value, config: &DaemonConfig) -> Result<Value, RpcError> {
    let req: CampaignCreateParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let sup = create_campaign(&repo_str, req.title, req.max_parallel, req.nodes)
        .map_err(command_error_to_rpc)?;
    let runner = campaign_runner_for(config);
    serde_json::to_value(campaign_view_for(&runner, &sup))
        .map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_campaign_list(params: Value, config: &DaemonConfig) -> Result<Value, RpcError> {
    let req: RepoParams = parse_params(params, true)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let sups =
        list_supervisor_records(&repo_str).map_err(|e| RpcError::invalid_params(e.to_string()))?;
    let runner = campaign_runner_for(config);
    let views: Vec<CampaignDagView> = sups
        .iter()
        .map(|sup| campaign_view_for(&runner, sup))
        .collect();
    serde_json::to_value(views).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_campaign_status(params: Value, config: &DaemonConfig) -> Result<Value, RpcError> {
    let req: CampaignStatusParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let sup = load_supervisor(&repo_str, &req.campaign_id)
        .map_err(|e| RpcError::invalid_params(e.to_string()))?
        .ok_or_else(|| {
            RpcError::invalid_params(format!("campaign not found: {}", req.campaign_id))
        })?;
    let runner = campaign_runner_for(config);
    serde_json::to_value(campaign_view_for(&runner, &sup))
        .map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_campaign_start(
    params: Value,
    config: &DaemonConfig,
    resume: bool,
) -> Result<Value, RpcError> {
    let req: CampaignStartParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let consent =
        CampaignConsent::from_acknowledgement(req.acknowledged).map_err(command_error_to_rpc)?;
    let runner = campaign_runner_for(config);
    let launch = CampaignLaunch {
        launcher: campaign_launcher_for(config),
        consent,
        route: HostRoute::Unmarked,
    };
    let sup = if resume {
        runner.resume_campaign(&repo_str, &req.campaign_id, &req.agreed, launch)
    } else {
        runner.start_campaign(&repo_str, &req.campaign_id, &req.agreed, launch)
    }
    .map_err(command_error_to_rpc)?;
    serde_json::to_value(campaign_view_for(&runner, &sup))
        .map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_campaign_cancel(params: Value, config: &DaemonConfig) -> Result<Value, RpcError> {
    let req: CampaignCancelParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let runner = campaign_runner_for(config);
    let sup = runner
        .cancel_node(
            &repo_str,
            &req.campaign_id,
            req.node_id.as_deref(),
            req.reason,
        )
        .map_err(command_error_to_rpc)?;
    serde_json::to_value(campaign_view_for(&runner, &sup))
        .map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_campaign_land(params: Value, config: &DaemonConfig) -> Result<Value, RpcError> {
    let req: CampaignLandParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let _consent =
        CampaignConsent::from_acknowledgement(req.acknowledged).map_err(command_error_to_rpc)?;
    let runner = campaign_runner_for(config);
    let sup = runner
        .land_campaign(&repo_str, &req.campaign_id, HostRoute::Unmarked)
        .map_err(command_error_to_rpc)?;
    serde_json::to_value(campaign_view_for(&runner, &sup))
        .map_err(|e| RpcError::internal(e.to_string()))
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
