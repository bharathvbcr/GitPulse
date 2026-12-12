//! Remote control plane host modules for `wayloded --relay`.
//!
//! All Noise `IK` E2EE, 1024-bit sliding replay windows, Ed25519 WS signing,
//! `DeviceCertificate` v2, `SignedRevocationList`, hardware P-256 approval &
//! steering verification, and canonical JSON hashing delegate strictly to the
//! single audited `waylode-protocol` crate (Opus R1/M4/#31).

pub mod codex_app_server;
pub mod config;
#[cfg(feature = "gui")]
pub mod desktop;
pub mod manvi_tickets;
pub mod pty_gate;
pub mod ptyd_handoff;
pub mod revocations;
pub mod tunnel;

#[cfg(test)]
mod tests;

use crate::alerts::approval_broker::ResolveStatus;
use crate::alerts::control_plane::ControlPlaneService;
use config::{
    acquire_relay_lock, discover_trusted_repositories, evaluate_relay_gate, EffectiveRelayConfig,
    KeychainStatus, RemoteControlConfig, EXIT_CODE_FREE_OR_DISABLED,
};
use manvi_tickets::ManviTicketBridge;
use pty_gate::{PtyGateDenial, PtyInputConsentToken, PtyInputGate};
use revocations::{
    PlatformTrustAnchor, RevocationCache, TrustAnchorError, TrustAnchorProvider,
    DEFAULT_REVOCATION_STALE_TTL,
};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, watch};
use tunnel::{
    now_unix_ms, now_unix_secs, run_host_tunnel_once, write_remote_approval_state, ApprovalChannel,
    ApprovalOutcome, ApprovalResolvedEvent, ApprovalTicket, ControlPlaneEvent, FrameClass,
    HostNoiseManager, HostTunnelParams, InboxSnapshotProvider, ReconnectBackoff,
    RemoteApprovalState, SteeringIngressGate, SteeringIngressVerdict, TunnelSessionEnd,
};
use waylode_protocol::wire::{SteeringConfirmResp, SteeringStatus};

/// Adapter reading pending approval tickets directly from a shared
/// [`ControlPlaneService`] (such as Desktop's [`crate::alerts::control_plane::InProcessControlPlane`]).
pub struct ControlPlaneInboxSnapshotProvider {
    control_plane: Arc<dyn ControlPlaneService>,
}

impl ControlPlaneInboxSnapshotProvider {
    pub fn new(control_plane: Arc<dyn ControlPlaneService>) -> Self {
        Self { control_plane }
    }
}

impl InboxSnapshotProvider for ControlPlaneInboxSnapshotProvider {
    fn open_approvals(&self) -> Vec<ApprovalTicket> {
        self.control_plane
            .pending_approvals()
            .unwrap_or_default()
            .into_iter()
            .map(|summary| {
                let tool_input =
                    serde_json::from_str::<serde_json::Value>(&summary.canonical_input)
                        .ok()
                        .and_then(|v| v.get("tool_input").cloned())
                        .unwrap_or(serde_json::Value::Null);
                ApprovalTicket {
                    ticket_id: summary.ticket_id,
                    host_id: summary.host_id,
                    session_id: summary.session_id,
                    dedup_key: summary.dedup_key,
                    harness: "claude".into(),
                    channel: ApprovalChannel::PresenceGatedHook,
                    tool_name: summary.tool_name,
                    tool_input,
                    cwd: summary.cwd,
                    input_sha256: summary.input_sha256,
                    summary: Some(summary.tool_summary),
                    repo_label: None,
                    issued_at: summary.issued_at,
                    expires_at: summary.expires_at,
                }
            })
            .collect()
    }
}

/// Reusable in-process or sidecar relay runtime wrapping [`run_host_tunnel_once`]
/// with [`ReconnectBackoff`], Noise `IK` session management, revocation checks,
/// `pty.input` consent gating, Manvi policy tickets, and remote steering ingress.
pub struct RelayRuntime {
    params: HostTunnelParams,
    noise_mgr: Arc<Mutex<HostNoiseManager>>,
    revocations: Arc<Mutex<RevocationCache>>,
    pty_gate: Arc<PtyInputGate>,
    manvi_tickets: Arc<ManviTicketBridge>,
    steering_gate: Arc<SteeringIngressGate>,
    control_plane: Option<Arc<dyn ControlPlaneService>>,
    snapshot_provider: Arc<dyn InboxSnapshotProvider>,
}

