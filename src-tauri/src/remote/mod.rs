//! Remote control plane host modules for `wayloded --relay`.
//!
//! All Noise `IK` E2EE, 1024-bit sliding replay windows, Ed25519 WS signing,
//! `DeviceCertificate` v2, `SignedRevocationList`, hardware P-256 approval &
//! steering verification, and canonical JSON hashing delegate strictly to the
//! single audited `waylode-protocol` crate (Opus R1/M4/#31).

pub mod codex_app_server;
pub mod commands;
pub mod config;
pub mod control_socket;
pub mod manvi_tickets;
pub mod pty_gate;
pub mod ptyd_handoff;
pub mod revocations;
pub mod tunnel;

#[cfg(test)]
mod tests;

#[cfg(unix)]
use crate::alerts::approval_broker::ApprovalBrokerServer;
use crate::alerts::approval_broker::{
    ApprovalBroker, DefaultPresenceProvider, TrustedApprovalKeyStore,
    SOCKET_NAME as BROKER_SOCKET_NAME,
};
#[cfg(unix)]
use crate::alerts::control_plane::SocketControlPlaneClient;
use crate::alerts::control_plane::{
    ControlPlaneLock, ControlPlaneOwnerMode, ControlPlaneService, InProcessControlPlane,
};
use crate::remote::codex_app_server::CodexAppServerClient;
use crate::remote::commands::{
    derive_host_id, load_paired_devices, load_persisted_revocation_list,
};
use crate::remote::config::{
    acquire_relay_lock, discover_trusted_repositories, evaluate_relay_gate, EffectiveRelayConfig,
    KeychainStatus, RemoteControlConfig, EXIT_CODE_FREE_OR_DISABLED,
};
#[cfg(unix)]
use crate::remote::control_socket::{RelayControlRequest, RelayControlResponse};
use crate::remote::manvi_tickets::{ManviDecisionOutcome, ManviMobileDecision, ManviTicketBridge};
use crate::remote::pty_gate::PtyInputGate;
#[cfg(unix)]
use crate::remote::ptyd_handoff::PtydHandoffCoordinator;
use crate::remote::revocations::{
    PlatformTrustAnchor, RevocationCache, SignedRevocationList, TrustAnchorError,
    TrustAnchorProvider, DEFAULT_REVOCATION_STALE_TTL,
};
use crate::remote::tunnel::{
    now_unix_ms, now_unix_secs, relay_tls_client_config, run_supervised_tunnel_loop,
    sign_relay_request, verify_approval_decision, write_remote_approval_state, ApprovalChannel,
    ApprovalOutcome, ApprovalResolvedEvent, ApprovalTicket, ControlPlaneEvent, FrameClass,
    HostNoiseManager, HostTunnelParams, InboxSnapshotProvider, PeerCertStore, RelayWireMessage,
    RemoteApprovalState, SteeringIngressGate, SteeringIngressVerdict, TunnelSessionEnd,
};
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use waylode_protocol::wire::{
    SteeringConfirmResp, SteeringDeliveryMode, SteeringPreviewResp, SteeringStatus,
};

/// Interval for periodic `/v1/identity/revocations` refreshes (5 minutes, well
/// within the 15-minute `DEFAULT_REVOCATION_STALE_TTL`).
const REVOCATION_REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60);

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

/// Live `InboxSnapshotProvider` backed by the active `ControlPlaneService`
/// (`InProcessControlPlane` when daemon holds `control-plane.lock`, or
/// `SocketControlPlaneClient` when Desktop owns it) plus open `ManviTicketBridge`
/// tickets.
struct DaemonInboxSnapshotProvider {
    host_device_id: String,
    control_plane: Arc<Mutex<Option<Arc<dyn ControlPlaneService>>>>,
    manvi_bridge: Arc<ManviTicketBridge>,
}

