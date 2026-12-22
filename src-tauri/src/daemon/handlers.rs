// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! RPC method handlers, fail-closed repository validation, and host probes
//! for `waylode daemon --serve-stdio`.

#[cfg(unix)]
use super::protocol::LegacyPtydSummary;
use super::protocol::{
    clamp_timeout_ms, BestOfNCandidateParams, BestOfNPromoteParams, BestOfNRaceParams,
    BestOfNRecordRunParams, BestOfNStartParams, CodeintelImpactParams, CodeintelSearchParams,
    DaemonCapabilities, HandshakeParams, HandshakeResult, HostPressureSummary, PingResult,
    PtydAvailability, PtydSessionsResult, RepoParams, RpcError, RpcRequest, RpcResponse,
    ToolAvailability, WorktreesResult, PROTOCOL_VERSION, SUPPORTED_METHODS,
};
use super::DaemonConfig;
use crate::codeintel::{self, NameQueryOptions, WalkBounds};
use crate::engine::best_of_n::{
    shared_coordinator as shared_best_of_n_coordinator, validate_supported_provider,
    BestOfNCoordinator, BestOfNPromoteResponse, BestOfNRaceView, CliCandidateLauncher, RaceConsent,
    RaceLaunch,
};
use crate::engine::git_cli::validate_repo;
use crate::engine::land_queue::harness_policy_gate;
use crate::engine::worktree;
use crate::harness::GateArgv;
use crate::insights;
use crate::ipc_error::{CommandError, IpcErrorKind};
use crate::procguard::sandbox::probe_sandbox_support;
use crate::sysload::{self, OsSensor, Reading, Sensor};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Outcome of handling a single RPC request.
pub(crate) struct DispatchOutcome {
    pub response: RpcResponse,
    pub should_exit: bool,
}

