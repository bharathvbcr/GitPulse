//! Remote control plane host modules for `wayloded --relay`.
//!
//! All Noise `IK` E2EE, 1024-bit sliding replay windows, Ed25519 WS signing,
//! `DeviceCertificate` v2, `SignedRevocationList`, hardware P-256 approval &
//! steering verification, and canonical JSON hashing delegate strictly to the
//! single audited `waylode-protocol` crate (Opus R1/M4/#31).

pub mod cli;
pub mod codex_app_server;
pub mod commands;
pub mod config;
pub mod control_socket;
pub mod manvi_tickets;
pub mod pty_gate;
pub mod ptyd_handoff;
pub mod qr;
pub mod revocations;
pub mod tunnel;

#[cfg(test)]
mod tests;

use crate::alerts::approval_broker::{
    ApprovalBroker, DefaultPresenceProvider, TrustedApprovalKeyStore,
};
use crate::alerts::control_plane::{
    ControlPlaneLock, ControlPlaneOwnerMode, ControlPlaneService, InProcessControlPlane,
};
use cli::{load_paired_devices, load_persisted_revocation_list};
use codex_app_server::CodexAppServerClient;
use config::{
    acquire_relay_lock, discover_trusted_repositories, evaluate_relay_gate, EffectiveRelayConfig,
    KeychainStatus, RemoteControlConfig, EXIT_CODE_FREE_OR_DISABLED,
};
use control_socket::{
    serve_control_socket, RelayControlRequest, RelayControlResponse, RelayDaemonLiveStatus,
};
use manvi_tickets::ManviTicketBridge;
use pty_gate::PtyInputGate;
use ptyd_handoff::PtydHandoffCoordinator;
use revocations::{
    PlatformTrustAnchor, RevocationCache, TrustAnchorError, TrustAnchorProvider,
    DEFAULT_REVOCATION_STALE_TTL,
};
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, watch};
use tunnel::{
    now_unix_ms, now_unix_secs, run_host_tunnel_once, write_remote_approval_state,
    HostNoiseManager, HostTunnelParams, InboxSnapshotProvider, ReconnectBackoff, RelayWireMessage,
    RemoteApprovalState, SteeringIngressGate, TunnelSessionEnd,
};
use waylode_protocol::wire::{
    ApprovalChannel, ApprovalTicket, ControlPlaneEvent, FrameClass, SessionSnapshot,
    SteeringConfirmResp, SteeringDeliveryMode, SteeringPreviewResp, SteeringStatus,
};

/// Structured NDJSON status report emitted by `wayloded --relay` on startup
/// or `--once` health probe.
#[derive(Debug, Clone, Serialize)]
pub struct RelayStartupReport {
    pub mode: &'static str,
    pub tier: &'static str,
    pub relay_url: String,
    pub org_id: Option<String>,
    pub trusted_repos: usize,
    pub skipped_untrusted_repos: usize,
    pub keychain_status: KeychainStatus,
    pub pty_input_entitled: bool,
    pub status: String,
}

/// Production entrypoint for `wayloded --relay`.
///
/// Always enforces:
/// 1. **Hard Free/Local Invariant:** checks [`evaluate_relay_gate`] BEFORE
///    acquiring any lock or opening any Unix/network socket; exits **`4`** on
///    `free` tier or when `remote_control_enabled == false`.
/// 2. **Production Trust Anchor Invariant (Opus #15 & #31):** loads the
///    OS-backed [`PlatformTrustAnchor`] (macOS Data Protection Keychain Access
///    Group / Linux Secret Service) and NEVER falls back to an in-memory or
///    agent-writable file anchor. If no real platform trust anchor is
///    provisioned or the Keychain is locked, refuses with exit **`4`** and
///    emits `trust_anchor_unavailable` / `keychain_locked`.
pub fn run_relay_mode(
    config_dir: &Path,
    once: bool,
    pinned_org_key: Option<&ed25519_dalek::VerifyingKey>,
) -> i32 {
    let cfg = match RemoteControlConfig::load_from_dir(config_dir) {
        Ok(cfg) => cfg,
        Err(err) => {
            log::error!(target: "wayloded", "failed to load remote-control config: {err}");
            return 1;
        }
    };

    let effective: EffectiveRelayConfig =
        match evaluate_relay_gate(&cfg, pinned_org_key, now_unix_secs()) {
            Ok(effective) => effective,
            Err(refusal) => {
                log::error!(target: "wayloded", "{refusal}");
                return refusal.exit_code();
            }
        };

    // Production trust anchor ONLY — never falls back to an in-memory anchor!
    let platform_trust = PlatformTrustAnchor::new(&effective.keychain_access_group);
    run_relay_with_trust_anchor(config_dir, once, &effective, &platform_trust)
}