impl InboxSnapshotProvider for DaemonInboxSnapshotProvider {
    fn open_approvals(&self) -> Vec<ApprovalTicket> {
        let mut tickets = Vec::new();
        let cp = self
            .control_plane
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(service) = cp {
            if let Ok(pending) = service.pending_approvals() {
                for summary in pending {
                    tickets.push(ApprovalTicket {
                        ticket_id: summary.ticket_id,
                        host_id: self.host_device_id.clone(),
                        session_id: summary.session_id.clone(),
                        dedup_key: format!("{}:{}", summary.session_id, summary.input_sha256),
                        harness: "claude".to_string(),
                        channel: ApprovalChannel::PresenceGatedHook,
                        tool_name: summary.tool_name,
                        tool_input: serde_json::Value::Null,
                        cwd: summary.cwd,
                        input_sha256: summary.input_sha256,
                        summary: Some(summary.tool_summary),
                        repo_label: None,
                        issued_at: summary.issued_at,
                        expires_at: summary.expires_at,
                    });
                }
            }
        }
        for mt in self.manvi_bridge.open_tickets() {
            tickets.push(ApprovalTicket {
                ticket_id: mt.ticket_id,
                host_id: mt.host_id,
                session_id: mt.task_id.clone(),
                dedup_key: format!("{}:{}", mt.task_id, mt.action_sha256),
                harness: "manvi".to_string(),
                channel: ApprovalChannel::ManviPolicy,
                tool_name: mt.rule,
                tool_input: serde_json::json!({
                    "repo_root": mt.repo_root,
                    "task_id": mt.task_id,
                    "target": mt.target,
                    "reason": mt.reason,
                }),
                cwd: mt.repo_root,
                input_sha256: mt.action_sha256,
                summary: Some(mt.reason),
                repo_label: None,
                issued_at: mt.created_at,
                expires_at: mt.expires_at,
            });
        }
        tickets
    }
}