/// Dispatches a parsed [`RpcRequest`] against `config` and returns the
/// JSON-RPC response plus whether the daemon should terminate cleanly.
pub(crate) fn dispatch_request(
    req: RpcRequest,
    config: &DaemonConfig,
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
        "codeintel.search" => handle_codeintel_search(req.params, config),
        "codeintel.impact" => handle_codeintel_impact(req.params, config, timeout),
        "ptyd.list_sessions" => handle_ptyd_list_sessions(config, timeout),
        "best_of_n.list" => handle_best_of_n_list(req.params, config),
        "best_of_n.start" => handle_best_of_n_start(req.params, config),
        "best_of_n.compare" => handle_best_of_n_compare(req.params, config),
        "best_of_n.verify" => handle_best_of_n_verify(req.params, config),
        "best_of_n.promote" => handle_best_of_n_promote(req.params, config),
        "best_of_n.cancel" => handle_best_of_n_cancel(req.params, config),
        "best_of_n.record_run" => handle_best_of_n_record_run(req.params, config),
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

fn best_of_n_coordinator(config: &DaemonConfig) -> &BestOfNCoordinator {
    config
        .best_of_n_coordinator
        .as_deref()
        .unwrap_or_else(|| shared_best_of_n_coordinator())
}

fn handle_best_of_n_list(params: Value, config: &DaemonConfig) -> Result<Value, RpcError> {
    let req: RepoParams = parse_params(params, true)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let views: Vec<BestOfNRaceView> = best_of_n_coordinator(config)
        .list_races(Some(&repo_str))
        .into_iter()
        .map(|r| r.to_view())
        .collect();
    serde_json::to_value(views).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_best_of_n_start(params: Value, config: &DaemonConfig) -> Result<Value, RpcError> {
    let req: BestOfNStartParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let consent =
        RaceConsent::from_acknowledgement(req.acknowledged).map_err(command_error_to_rpc)?;
    for spec in &req.candidates {
        validate_supported_provider(&spec.provider).map_err(command_error_to_rpc)?;
    }

    let default_launcher;
    let launcher: &dyn crate::engine::best_of_n::CandidateLauncher =
        match config.best_of_n_launcher.as_deref() {
            Some(l) => l,
            None => {
                default_launcher = CliCandidateLauncher::new();
                &default_launcher
            }
        };
    let launch = RaceLaunch { launcher, consent };
    let race = match config.best_of_n_coordinator.as_ref() {
        Some(coord) => coord
            .start_race_with_launcher(
                &repo_str,
                &req.title,
                &req.prompt,
                &req.candidates,
                None,
                launch,
            )
            .map_err(command_error_to_rpc)?,
        None => shared_best_of_n_coordinator()
            .start_race_with_launcher_static(
                &repo_str,
                &req.title,
                &req.prompt,
                &req.candidates,
                None,
                launch,
            )
            .map_err(command_error_to_rpc)?,
    };
    serde_json::to_value(race.to_view()).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_best_of_n_compare(params: Value, config: &DaemonConfig) -> Result<Value, RpcError> {
    let req: BestOfNRaceParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let matrix = best_of_n_coordinator(config)
        .comparison_matrix_in_repo(&repo_str, &req.race_id)
        .map_err(command_error_to_rpc)?;
    serde_json::to_value(matrix).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_best_of_n_verify(params: Value, config: &DaemonConfig) -> Result<Value, RpcError> {
    let req: BestOfNCandidateParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let matrix = best_of_n_coordinator(config)
        .verify_candidate_in_repo(&repo_str, &req.race_id, &req.candidate_id)
        .map_err(command_error_to_rpc)?;
    serde_json::to_value(matrix).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_best_of_n_promote(params: Value, config: &DaemonConfig) -> Result<Value, RpcError> {
    let req: BestOfNPromoteParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let coord = best_of_n_coordinator(config);
    let (expected_repo, _) = coord
        .hydrate_and_verify_ownership(&repo_str, &req.race_id)
        .map_err(command_error_to_rpc)?;
    crate::repository_trust::require(&expected_repo).map_err(command_error_to_rpc)?;
    let mut gate = |argv: &GateArgv<'_>| harness_policy_gate(&expected_repo, argv);
    let report = coord
        .promote_winner(
            &req.race_id,
            &req.candidate_id,
            req.target_branch.as_deref(),
            req.squash.unwrap_or(false),
            req.require_ci_pass.unwrap_or(true),
            &mut gate,
        )
        .map_err(command_error_to_rpc)?;
    let updated = coord.get_race(&req.race_id).map_err(command_error_to_rpc)?;
    let reply = BestOfNPromoteResponse {
        race: updated.to_view(),
        report,
    };
    serde_json::to_value(reply).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_best_of_n_cancel(params: Value, config: &DaemonConfig) -> Result<Value, RpcError> {
    let req: BestOfNRaceParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let updated = best_of_n_coordinator(config)
        .cancel_race_in_repo(&repo_str, &req.race_id)
        .map_err(command_error_to_rpc)?;
    serde_json::to_value(updated.to_view()).map_err(|e| RpcError::internal(e.to_string()))
}

fn handle_best_of_n_record_run(params: Value, config: &DaemonConfig) -> Result<Value, RpcError> {
    let req: BestOfNRecordRunParams = parse_required_params(params)?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let repo_str = canonical.to_string_lossy().into_owned();
    let updated = best_of_n_coordinator(config)
        .record_candidate_run_in_repo(
            &repo_str,
            &req.race_id,
            &req.candidate_id,
            req.duration_ms,
            req.cost_usd,
            req.error,
        )
        .map_err(command_error_to_rpc)?;
    serde_json::to_value(updated.to_view()).map_err(|e| RpcError::internal(e.to_string()))
}

#[cfg(unix)]
fn handle_ptyd_list_sessions(config: &DaemonConfig, timeout: Duration) -> Result<Value, RpcError> {
    use crate::daemon::ptyd_handoff::connect_and_hello_once;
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