/// Core relay lifecycle parameterized over [`TrustAnchorProvider`].
///
/// Production [`run_relay_mode`] always supplies [`PlatformTrustAnchor`]; tests
/// may call this directly with a mock anchor to exercise the post-anchor path
/// without weakening production's fail-closed `PlatformTrustAnchor` requirement.
pub fn run_relay_with_trust_anchor(
    config_dir: &Path,
    once: bool,
    effective: &EffectiveRelayConfig,
    trust: &dyn TrustAnchorProvider,
) -> i32 {
    if let Err(err) = trust.verify_ready() {
        let code_reason = match &err {
            TrustAnchorError::KeychainLocked(reason) => format!("keychain_locked: {reason}"),
            TrustAnchorError::Unavailable(reason) => format!("trust_anchor_unavailable: {reason}"),
            TrustAnchorError::InvalidKeyMaterial(reason) => {
                format!("trust_anchor_unavailable: {reason}")
            }
        };
        log::error!(target: "wayloded", "refusing --relay startup: {code_reason}");
        let _ = write_remote_approval_state(
            config_dir,
            &RemoteApprovalState::ReleasedToNative {
                reason: code_reason,
                updated_at_ms: now_unix_ms(),
            },
        );
        return EXIT_CODE_FREE_OR_DISABLED;
    }

    let lock_dir = config_dir.join("wayloded");
    let _relay_lock = match acquire_relay_lock(&lock_dir, env!("CARGO_PKG_VERSION")) {
        crate::daemon_lock::Acquire::Held(lock) => lock,
        crate::daemon_lock::Acquire::Occupied(owner) => {
            log::error!(
                target: "wayloded",
                "another wayloded --relay already runs for this profile (pid {}, version {}); not starting a second",
                owner.pid.map_or("unknown".into(), |pid| pid.to_string()),
                owner.version.as_deref().unwrap_or("unknown"),
            );
            return 3;
        }
        crate::daemon_lock::Acquire::Unavailable(reason) => {
            log::error!(target: "wayloded", "the relay daemon lock could not be taken: {reason}");
            return 1;
        }
    };

    let keychain_status = trust.keychain_status();
    let discovery = discover_trusted_repositories(&effective.workspace_roots);
    let report = RelayStartupReport {
        mode: "relay",
        tier: effective.tier.as_str(),
        relay_url: effective.relay_url.clone(),
        org_id: effective.org_id.clone(),
        trusted_repos: discovery.trusted.len(),
        skipped_untrusted_repos: discovery.skipped_untrusted.len(),
        keychain_status,
        pty_input_entitled: effective.pty_input_entitled,
        status: "ready".into(),
    };

    if let Ok(line) = serde_json::to_string(&report) {
        println!("{line}");
    }

    if once {
        return 0;
    }

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            log::error!(target: "wayloded", "failed to start relay async runtime: {err}");
            return 1;
        }
    };

    let exit_code = rt.block_on(run_relay_supervisor(config_dir, effective, trust));
    let _ = write_remote_approval_state(
        config_dir,
        &RemoteApprovalState::ReleasedToNative {
            reason: "daemon_stopped".into(),
            updated_at_ms: now_unix_ms(),
        },
    );
    exit_code
}

/// Shared runtime status updated by the supervisor loop and read by `relay-control.sock`.
#[derive(Default)]
struct SupervisorRuntimeState {
    tunnel_connected: bool,
    last_error: Option<String>,
}