/// Converts a `wss://` (or loopback-only test `ws`) relay URL to its corresponding
/// HTTPS (or loopback HTTP) base URL for `/v1/identity/revocations` refreshes.
pub(crate) fn relay_http_base_url(relay_ws_url: &str) -> Result<String, String> {
    let mut parsed =
        url::Url::parse(relay_ws_url).map_err(|e| format!("invalid relay_url: {e}"))?;
    let next_scheme = match parsed.scheme() {
        "wss" => "https",
        "ws" => {
            let is_loopback = matches!(
                parsed.host_str(),
                Some("localhost" | "127.0.0.1" | "::1" | "[::1]")
            );
            if !is_loopback {
                return Err(
                    "insecure cleartext ws scheme is only permitted for loopback test hosts"
                        .to_string(),
                );
            }
            "http"
        }
        other => return Err(format!("unsupported relay scheme {other}")),
    };
    parsed
        .set_scheme(next_scheme)
        .map_err(|()| "failed to convert relay scheme to http(s)".to_string())?;
    parsed.set_path("");
    parsed.set_query(None);
    parsed.set_fragment(None);
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

/// Fetches the latest `SignedRevocationList` from `<relay_http_base>/v1/identity/revocations`
/// using Ed25519 request signing via `waylode-protocol`.
pub(crate) async fn fetch_signed_revocation_list(
    relay_ws_url: &str,
    host_device_id: &str,
    ed25519_seed: &[u8; 32],
) -> Result<SignedRevocationList, String> {
    let base = relay_http_base_url(relay_ws_url)?;
    let request_uri = "/v1/identity/revocations";
    let full_url = format!("{base}{request_uri}");
    let headers = sign_relay_request(
        host_device_id,
        ed25519_seed,
        "GET",
        request_uri,
        now_unix_ms(),
        &[],
    )
    .map_err(|e| format!("sign revocation refresh: {e}"))?;

    let tls = relay_tls_client_config()?;
    let client = reqwest::Client::builder()
        .use_preconfigured_tls((*tls).clone())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| format!("build revocation HTTP client: {e}"))?;

    let mut req = client.get(&full_url);
    for (name, val) in headers.pairs() {
        req = req.header(name, val);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("GET {request_uri} failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("GET {request_uri} returned HTTP {}", resp.status()));
    }
    let body = resp
        .bytes()
        .await
        .map_err(|e| format!("read {request_uri} body: {e}"))?;
    serde_json::from_slice(&body).map_err(|e| format!("parse SignedRevocationList: {e}"))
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

    let host_device_id = derive_host_id();
    let mut rev_cache =
        match RevocationCache::from_trust_anchor(trust, DEFAULT_REVOCATION_STALE_TTL) {
            Ok(c) => c,
            Err(err) => {
                log::error!(target: "wayloded", "failed to initialize RevocationCache: {err}");
                return EXIT_CODE_FREE_OR_DISABLED;
            }
        };
    if let Some(persisted) = load_persisted_revocation_list(config_dir) {
        let _ = rev_cache.update(persisted, now_unix_secs());
    }
    let revocations = Arc::new(Mutex::new(rev_cache));

    let noise_mgr = Arc::new(Mutex::new(HostNoiseManager::new(host_device_id.clone(), 1)));
    let peer_certs: PeerCertStore = Arc::new(Mutex::new(
        load_paired_devices(config_dir)
            .into_iter()
            .filter(|d| !d.revoked)
            .map(|d| (d.device_id, d.certificate))
            .collect(),
    ));

    // Acquire `control-plane.lock` when Desktop is absent; otherwise consume
    // read-only state over `SocketControlPlaneClient` without competing.
    let broker_socket = config_dir.join(BROKER_SOCKET_NAME);
    #[cfg(unix)]
    let mut _broker_server: Option<ApprovalBrokerServer> = None;
    #[cfg(unix)]
    let owns_control_plane: bool;
    let control_plane_service: Option<Arc<dyn ControlPlaneService>> =
        match ControlPlaneLock::try_acquire(
            config_dir,
            ControlPlaneOwnerMode::Daemon,
            &broker_socket,
        ) {
            Ok(Some(lock)) => {
                #[cfg(unix)]
                {
                    owns_control_plane = true;
                }
                let presence = Arc::new(DefaultPresenceProvider);
                let keys = Arc::new(TrustedApprovalKeyStore::new());
                if let Ok(id_pub) = trust.pinned_identity_key_ed25519() {
                    keys.set_identity_pub_ed25519(id_pub);
                }
                let broker = Arc::new(ApprovalBroker::new(
                    host_device_id.clone(),
                    config_dir.join("agent-mailbox"),
                    presence,
                    keys,
                ));
                #[cfg(unix)]
                {
                    if let Ok(srv) =
                        ApprovalBrokerServer::bind_and_start(broker_socket.clone(), broker.clone())
                    {
                        _broker_server = Some(srv);
                    }
                }
                Some(Arc::new(InProcessControlPlane::new(lock, broker, None)))
            }
            Ok(None) => {
                #[cfg(unix)]
                {
                    owns_control_plane = false;
                }
                #[cfg(unix)]
                {
                    Some(Arc::new(SocketControlPlaneClient::new(
                        broker_socket.clone(),
                        None,
                    )))
                }
                #[cfg(not(unix))]
                {
                    None
                }
            }
            Err(err) => {
                #[cfg(unix)]
                {
                    owns_control_plane = false;
                }
                log::warn!(
                    target: "wayloded",
                    "control-plane.lock unavailable ({err}); continuing without broker ownership"
                );
                None
            }
        };
    let control_plane = Arc::new(Mutex::new(control_plane_service));

    #[cfg(unix)]
    let ptyd_handoff = Arc::new(PtydHandoffCoordinator::new());
    let pty_gate = Arc::new(PtyInputGate::new(
        host_device_id.clone(),
        effective.pty_input_entitled,
        effective.remote_approval_policy,
    ));
    let manvi_bridge = Arc::new(ManviTicketBridge::new(
        host_device_id.clone(),
        effective.remote_approval_policy,
    ));
    let steering_gate = Arc::new(SteeringIngressGate::new(host_device_id.clone()));
    let codex_clients: Arc<Mutex<HashMap<String, Arc<CodexAppServerClient>>>> =
        Arc::new(Mutex::new(HashMap::new()));

    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // Start private local control socket for Desktop IPC (`GrantPtyConsent`,
    // `RevokePtyConsent`, `ApplyRevocationList`, `RegisterPairedCert`,
    // `TakeoverPtyd`, `Shutdown`).
    #[cfg(unix)]
    let _control_server = {
        let host_id_ctl = host_device_id.clone();
        let noise_ctl = noise_mgr.clone();
        let rev_ctl = revocations.clone();
        let peers_ctl = peer_certs.clone();
        let pty_ctl = pty_gate.clone();
        let ptyd_ctl = ptyd_handoff.clone();
        let shutdown_ctl = shutdown_tx.clone();
        match control_socket::RelayControlServer::bind_and_start(config_dir, move |req| match req {
            RelayControlRequest::Status => {
                let epoch = noise_ctl
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .host_epoch();
                let rev_ver = rev_ctl
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .current_version();
                let consents = pty_ctl.list_active_consents(now_unix_secs());
                let connected_devices: Vec<String> = peers_ctl
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .keys()
                    .cloned()
                    .collect();
                RelayControlResponse::Status {
                    host_device_id: host_id_ctl.clone(),
                    host_epoch: epoch,
                    revocation_version: rev_ver,
                    connected_devices,
                    active_consents: consents,
                    owns_control_plane,
                }
            }
            RelayControlRequest::GrantPtyConsent {
                session_id,
                mobile_device_id,
                ttl_secs,
            } => match pty_ctl.grant_desktop_consent(
                session_id,
                mobile_device_id,
                ttl_secs,
                now_unix_secs(),
            ) {
                Ok(token) => RelayControlResponse::PtyConsentGranted { token },
                Err(e) => RelayControlResponse::Error {
                    message: e.to_string(),
                },
            },
            RelayControlRequest::RevokePtyConsent { token_id } => {
                RelayControlResponse::PtyConsentRevoked {
                    revoked: pty_ctl.revoke_consent(&token_id),
                }
            }
            RelayControlRequest::ListPtyConsents => RelayControlResponse::PtyConsents {
                consents: pty_ctl.list_active_consents(now_unix_secs()),
            },
            RelayControlRequest::ApplyRevocationList { list } => {
                let version = list.version;
                let revoked_ids = list.revoked_device_ids.clone();
                let update_res = rev_ctl
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .update(list, now_unix_secs());
                match update_res {
                    Ok(()) => {
                        let evicted_sessions = {
                            let rev = rev_ctl
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            noise_ctl
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .evict_revoked(&rev)
                        };
                        let mut revoked_consents = 0usize;
                        {
                            let mut peers = peers_ctl
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            for id in &revoked_ids {
                                peers.remove(id);
                                revoked_consents += pty_ctl.revoke_consents_for_device(id);
                            }
                        }
                        RelayControlResponse::RevocationApplied {
                            version,
                            evicted_sessions,
                            revoked_consents,
                        }
                    }
                    Err(e) => RelayControlResponse::Error {
                        message: format!("revocation update rejected: {e}"),
                    },
                }
            }
            RelayControlRequest::RegisterPairedCert { cert } => {
                let device_id = cert.device_id.clone();
                peers_ctl
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(device_id.clone(), cert);
                RelayControlResponse::PairedCertRegistered { device_id }
            }
            RelayControlRequest::TakeoverPtyd { req } => RelayControlResponse::TakeoverAck {
                ack: ptyd_ctl.handle_takeover(req),
            },
            RelayControlRequest::Shutdown => {
                let _ = shutdown_ctl.send(true);
                RelayControlResponse::ShuttingDown
            }
        }) {
            Ok(srv) => Some(srv),
            Err(err) => {
                log::warn!(target: "wayloded", "relay control socket unavailable: {err}");
                None
            }
        }
    };

    let params = HostTunnelParams {
        relay_url: effective.relay_url.clone(),
        host_device_id: host_device_id.clone(),
        state_dir: config_dir.to_path_buf(),
        after_epoch: 0,
        after_seq: 0,
    };

    let snapshot_provider = DaemonInboxSnapshotProvider {
        host_device_id: host_device_id.clone(),
        control_plane: control_plane.clone(),
        manvi_bridge: manvi_bridge.clone(),
    };

    let (inbound_tx, mut inbound_rx) = mpsc::channel::<(String, ControlPlaneEvent)>(128);
    let (outbound_tx, mut outbound_rx) = mpsc::channel::<RelayWireMessage>(128);

    // Signal watcher task (SIGINT / SIGTERM).
    let sig_shutdown_tx = shutdown_tx.clone();
    rt.spawn(async move {
        #[cfg(unix)]
        {
            let mut term =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = async {
                    if let Some(ref mut s) = term {
                        s.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        let _ = sig_shutdown_tx.send(true);
    });

    // Periodic `/v1/identity/revocations` refresh task.
    let refresh_relay_url = effective.relay_url.clone();
    let refresh_host_id = host_device_id.clone();
    let refresh_seed = trust.host_device_ed25519_seed().ok();
    let refresh_rev = revocations.clone();
    let refresh_noise = noise_mgr.clone();
    let refresh_pty = pty_gate.clone();
    let mut refresh_shutdown = shutdown_rx.clone();
    if let Some(seed) = refresh_seed {
        rt.spawn(async move {
            let mut ticker = tokio::time::interval(REVOCATION_REFRESH_INTERVAL);
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        match fetch_signed_revocation_list(&refresh_relay_url, &refresh_host_id, &seed).await {
                            Ok(list) => {
                                let revoked_ids = list.revoked_device_ids.clone();
                                let updated = refresh_rev
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .update(list, now_unix_secs());
                                if updated.is_ok() {
                                    let rev = refresh_rev
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    let _ = refresh_noise
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                                        .evict_revoked(&rev);
                                    drop(rev);
                                    for id in &revoked_ids {
                                        let _ = refresh_pty.revoke_consents_for_device(id);
                                    }
                                }
                            }
                            Err(err) => {
                                log::debug!(target: "wayloded", "revocation refresh skipped/failed: {err}");
                            }
                        }
                    }
                    _ = refresh_shutdown.changed() => {
                        if *refresh_shutdown.borrow() {
                            break;
                        }
                    }
                }
            }
        });
    }

    // Inbound E2EE event router bridging ApprovalBroker, ManviTicketBridge,
    // SteeringIngressGate, PtyInputGate, CodexAppServerClient, and RevocationCache.
    let router_host_id = host_device_id.clone();
    let router_rev = revocations.clone();
    let router_noise = noise_mgr.clone();
    let router_peers = peer_certs.clone();
    let router_cp = control_plane.clone();
    let router_manvi = manvi_bridge.clone();
    let router_steering = steering_gate.clone();
    let router_pty = pty_gate.clone();
    let router_codex = codex_clients.clone();
    let router_out = outbound_tx.clone();
    let mut router_shutdown = shutdown_rx.clone();
    rt.spawn(async move {
        loop {
            tokio::select! {
                _ = router_shutdown.changed() => {
                    if *router_shutdown.borrow() {
                        break;
                    }
                }
                maybe_ev = inbound_rx.recv() => {
                    let Some((from_device, event)) = maybe_ev else {
                        break;
                    };
                    let now = now_unix_secs();
                    match event {
                        ControlPlaneEvent::RevocationListUpdate { list } => {
                            let revoked_ids = list.revoked_device_ids.clone();
                            let ok = router_rev
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .update(list, now)
                                .is_ok();
                            if ok {
                                let rev = router_rev
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                let _ = router_noise
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .evict_revoked(&rev);
                                drop(rev);
                                for id in &revoked_ids {
                                    let _ = router_pty.revoke_consents_for_device(id);
                                }
                            }
                        }
                        ControlPlaneEvent::ApprovalDecide { decision } => {
                            let cert = router_peers
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .get(&from_device)
                                .cloned();
                            let resolved = if decision.ticket_id.starts_with("manvi_") {
                                if let Some(cert) = cert.as_ref() {
                                    let rev = router_rev
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    match router_manvi.apply_mobile_decision(
                                        &ManviMobileDecision {
                                            signed: decision.clone(),
                                            cache_requested: false,
                                            step_up_confirmed: true,
                                        },
                                        cert,
                                        &rev,
                                        now,
                                    ) {
                                        Ok(ManviDecisionOutcome::Granted(_)) => ApprovalResolvedEvent {
                                            ticket_id: decision.ticket_id.clone(),
                                            host_id: router_host_id.clone(),
                                            outcome: ApprovalOutcome::Applied,
                                            applied_decision: Some(decision.decision),
                                            resolved_by: Some(from_device.clone()),
                                            reason: None,
                                            resolved_at: now,
                                        },
                                        Ok(ManviDecisionOutcome::Denied { .. }) => ApprovalResolvedEvent {
                                            ticket_id: decision.ticket_id.clone(),
                                            host_id: router_host_id.clone(),
                                            outcome: ApprovalOutcome::Applied,
                                            applied_decision: Some(decision.decision),
                                            resolved_by: Some(from_device.clone()),
                                            reason: Some("denied_by_mobile".into()),
                                            resolved_at: now,
                                        },
                                        Err(err) => ApprovalResolvedEvent {
                                            ticket_id: decision.ticket_id.clone(),
                                            host_id: router_host_id.clone(),
                                            outcome: ApprovalOutcome::Rejected,
                                            applied_decision: None,
                                            resolved_by: Some(from_device.clone()),
                                            reason: Some(err.to_string()),
                                            resolved_at: now,
                                        },
                                    }
                                } else {
                                    ApprovalResolvedEvent {
                                        ticket_id: decision.ticket_id.clone(),
                                        host_id: router_host_id.clone(),
                                        outcome: ApprovalOutcome::Rejected,
                                        applied_decision: None,
                                        resolved_by: Some(from_device.clone()),
                                        reason: Some("missing paired DeviceCertificate".into()),
                                        resolved_at: now,
                                    }
                                }
                            } else if let Some(cert) = cert.as_ref() {
                                let verified = {
                                    let rev = router_rev
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    rev.enforced_policy(now).and_then(|policy| {
                                        verify_approval_decision(
                                            &decision,
                                            cert,
                                            rev.identity_pub_ed25519(),
                                            &router_host_id,
                                            &decision.ticket_id,
                                            &decision.input_sha256,
                                            policy,
                                            now,
                                        )
                                    })
                                };
                                match verified {
                                    Ok(kind) => {
                                        // Check Codex Tier 1 app-server clients first, then ApprovalBroker.
                                        let codex_client = router_codex
                                            .lock()
                                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                                            .values()
                                            .next()
                                            .cloned();
                                        let mut applied = false;
                                        if let Some(client) = codex_client {
                                            if client.resolve_approval(&decision.ticket_id, kind).await.is_ok() {
                                                applied = true;
                                            }
                                        }
                                        let mut resolve_error: Option<String> = None;
                                        if !applied {
                                            let cp = router_cp
                                                .lock()
                                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                                .clone();
                                            match cp {
                                                Some(service) => {
                                                    match service.resolve_approval_signed(&decision)
                                                    {
                                                        Ok(_) => applied = true,
                                                        Err(err) => {
                                                            resolve_error = Some(err.to_string());
                                                        }
                                                    }
                                                }
                                                None => {
                                                    resolve_error = Some(
                                                        "control-plane service unavailable".into(),
                                                    );
                                                }
                                            }
                                        }
                                        if applied {
                                            ApprovalResolvedEvent {
                                                ticket_id: decision.ticket_id.clone(),
                                                host_id: router_host_id.clone(),
                                                outcome: ApprovalOutcome::Applied,
                                                applied_decision: Some(kind),
                                                resolved_by: Some(from_device.clone()),
                                                reason: None,
                                                resolved_at: now,
                                            }
                                        } else {
                                            ApprovalResolvedEvent {
                                                ticket_id: decision.ticket_id.clone(),
                                                host_id: router_host_id.clone(),
                                                outcome: ApprovalOutcome::Rejected,
                                                applied_decision: None,
                                                resolved_by: Some(from_device.clone()),
                                                reason: resolve_error,
                                                resolved_at: now,
                                            }
                                        }
                                    }
                                    Err(err) => ApprovalResolvedEvent {
                                        ticket_id: decision.ticket_id.clone(),
                                        host_id: router_host_id.clone(),
                                        outcome: ApprovalOutcome::Rejected,
                                        applied_decision: None,
                                        resolved_by: Some(from_device.clone()),
                                        reason: Some(err.to_string()),
                                        resolved_at: now,
                                    },
                                }
                            } else {
                                ApprovalResolvedEvent {
                                    ticket_id: decision.ticket_id.clone(),
                                    host_id: router_host_id.clone(),
                                    outcome: ApprovalOutcome::Rejected,
                                    applied_decision: None,
                                    resolved_by: Some(from_device.clone()),
                                    reason: Some("missing paired DeviceCertificate".into()),
                                    resolved_at: now,
                                }
                            };
                            let ev = ControlPlaneEvent::ApprovalResolved { resolved };
                            let frames = router_noise
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .broadcast_event(FrameClass::Approval, 120, &ev);
                            if let Ok(frames) = frames {
                                for f in frames {
                                    let _ = router_out.send(RelayWireMessage::Frame(f)).await;
                                }
                            }
                        }
                        ControlPlaneEvent::SteeringPreviewReq { req } => {
                            let resp = ControlPlaneEvent::SteeringPreviewResp {
                                resp: SteeringPreviewResp {
                                    request_id: req.request_id,
                                    session_key: req.session_key,
                                    expect_route: "mailbox".to_string(),
                                    delivery_mode: SteeringDeliveryMode::QueuedNextTurn,
                                    queued_ttl_sec: Some(7200),
                                    confirm_token: None,
                                    warning: None,
                                },
                            };
                            let frames = router_noise
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .broadcast_event(FrameClass::Control, 120, &resp);
                            if let Ok(frames) = frames {
                                for f in frames {
                                    let _ = router_out.send(RelayWireMessage::Frame(f)).await;
                                }
                            }
                        }
                        ControlPlaneEvent::SteeringConfirmReq { req } => {
                            let cert = router_peers
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .get(&from_device)
                                .cloned();
                            let verdict = {
                                let rev = router_rev
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                router_steering.classify_remote_steering(
                                    req.signed.as_ref(),
                                    &req.text,
                                    &req.session_key,
                                    &req.request_id,
                                    &req.expect_route,
                                    cert.as_ref(),
                                    &rev,
                                    now,
                                )
                            };
                            let resp = match verdict {
                                SteeringIngressVerdict::HumanConfirmed { .. } => {
                                    let cp = router_cp
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                                        .clone();
                                    if let Some(service) = cp {
                                        let _ = service.record_human_issuance(
                                            &req.session_key,
                                            &req.request_id,
                                            &req.text,
                                            now_unix_ms() as u64,
                                        );
                                    }
                                    SteeringConfirmResp {
                                        request_id: req.request_id,
                                        session_key: req.session_key,
                                        status: SteeringStatus::Queued,
                                        route_used: Some(req.expect_route),
                                        expires_at: Some(now + 7200),
                                        reason: None,
                                    }
                                }
                                SteeringIngressVerdict::DowngradedToPeerAgent { reason } => {
                                    SteeringConfirmResp {
                                        request_id: req.request_id,
                                        session_key: req.session_key,
                                        status: SteeringStatus::Rejected,
                                        route_used: None,
                                        expires_at: None,
                                        reason: Some(reason),
                                    }
                                }
                            };
                            let ev = ControlPlaneEvent::SteeringConfirmResp { resp };
                            let frames = router_noise
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .broadcast_event(FrameClass::Control, 120, &ev);
                            if let Ok(frames) = frames {
                                for f in frames {
                                    let _ = router_out.send(RelayWireMessage::Frame(f)).await;
                                }
                            }
                        }
                        ControlPlaneEvent::PtyInput {
                            session_key,
                            consent_grant_id,
                            data_b64,
                        } => {
                            let rev = router_rev
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            match router_pty.authorize_tunnel_input(
                                &session_key,
                                &from_device,
                                &consent_grant_id,
                                &data_b64,
                                &rev,
                                now,
                            ) {
                                Ok(bytes) => {
                                    log::debug!(
                                        target: "wayloded",
                                        "authorized pty.input ({} bytes) from '{}'",
                                        bytes.len(),
                                        from_device
                                    );
                                }
                                Err(denial) => {
                                    log::warn!(
                                        target: "wayloded",
                                        "refused pty.input from '{}': {denial}",
                                        from_device
                                    );
                                }
                            }
                        }
                        ControlPlaneEvent::Ping { ts_ms } => {
                            let pong = ControlPlaneEvent::Pong { ts_ms };
                            let frames = router_noise
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .broadcast_event(FrameClass::Control, 30, &pong);
                            if let Ok(frames) = frames {
                                for f in frames {
                                    let _ = router_out.send(RelayWireMessage::Frame(f)).await;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    });

    // Run supervised tunnel loop with ReconnectBackoff (250ms..15s).
    let cp_for_end = control_plane.clone();
    let end = rt.block_on(run_supervised_tunnel_loop(
        &params,
        trust,
        &revocations,
        &noise_mgr,
        Some(&peer_certs),
        &snapshot_provider,
        Some(&inbound_tx),
        Some(&mut outbound_rx),
        shutdown_rx.clone(),
        move |session_end| {
            let cp = cp_for_end
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if let Some(service) = cp {
                match session_end {
                    TunnelSessionEnd::RevokedOrDowngraded(reason) => {
                        let _ = service.set_remote_approval_active(false);
                        let _ = service.release_all_holds(&format!("relay_close_4003: {reason}"));
                    }
                    TunnelSessionEnd::KeychainLocked(reason) => {
                        let _ = service.set_remote_approval_active(false);
                        let _ = service.release_all_holds(&format!("keychain_locked: {reason}"));
                    }
                    TunnelSessionEnd::RevocationStale => {
                        let _ = service.set_remote_approval_active(false);
                        let _ = service.release_all_holds("revocation_list_stale");
                    }
                    TunnelSessionEnd::Shutdown => {
                        let _ = service.set_remote_approval_active(false);
                        let _ = service.release_all_holds("daemon_shutdown");
                    }
                    TunnelSessionEnd::GoingAway(reason) => {
                        let _ = service.set_remote_approval_active(false);
                        let _ = service.release_all_holds(&format!("relay_going_away: {reason}"));
                    }
                    TunnelSessionEnd::TransportError(reason) => {
                        let _ = service.set_remote_approval_active(false);
                        let _ = service.release_all_holds(&format!("relay_disconnected: {reason}"));
                    }
                }
            }
        },
    ));

    let _ = shutdown_tx.send(true);
    let _ = write_remote_approval_state(
        config_dir,
        &RemoteApprovalState::ReleasedToNative {
            reason: match end {
                TunnelSessionEnd::RevokedOrDowngraded(r) => format!("relay_close_4003: {r}"),
                _ => "daemon_stopped".into(),
            },
            updated_at_ms: now_unix_ms(),
        },
    );
    0
}