impl RelayRuntime {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        params: HostTunnelParams,
        revocations: Arc<Mutex<RevocationCache>>,
        pty_gate: Arc<PtyInputGate>,
        manvi_tickets: Arc<ManviTicketBridge>,
        steering_gate: Arc<SteeringIngressGate>,
        control_plane: Option<Arc<dyn ControlPlaneService>>,
        snapshot_provider: Option<Arc<dyn InboxSnapshotProvider>>,
    ) -> Self {
        let mut raw_noise_mgr =
            HostNoiseManager::new(params.host_device_id.clone(), params.after_epoch.max(1));
        raw_noise_mgr.set_revoked_devices(tunnel::load_revoked_devices(&params.state_dir));
        let noise_mgr = Arc::new(Mutex::new(raw_noise_mgr));
        let snapshot_provider: Arc<dyn InboxSnapshotProvider> =
            match (snapshot_provider, &control_plane) {
                (Some(custom), _) => custom,
                (None, Some(cp)) => {
                    Arc::new(ControlPlaneInboxSnapshotProvider::new(Arc::clone(cp)))
                }
                (None, None) => Arc::new(tunnel::StaticInboxSnapshotProvider::default()),
            };
        Self {
            params,
            noise_mgr,
            revocations,
            pty_gate,
            manvi_tickets,
            steering_gate,
            control_plane,
            snapshot_provider,
        }
    }

    pub fn host_device_id(&self) -> &str {
        &self.params.host_device_id
    }

    pub fn state_dir(&self) -> &Path {
        &self.params.state_dir
    }

    pub fn noise_manager(&self) -> &Arc<Mutex<HostNoiseManager>> {
        &self.noise_mgr
    }

    pub fn revocations(&self) -> &Arc<Mutex<RevocationCache>> {
        &self.revocations
    }

    pub fn pty_gate(&self) -> &Arc<PtyInputGate> {
        &self.pty_gate
    }

    pub fn manvi_tickets(&self) -> &Arc<ManviTicketBridge> {
        &self.manvi_tickets
    }

    pub fn steering_gate(&self) -> &Arc<SteeringIngressGate> {
        &self.steering_gate
    }

    /// Immediately evicts a paired mobile device's Noise `IK` session, records
    /// the device in the persisted local revocation denylist so it cannot
    /// reconnect, and invalidates all its in-memory [`PtyInputConsentToken`] leases.
    pub fn revoke_device(&self, device_id: &str) -> (bool, usize) {
        let (evicted_session, denylist) = {
            let mut mgr = self
                .noise_mgr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let evicted = mgr.revoke_device(device_id);
            (evicted, mgr.revoked_device_ids())
        };
        if let Err(err) = tunnel::save_revoked_devices(&self.params.state_dir, &denylist) {
            log::warn!(
                target: "wayloded",
                "failed to persist local revoked devices list: {err}"
            );
        }
        let revoked_consents = self.pty_gate.revoke_device_consents(device_id);
        (evicted_session, revoked_consents)
    }

    /// Grants an in-memory, time-boxed `pty.input` consent token (max 15m TTL).
    pub fn grant_pty_consent(
        &self,
        session_id: impl Into<String>,
        mobile_device_id: impl Into<String>,
        ttl_secs: i64,
    ) -> Result<PtyInputConsentToken, PtyGateDenial> {
        self.pty_gate
            .grant_desktop_consent(session_id, mobile_device_id, ttl_secs, now_unix_secs())
    }

    /// Runs the outbound relay tunnel loop with jittered exponential
    /// [`ReconnectBackoff`] until `shutdown` becomes `true` or a terminal
    /// fail-closed condition (`RevokedOrDowngraded`, `KeychainLocked`,
    /// `RevocationStale`) occurs.
    pub async fn run_until_shutdown(
        self: &Arc<Self>,
        trust: Arc<dyn TrustAnchorProvider>,
        mut shutdown: watch::Receiver<bool>,
    ) -> TunnelSessionEnd {
        let mut backoff = ReconnectBackoff::default();
        let final_end = loop {
            if *shutdown.borrow() {
                break TunnelSessionEnd::Shutdown;
            }

            if let Some(cp) = &self.control_plane {
                let rev_fresh = !self
                    .revocations
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .should_bypass_remote_holds(now_unix_secs());
                let _ = cp.set_remote_approval_active(rev_fresh);
            }

            let (inbound_tx, mut inbound_rx) = mpsc::channel::<(String, ControlPlaneEvent)>(64);
            let (outbound_tx, mut outbound_rx) = mpsc::channel::<tunnel::RelayWireMessage>(64);

            let runtime_for_events = Arc::clone(self);
            let outbound_for_events = outbound_tx.clone();
            let event_task = tokio::spawn(async move {
                while let Some((from_device, event)) = inbound_rx.recv().await {
                    runtime_for_events
                        .handle_inbound_event(&from_device, event, &outbound_for_events)
                        .await;
                }
            });

            let end = run_host_tunnel_once(
                &self.params,
                trust.as_ref(),
                &self.revocations,
                &self.noise_mgr,
                self.snapshot_provider.as_ref(),
                Some(&inbound_tx),
                Some(&mut outbound_rx),
                shutdown.clone(),
            )
            .await;

            drop(inbound_tx);
            let _ = event_task.await;

            match &end {
                TunnelSessionEnd::Shutdown
                | TunnelSessionEnd::RevokedOrDowngraded(_)
                | TunnelSessionEnd::KeychainLocked(_)
                | TunnelSessionEnd::RevocationStale => {
                    break end;
                }
                TunnelSessionEnd::GoingAway(reason) => {
                    log::info!(
                        target: "wayloded",
                        "relay tunnel going away ({reason}); reconnecting with backoff"
                    );
                }
                TunnelSessionEnd::TransportError(err) => {
                    log::warn!(
                        target: "wayloded",
                        "relay tunnel transport error ({err}); reconnecting with backoff"
                    );
                }
            }

            let delay = backoff.next_delay();
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break TunnelSessionEnd::Shutdown;
                    }
                }
                _ = tokio::time::sleep(delay) => {}
            }
        };

        let release_reason = match &final_end {
            TunnelSessionEnd::Shutdown => "runtime_shutdown".to_string(),
            TunnelSessionEnd::RevokedOrDowngraded(r) => format!("revoked_or_downgraded: {r}"),
            TunnelSessionEnd::KeychainLocked(r) => format!("keychain_locked: {r}"),
            TunnelSessionEnd::RevocationStale => "revocation_list_stale".to_string(),
            TunnelSessionEnd::GoingAway(r) => format!("going_away: {r}"),
            TunnelSessionEnd::TransportError(r) => format!("transport_error: {r}"),
        };
        if let Some(cp) = &self.control_plane {
            let _ = cp.set_remote_approval_active(false);
            let _ = cp.release_all_holds(&release_reason);
        }
        let _ = write_remote_approval_state(
            &self.params.state_dir,
            &RemoteApprovalState::ReleasedToNative {
                reason: release_reason,
                updated_at_ms: now_unix_ms(),
            },
        );
        final_end
    }

    async fn handle_inbound_event(
        &self,
        from_device: &str,
        event: ControlPlaneEvent,
        outbound_tx: &mpsc::Sender<tunnel::RelayWireMessage>,
    ) {
        match event {
            ControlPlaneEvent::Ping { ts_ms } => {
                self.send_encrypted(
                    FrameClass::Control,
                    30,
                    &ControlPlaneEvent::Pong { ts_ms },
                    outbound_tx,
                )
                .await;
            }
            ControlPlaneEvent::RevocationListUpdate { list } => {
                let now = now_unix_secs();
                let updated = {
                    let mut rev = self
                        .revocations
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    rev.update(list, now).is_ok()
                };
                if updated {
                    let revoked_ids = {
                        let rev = self
                            .revocations
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let mut mgr = self
                            .noise_mgr
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        mgr.evict_revoked(&rev)
                    };
                    for id in revoked_ids {
                        let _ = self.pty_gate.revoke_device_consents(&id);
                    }
                }
            }
            ControlPlaneEvent::ApprovalDecide { decision } => {
                let resolved_event = if let Some(cp) = &self.control_plane {
                    match cp.resolve_approval_signed(&decision) {
                        Ok(outcome) => ApprovalResolvedEvent {
                            ticket_id: outcome.ticket_id,
                            host_id: self.params.host_device_id.clone(),
                            outcome: match outcome.status {
                                ResolveStatus::Applied => ApprovalOutcome::Applied,
                                ResolveStatus::NotApplied => ApprovalOutcome::NotApplied,
                            },
                            applied_decision: outcome.applied_decision,
                            resolved_by: Some(from_device.to_string()),
                            reason: outcome.reason,
                            resolved_at: now_unix_secs(),
                        },
                        Err(err) => {
                            let outcome = if matches!(
                                err,
                                crate::alerts::approval_broker::BrokerError::DeviceRevoked(_)
                            ) {
                                ApprovalOutcome::Revoked
                            } else {
                                ApprovalOutcome::Rejected
                            };
                            ApprovalResolvedEvent {
                                ticket_id: decision.ticket_id.clone(),
                                host_id: self.params.host_device_id.clone(),
                                outcome,
                                applied_decision: None,
                                resolved_by: Some(from_device.to_string()),
                                reason: Some(err.to_string()),
                                resolved_at: now_unix_secs(),
                            }
                        }
                    }
                } else {
                    ApprovalResolvedEvent {
                        ticket_id: decision.ticket_id.clone(),
                        host_id: self.params.host_device_id.clone(),
                        outcome: ApprovalOutcome::Rejected,
                        applied_decision: None,
                        resolved_by: Some(from_device.to_string()),
                        reason: Some("control_plane_unavailable".into()),
                        resolved_at: now_unix_secs(),
                    }
                };
                self.send_encrypted(
                    FrameClass::Approval,
                    120,
                    &ControlPlaneEvent::ApprovalResolved {
                        resolved: resolved_event,
                    },
                    outbound_tx,
                )
                .await;
            }
            ControlPlaneEvent::SteeringConfirmReq { req } => {
                let cert = self
                    .noise_mgr
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .device_cert(from_device);
                let verdict = {
                    let rev = self
                        .revocations
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    self.steering_gate.classify_remote_steering(
                        req.signed.as_ref(),
                        &req.text,
                        &req.session_key,
                        &req.request_id,
                        &req.expect_route,
                        cert.as_ref(),
                        &rev,
                        now_unix_secs(),
                    )
                };
                let resp = match verdict {
                    SteeringIngressVerdict::HumanConfirmed { .. } => {
                        if let Some(cp) = &self.control_plane {
                            let _ = cp.record_human_issuance(
                                &req.session_key,
                                &req.request_id,
                                &req.text,
                                u64::try_from(now_unix_ms().max(0)).unwrap_or(0),
                            );
                        }
                        SteeringConfirmResp {
                            request_id: req.request_id,
                            session_key: req.session_key,
                            status: SteeringStatus::Delivered,
                            route_used: Some(req.expect_route),
                            expires_at: None,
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
                self.send_encrypted(
                    FrameClass::Control,
                    60,
                    &ControlPlaneEvent::SteeringConfirmResp { resp },
                    outbound_tx,
                )
                .await;
            }
            _ => {}
        }
    }

    async fn send_encrypted(
        &self,
        class: FrameClass,
        ttl_sec: u32,
        event: &ControlPlaneEvent,
        outbound_tx: &mpsc::Sender<tunnel::RelayWireMessage>,
    ) {
        let frames = {
            let mut mgr = self
                .noise_mgr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            mgr.broadcast_event(class, ttl_sec, event).ok()
        };
        if let Some(frames) = frames {
            for frame in frames {
                if let Err(err) = outbound_tx.try_send(tunnel::RelayWireMessage::Frame(frame)) {
                    log::warn!(
                        target: "wayloded",
                        "dropping outbound control-plane frame because tunnel channel is full or closed: {err}"
                    );
                }
            }
        }
    }
}

/// Helper to derive a deterministic host device ID from the host's Ed25519
/// public key so Desktop and `wayloded --relay` share a stable identifier.
pub fn derive_host_device_id(host_ed25519_pub: &[u8; 32]) -> String {
    let hex = waylode_protocol::canonical::hex_encode(&host_ed25519_pub[..8]);
    format!("host_{hex}")
}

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
    let platform_trust: Arc<dyn TrustAnchorProvider> =
        Arc::new(PlatformTrustAnchor::new(&effective.keychain_access_group));
    run_relay_with_trust_anchor(config_dir, once, &effective, platform_trust)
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
    trust: Arc<dyn TrustAnchorProvider>,
) -> i32 {
    if let Err(err) = trust.verify_ready() {
        let code_reason = match &err {
            TrustAnchorError::KeychainLocked(reason) => format!("keychain_locked: {reason}"),
            TrustAnchorError::NotFound(reason) => format!("trust_anchor_unavailable: {reason}"),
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

    let identity_pub = match trust.pinned_identity_key_ed25519() {
        Ok(pk) => pk,
        Err(err) => {
            log::error!(target: "wayloded", "failed to load identity pubkey: {err}");
            return EXIT_CODE_FREE_OR_DISABLED;
        }
    };
    let host_seed = match trust.host_device_ed25519_seed() {
        Ok(seed) => seed,
        Err(err) => {
            log::error!(target: "wayloded", "failed to load host ed25519 seed: {err}");
            return EXIT_CODE_FREE_OR_DISABLED;
        }
    };
    if let Err(err) = trust.host_noise_static_x25519() {
        log::error!(target: "wayloded", "failed to load host noise secret: {err}");
        return EXIT_CODE_FREE_OR_DISABLED;
    }
    let host_ed25519_pub = waylode_protocol::crypto::ed25519_public_from_secret(&host_seed);
    let host_device_id = derive_host_device_id(&host_ed25519_pub);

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

    let revocations = Arc::new(Mutex::new(RevocationCache::load_from_dir(
        config_dir,
        identity_pub,
        DEFAULT_REVOCATION_STALE_TTL,
        now_unix_secs(),
    )));
    let pty_gate = Arc::new(PtyInputGate::new(
        host_device_id.clone(),
        effective.pty_input_entitled,
        effective.remote_approval_policy,
    ));
    let manvi_tickets = Arc::new(ManviTicketBridge::new(
        host_device_id.clone(),
        effective.remote_approval_policy,
    ));
    let steering_gate = Arc::new(SteeringIngressGate::new(host_device_id.clone()));
    let runtime = Arc::new(RelayRuntime::new(
        HostTunnelParams {
            relay_url: effective.relay_url.clone(),
            host_device_id,
            state_dir: PathBuf::from(config_dir),
            after_epoch: 1,
            after_seq: 0,
        },
        revocations,
        pty_gate,
        manvi_tickets,
        steering_gate,
        None,
        None,
    ));

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    rt.block_on(async move {
        let tx = shutdown_tx.clone();
        let ctrl_c_task = tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            let _ = tx.send(true);
        });
        // Pass the live `Arc<dyn TrustAnchorProvider>` directly so every
        // reconnect and handshake re-checks live Keychain status and fails
        // closed immediately if the Keychain locks after startup.
        let _ = runtime.run_until_shutdown(trust, shutdown_rx).await;
        ctrl_c_task.abort();
    });

    let _ = write_remote_approval_state(
        config_dir,
        &RemoteApprovalState::ReleasedToNative {
            reason: "daemon_stopped".into(),
            updated_at_ms: now_unix_ms(),
        },
    );
    0
}