/// Snapshot provider bridging `ControlPlaneService` (when owned by the daemon)
/// to `run_host_tunnel_once`'s `InboxSnapshotProvider`.
struct DaemonInboxSnapshotProvider {
    control_plane: Option<Arc<InProcessControlPlane>>,
}

impl InboxSnapshotProvider for DaemonInboxSnapshotProvider {
    fn open_approvals(&self) -> Vec<ApprovalTicket> {
        let Some(cp) = &self.control_plane else {
            return Vec::new();
        };
        cp.pending_approvals()
            .unwrap_or_default()
            .into_iter()
            .map(|summary| ApprovalTicket {
                ticket_id: summary.ticket_id,
                host_id: summary.host_id,
                session_id: summary.session_id,
                dedup_key: summary.dedup_key,
                harness: "claude".into(),
                channel: ApprovalChannel::PresenceGatedHook,
                tool_name: summary.tool_name,
                tool_input: serde_json::from_str(&summary.canonical_input)
                    .unwrap_or(serde_json::Value::Null),
                cwd: summary.cwd,
                input_sha256: summary.input_sha256,
                summary: Some(summary.tool_summary),
                repo_label: None,
                issued_at: summary.issued_at,
                expires_at: summary.expires_at,
            })
            .collect()
    }

    fn sessions(&self) -> Vec<SessionSnapshot> {
        Vec::new()
    }
}

fn derive_default_host_id(identity_pub: &[u8; 32]) -> String {
    let hex: String = identity_pub[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("host-{hex}")
}

async fn wait_for_termination_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                match sigterm.as_mut() {
                    Some(s) => { let _ = s.recv().await; }
                    None => std::future::pending::<()>().await,
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Full Tokio supervisor loop for `wayloded --relay`.
///
/// Wires:
/// - `RevocationCache` (loaded from OS trust anchor + persisted `revocation-list.json`)
/// - `HostNoiseManager` (preloaded with verified `paired-devices.json`)
/// - `ControlPlaneService` (`InProcessControlPlane` when `control-plane.lock` is free)
/// - `PtydHandoffCoordinator`, `PtyInputGate`, `ManviTicketBridge`,
///   `SteeringIngressGate`, and `CodexAppServerClient` registry
/// - Private `0600` `relay-control.sock` server for in-memory PTY leases & live revocations
/// - `run_host_tunnel_once` reconnect loop with `ReconnectBackoff`
pub async fn run_relay_supervisor(
    config_dir: &Path,
    effective: &EffectiveRelayConfig,
    trust: &dyn TrustAnchorProvider,
) -> i32 {
    let identity_pub = match trust.pinned_identity_key_ed25519() {
        Ok(pk) => pk,
        Err(err) => {
            log::error!(target: "wayloded", "trust anchor identity key unavailable: {err}");
            return EXIT_CODE_FREE_OR_DISABLED;
        }
    };

    let host_device_id = effective
        .host_device_id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| derive_default_host_id(&identity_pub));

    // 1. Initialize fail-closed RevocationCache from OS trust anchor + persisted list.
    let mut rev_cache =
        match RevocationCache::from_trust_anchor(trust, DEFAULT_REVOCATION_STALE_TTL) {
            Ok(cache) => cache,
            Err(err) => {
                log::error!(target: "wayloded", "failed to initialize RevocationCache: {err}");
                return EXIT_CODE_FREE_OR_DISABLED;
            }
        };
    if let Ok(Some(persisted_list)) = load_persisted_revocation_list(config_dir) {
        if let Err(err) = rev_cache.update(persisted_list, now_unix_secs()) {
            log::warn!(
                target: "wayloded",
                "persisted revocation list rejected ({err}); cache remains stale until refreshed"
            );
        }
    }
    let revocations = Arc::new(Mutex::new(rev_cache));

    // 2. Initialize HostNoiseManager and preload verified paired mobile certificates.
    let mut mgr = HostNoiseManager::new(&host_device_id, 1);
    if let Ok(certs) = load_paired_devices(config_dir) {
        let rev_guard = revocations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = now_unix_secs();
        for cert in certs {
            if rev_guard.verify_device_certificate(&cert, now).is_ok() {
                mgr.register_device_cert(cert);
            }
        }
    }
    let noise_mgr = Arc::new(Mutex::new(mgr));

    // 3. Host bridges: ControlPlaneService, PtydHandoffCoordinator, PtyInputGate,
    //    ManviTicketBridge, SteeringIngressGate, CodexAppServerClient registry.
    let broker_sock = config_dir.join("approval-broker.sock");
    let control_plane: Option<Arc<InProcessControlPlane>> = match ControlPlaneLock::try_acquire(
        config_dir,
        ControlPlaneOwnerMode::Daemon,
        &broker_sock,
    ) {
        Ok(Some(lock)) => {
            let mailbox_root = config_dir.join("wayloded").join("mailbox");
            let broker = Arc::new(ApprovalBroker::new(
                &host_device_id,
                mailbox_root,
                Arc::new(DefaultPresenceProvider),
                Arc::new(TrustedApprovalKeyStore::new()),
            ));
            Some(Arc::new(InProcessControlPlane::new(lock, broker, None)))
        }
        Ok(None) => {
            log::info!(
                target: "wayloded",
                "control-plane.lock held by Desktop; relay daemon running in cooperative mode"
            );
            None
        }
        Err(err) => {
            log::warn!(target: "wayloded", "could not acquire control-plane.lock: {err}");
            None
        }
    };

    let ptyd_handoff = Arc::new(PtydHandoffCoordinator::new());
    let pty_gate = Arc::new(PtyInputGate::new(
        &host_device_id,
        effective.pty_input_entitled,
        effective.remote_approval_policy,
    ));
    let manvi_bridge = Arc::new(ManviTicketBridge::new(
        &host_device_id,
        effective.remote_approval_policy,
    ));
    let steering_gate = Arc::new(SteeringIngressGate::new(&host_device_id));
    let codex_clients: Arc<Mutex<HashMap<String, CodexAppServerClient>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let runtime_state = Arc::new(Mutex::new(SupervisorRuntimeState::default()));

    // Keep references alive for the full supervisor lifecycle.
    let _ptyd_ref = Arc::clone(&ptyd_handoff);
    let _codex_ref = Arc::clone(&codex_clients);

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (inbound_tx, mut inbound_rx) = mpsc::channel::<(String, ControlPlaneEvent)>(256);
    let (outbound_tx, mut outbound_rx) = mpsc::channel::<RelayWireMessage>(256);

    // 4. Spawn private 0600 local control socket server (`relay-control.sock`).
    let ctrl_config_dir = config_dir.to_path_buf();
    let ctrl_shutdown_rx = shutdown_rx.clone();
    let ctrl_shutdown_tx = shutdown_tx.clone();
    let ctrl_revocations = Arc::clone(&revocations);
    let ctrl_noise_mgr = Arc::clone(&noise_mgr);
    let ctrl_pty_gate = Arc::clone(&pty_gate);
    let ctrl_runtime_state = Arc::clone(&runtime_state);
    let ctrl_outbound_tx = outbound_tx.clone();
    let ctrl_host_id = host_device_id.clone();
    let ctrl_relay_url = effective.relay_url.clone();
    let ctrl_tier = effective.tier.as_str().to_string();
    let ctrl_pty_entitled = effective.pty_input_entitled;
    let ctrl_access_group = effective.keychain_access_group.clone();

    let control_task = tokio::spawn(async move {
        let res = serve_control_socket(ctrl_config_dir, ctrl_shutdown_rx, move |req| match req {
            RelayControlRequest::Status => {
                let now = now_unix_secs();
                let (rev_version, rev_stale) = {
                    let guard = ctrl_revocations
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    (guard.current_version(), guard.is_stale(now))
                };
                let (host_epoch, active_sessions, paired_count) = {
                    let guard = ctrl_noise_mgr
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    (
                        guard.host_epoch(),
                        guard.active_session_count(),
                        guard.known_certs().len(),
                    )
                };
                let (tunnel_connected, last_error) = {
                    let guard = ctrl_runtime_state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    (guard.tunnel_connected, guard.last_error.clone())
                };
                let active_pty_leases = ctrl_pty_gate.active_consent_count(now);
                let keychain_status = config::probe_keychain_status(&ctrl_access_group);
                RelayControlResponse::Status(RelayDaemonLiveStatus {
                    daemon_pid: std::process::id(),
                    host_device_id: ctrl_host_id.clone(),
                    host_epoch,
                    relay_url: ctrl_relay_url.clone(),
                    tier: ctrl_tier.clone(),
                    tunnel_connected,
                    active_mobile_sessions: active_sessions,
                    paired_devices_count: paired_count,
                    revocation_version: rev_version,
                    revocation_stale: rev_stale,
                    active_pty_leases,
                    pty_input_entitled: ctrl_pty_entitled,
                    keychain_status,
                    last_error,
                })
            }
            RelayControlRequest::GrantPty {
                session_id,
                mobile_device_id,
                ttl_secs,
            } => {
                let now = now_unix_secs();
                match ctrl_pty_gate.grant_desktop_consent(
                    &session_id,
                    &mobile_device_id,
                    ttl_secs,
                    now,
                ) {
                    Ok(token) => RelayControlResponse::PtyGranted { token },
                    Err(e) => RelayControlResponse::Error {
                        message: e.to_string(),
                    },
                }
            }
            RelayControlRequest::RevokeDevice { device_id, list } => {
                let now = now_unix_secs();
                let mut rev = ctrl_revocations
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Err(err) = rev.update(list.clone(), now) {
                    return RelayControlResponse::Error {
                        message: format!("failed to apply revocation list: {err}"),
                    };
                }
                let revocation_version = rev.current_version();
                let evicted = {
                    let mut mgr = ctrl_noise_mgr
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let evicted = mgr.evict_revoked(&rev);
                    // Broadcast updated revocation list to remaining paired mobile peers.
                    let update_event = ControlPlaneEvent::RevocationListUpdate { list };
                    if let Ok(frames) = mgr.broadcast_event(FrameClass::Control, 300, &update_event)
                    {
                        for frame in frames {
                            let _ = ctrl_outbound_tx.try_send(RelayWireMessage::Frame(frame));
                        }
                    }
                    evicted.len()
                };
                ctrl_pty_gate.revoke_device(&device_id);
                RelayControlResponse::DeviceRevoked {
                    device_id,
                    revocation_version,
                    evicted_sessions: evicted,
                }
            }
            RelayControlRequest::EnrollCert { cert } => {
                let now = now_unix_secs();
                let rev = ctrl_revocations
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Err(err) = rev.verify_device_certificate(&cert, now) {
                    return RelayControlResponse::Error {
                        message: format!("certificate verification failed: {err}"),
                    };
                }
                let device_id = cert.device_id.clone();
                let mut mgr = ctrl_noise_mgr
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                mgr.register_device_cert(cert);
                RelayControlResponse::CertEnrolled { device_id }
            }
            RelayControlRequest::Shutdown => {
                let _ = ctrl_shutdown_tx.send(true);
                RelayControlResponse::Ack
            }
        })
        .await;
        if let Err(err) = res {
            log::warn!(target: "wayloded", "relay control socket stopped: {err}");
        }
    });

    // 5. Spawn inbound control-plane event dispatcher.
    let disp_noise_mgr = Arc::clone(&noise_mgr);
    let disp_revocations = Arc::clone(&revocations);
    let disp_control_plane = control_plane.clone();
    let disp_steering_gate = Arc::clone(&steering_gate);
    let disp_manvi = Arc::clone(&manvi_bridge);
    let disp_pty_gate = Arc::clone(&pty_gate);
    let disp_outbound_tx = outbound_tx.clone();

    let dispatcher_task = tokio::spawn(async move {
        let mut previews: HashMap<String, (String, String, String)> = HashMap::new();
        while let Some((from_device, event)) = inbound_rx.recv().await {
            match event {
                ControlPlaneEvent::Ping { ts_ms } => {
                    let pong = ControlPlaneEvent::Pong { ts_ms };
                    let frame = {
                        let mut mgr = disp_noise_mgr
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        mgr.encrypt_for_peer(&from_device, FrameClass::Control, 60, &pong)
                            .ok()
                    };
                    if let Some(f) = frame {
                        let _ = disp_outbound_tx.send(RelayWireMessage::Frame(f)).await;
                    }
                }
                ControlPlaneEvent::ApprovalDecide { decision } => {
                    if let Some(cp) = &disp_control_plane {
                        let _ = cp.resolve_approval_signed(&decision);
                    }
                    let _ = &disp_manvi;
                }
                ControlPlaneEvent::SteeringPreviewReq { req } => {
                    let route = "mailbox".to_string();
                    previews.insert(
                        req.request_id.clone(),
                        (req.session_key.clone(), req.text.clone(), route.clone()),
                    );
                    let resp = ControlPlaneEvent::SteeringPreviewResp {
                        resp: SteeringPreviewResp {
                            request_id: req.request_id,
                            session_key: req.session_key,
                            expect_route: route,
                            delivery_mode: SteeringDeliveryMode::QueuedNextTurn,
                            queued_ttl_sec: Some(7200),
                            confirm_token: None,
                            warning: None,
                        },
                    };
                    let frame = {
                        let mut mgr = disp_noise_mgr
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        mgr.encrypt_for_peer(&from_device, FrameClass::Control, 120, &resp)
                            .ok()
                    };
                    if let Some(f) = frame {
                        let _ = disp_outbound_tx.send(RelayWireMessage::Frame(f)).await;
                    }
                }
                ControlPlaneEvent::SteeringConfirmReq { req } => {
                    let now = now_unix_secs();
                    let cert = {
                        let mgr = disp_noise_mgr
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        mgr.known_cert(&from_device).cloned()
                    };
                    let preview = previews.remove(&req.request_id);
                    let accepted =
                        if let (Some(cert), Some((session_key, text, route)), Some(signed)) =
                            (cert, preview, req.signed.as_ref())
                        {
                            let rev = disp_revocations
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            match disp_steering_gate.verify_strict(
                                signed,
                                &text,
                                &session_key,
                                &req.request_id,
                                &route,
                                &cert,
                                &rev,
                                now,
                            ) {
                                Ok(tunnel::SteeringIngressVerdict::HumanConfirmed { .. }) => {
                                    if let Some(cp) = &disp_control_plane {
                                        let _ = cp.record_human_issuance(
                                            &session_key,
                                            &req.request_id,
                                            &text,
                                            now_unix_ms() as u64,
                                        );
                                    }
                                    true
                                }
                                _ => false,
                            }
                        } else {
                            false
                        };
                    let resp = ControlPlaneEvent::SteeringConfirmResp {
                        resp: SteeringConfirmResp {
                            request_id: req.request_id,
                            session_key: req.session_key,
                            status: if accepted {
                                SteeringStatus::Queued
                            } else {
                                SteeringStatus::Rejected
                            },
                            route_used: if accepted {
                                Some(req.expect_route)
                            } else {
                                None
                            },
                            expires_at: if accepted { Some(now + 7200) } else { None },
                            reason: if accepted {
                                None
                            } else {
                                Some("steering confirmation verification failed".into())
                            },
                        },
                    };
                    let frame = {
                        let mut mgr = disp_noise_mgr
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        mgr.encrypt_for_peer(&from_device, FrameClass::Control, 120, &resp)
                            .ok()
                    };
                    if let Some(f) = frame {
                        let _ = disp_outbound_tx.send(RelayWireMessage::Frame(f)).await;
                    }
                }
                ControlPlaneEvent::PtyInput {
                    session_key,
                    consent_grant_id,
                    ..
                } => {
                    let now = now_unix_secs();
                    if !disp_pty_gate.has_active_consent(
                        &session_key,
                        &from_device,
                        &consent_grant_id,
                        now,
                    ) {
                        log::warn!(
                            target: "wayloded",
                            "refused unconsented pty_input from '{}' for session '{}'",
                            from_device,
                            session_key
                        );
                    }
                }
                _ => {}
            }
        }
    });

    // 6. Spawn OS termination signal watcher (SIGINT / SIGTERM).
    let sig_shutdown_tx = shutdown_tx.clone();
    let signal_task = tokio::spawn(async move {
        wait_for_termination_signal().await;
        let _ = sig_shutdown_tx.send(true);
    });

    // 7. Outer reconnect supervisor loop wrapping `run_host_tunnel_once` with `ReconnectBackoff`.
    let snapshot_provider = DaemonInboxSnapshotProvider {
        control_plane: control_plane.clone(),
    };
    let mut backoff = ReconnectBackoff::default();
    let mut loop_shutdown_rx = shutdown_rx.clone();
    let mut exit_code = 0;

    loop {
        if *loop_shutdown_rx.borrow() {
            break;
        }

        let current_epoch = noise_mgr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .host_epoch();
        let params = HostTunnelParams {
            relay_url: effective.relay_url.clone(),
            host_device_id: host_device_id.clone(),
            state_dir: config_dir.to_path_buf(),
            after_epoch: current_epoch,
            after_seq: 0,
        };

        {
            let mut st = runtime_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.tunnel_connected = true;
            st.last_error = None;
        }
        if let Some(cp) = &control_plane {
            let _ = cp.set_remote_approval_active(true);
        }

        let outcome = run_host_tunnel_once(
            &params,
            trust,
            &revocations,
            &noise_mgr,
            &snapshot_provider,
            Some(&inbound_tx),
            Some(&mut outbound_rx),
            loop_shutdown_rx.clone(),
        )
        .await;

        {
            let mut st = runtime_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.tunnel_connected = false;
        }
        if let Some(cp) = &control_plane {
            let _ = cp.set_remote_approval_active(false);
        }

        match outcome {
            TunnelSessionEnd::Shutdown => {
                break;
            }
            TunnelSessionEnd::RevokedOrDowngraded(reason) => {
                if let Some(cp) = &control_plane {
                    let _ = cp.release_all_holds(&reason);
                }
                {
                    let mut st = runtime_state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.last_error = Some(format!("revoked_or_downgraded: {reason}"));
                }
                log::warn!(
                    target: "wayloded",
                    "relay closed with 4003 ({reason}); exiting and releasing holds to native"
                );
                exit_code = EXIT_CODE_FREE_OR_DISABLED;
                break;
            }
            TunnelSessionEnd::KeychainLocked(reason) => {
                if let Some(cp) = &control_plane {
                    let _ = cp.release_all_holds(&reason);
                }
                {
                    let mut st = runtime_state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.last_error = Some(format!("keychain_locked: {reason}"));
                }
                log::warn!(target: "wayloded", "keychain locked ({reason}); retrying with backoff");
            }
            TunnelSessionEnd::RevocationStale => {
                if let Some(cp) = &control_plane {
                    let _ = cp.release_all_holds("revocation_list_stale");
                }
                // Re-read persisted revocation-list.json in case CLI refreshed it.
                if let Ok(Some(list)) = load_persisted_revocation_list(config_dir) {
                    let mut rev = revocations
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let _ = rev.update(list, now_unix_secs());
                }
                {
                    let mut st = runtime_state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.last_error = Some("revocation_list_stale".into());
                }
                log::warn!(target: "wayloded", "revocation cache stale; retrying with backoff");
            }
            TunnelSessionEnd::GoingAway(reason) => {
                {
                    let mut mgr = noise_mgr
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let _ = mgr.advance_epoch();
                }
                {
                    let mut st = runtime_state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.last_error = Some(format!("going_away: {reason}"));
                }
                log::info!(target: "wayloded", "relay going away ({reason}); reconnecting with backoff");
            }
            TunnelSessionEnd::TransportError(err) => {
                {
                    let mut mgr = noise_mgr
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let _ = mgr.advance_epoch();
                }
                {
                    let mut st = runtime_state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.last_error = Some(err.clone());
                }
                log::warn!(target: "wayloded", "relay tunnel transport error ({err}); reconnecting");
            }
        }

        let delay = backoff.next_delay();
        tokio::select! {
            _ = loop_shutdown_rx.changed() => {
                if *loop_shutdown_rx.borrow() {
                    break;
                }
            }
            _ = tokio::time::sleep(delay) => {}
        }
    }

    let _ = shutdown_tx.send(true);
    drop(inbound_tx);
    signal_task.abort();
    let _ = control_task.await;
    let _ = dispatcher_task.await;
    exit_code
}
