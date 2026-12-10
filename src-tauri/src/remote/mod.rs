//! Remote control plane host modules for `wayloded --relay`.
//!
//! All Noise `IK` E2EE, 1024-bit sliding replay windows, Ed25519 WS signing,
//! `DeviceCertificate` v2, `SignedRevocationList`, hardware P-256 approval &
//! steering verification, and canonical JSON hashing delegate strictly to the
//! single audited `waylode-protocol` crate (Opus R1/M4/#31).

pub mod codex_app_server;
pub mod config;
pub mod manvi_tickets;
pub mod pty_gate;
pub mod ptyd_handoff;
pub mod revocations;
pub mod tunnel;

#[cfg(test)]
mod tests;

use crate::runner::transport::supervisor::{DisconnectCause, MachineSupervisor};
use config::{
    acquire_relay_lock, discover_trusted_repositories, evaluate_relay_gate, EffectiveRelayConfig,
    KeychainStatus, RemoteControlConfig, EXIT_CODE_FREE_OR_DISABLED,
};
use ptyd_handoff::PtydHandoffCoordinator;
#[cfg(unix)]
use ptyd_handoff::{TakeoverAck, TakeoverPtydRequest};
use revocations::{
    PlatformTrustAnchor, RevocationCache, TrustAnchorError, TrustAnchorProvider,
    DEFAULT_REVOCATION_STALE_TTL,
};
use serde::Serialize;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, watch};
use tunnel::{
    now_unix_ms, now_unix_secs, run_host_tunnel_once, write_remote_approval_state,
    ControlPlaneEvent, HostNoiseManager, HostTunnelParams, InboxSnapshotProvider, ReconnectBackoff,
    RelayWireMessage, RemoteApprovalState, StaticInboxSnapshotProvider, TunnelSessionEnd,
};

/// Control-plane commands handled concurrently with the outbound relay tunnel.
#[derive(Debug)]
pub enum RelayControlCommand {
    /// Desktop asks `wayloded --relay` to detach and close its `waylode-ptyd`
    /// link so Desktop can take over within [`ptyd_handoff::HandoffRetryPolicy`].
    #[cfg(unix)]
    TakeoverPtyd {
        request: TakeoverPtydRequest,
        reply: tokio::sync::oneshot::Sender<TakeoverAck>,
    },
    /// Desktop disconnected cleanly; daemon may re-attach to `waylode-ptyd`.
    DesktopDisconnected,
}

/// Summary returned when [`run_supervised_relay_loop`] exits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisedRelayOutcome {
    pub exit_code: i32,
    pub last_end: TunnelSessionEnd,
    pub attempts: u32,
    pub reconnects: u32,
    pub takeovers_handled: u32,
}

/// Runs the supervised `wayloded --relay` outbound tunnel loop alongside a
/// concurrent [`PtydHandoffCoordinator`] control-plane handler.
///
/// - Reconnects on [`TunnelSessionEnd::GoingAway`] and
///   [`TunnelSessionEnd::TransportError`] using jittered [`ReconnectBackoff`]
///   while updating [`crate::runner::transport::MachineSupervisor`].
/// - Stops immediately (fail-closed, exit code `4`) on
///   [`TunnelSessionEnd::RevokedOrDowngraded`],
///   [`TunnelSessionEnd::KeychainLocked`], or
///   [`TunnelSessionEnd::RevocationStale`].
/// - Processes [`RelayControlCommand::TakeoverPtyd`] concurrently so Desktop
///   always receives [`TakeoverAck`] without waiting for tunnel reconnects.
#[allow(clippy::too_many_arguments)]
pub async fn run_supervised_relay_loop(
    params: HostTunnelParams,
    trust: &dyn TrustAnchorProvider,
    revocations: Arc<Mutex<RevocationCache>>,
    noise_mgr: Arc<Mutex<HostNoiseManager>>,
    snapshot_provider: Arc<dyn InboxSnapshotProvider>,
    handoff: Arc<PtydHandoffCoordinator>,
    control_rx: Option<mpsc::Receiver<RelayControlCommand>>,
    mut shutdown: watch::Receiver<bool>,
    inbound_tx: Option<mpsc::Sender<(String, ControlPlaneEvent)>>,
    mut outbound_rx: Option<mpsc::Receiver<RelayWireMessage>>,
) -> SupervisedRelayOutcome {
    let takeovers_handled = Arc::new(AtomicU32::new(0));

    // Spawn the ptyd handoff control handler so Desktop takeover requests are
    // serviced immediately even while the tunnel is in reconnect backoff.
    let control_task = control_rx.map(|mut rx| {
        let handoff = Arc::clone(&handoff);
        let takeovers = Arc::clone(&takeovers_handled);
        let mut ctrl_shutdown = shutdown.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = ctrl_shutdown.changed() => {
                        if *ctrl_shutdown.borrow() {
                            break;
                        }
                    }
                    maybe_cmd = rx.recv() => {
                        let Some(cmd) = maybe_cmd else {
                            break;
                        };
                        match cmd {
                            #[cfg(unix)]
                            RelayControlCommand::TakeoverPtyd { request, reply } => {
                                let ack = handoff.handle_takeover(request);
                                takeovers.fetch_add(1, Ordering::Relaxed);
                                let _ = reply.send(ack);
                            }
                            RelayControlCommand::DesktopDisconnected => {
                                handoff.on_desktop_disconnected();
                            }
                        }
                    }
                }
            }
        })
    });

    let mut supervisor = MachineSupervisor::new(
        format!("relay:{}", params.host_device_id),
        crate::runner::transport::RemotePosture::default(),
        now_unix_ms() as u64,
    );
    let mut backoff = ReconnectBackoff::default();
    let mut attempts: u32 = 0;
    let mut reconnects: u32 = 0;

    let (exit_code, last_end) = loop {
        if *shutdown.borrow() {
            break (0, TunnelSessionEnd::Shutdown);
        }

        attempts = attempts.saturating_add(1);
        let end = run_host_tunnel_once(
            &params,
            trust,
            &revocations,
            &noise_mgr,
            snapshot_provider.as_ref(),
            inbound_tx.as_ref(),
            outbound_rx.as_mut(),
            shutdown.clone(),
        )
        .await;

        match end {
            TunnelSessionEnd::Shutdown => {
                break (0, TunnelSessionEnd::Shutdown);
            }
            TunnelSessionEnd::RevokedOrDowngraded(reason) => {
                log::error!(
                    target: "wayloded",
                    "relay closed with 4003 (revoked/downgraded): {reason}"
                );
                let _ = supervisor.on_disconnect(DisconnectCause::AuthDenied, now_unix_ms() as u64);
                break (
                    EXIT_CODE_FREE_OR_DISABLED,
                    TunnelSessionEnd::RevokedOrDowngraded(reason),
                );
            }
            TunnelSessionEnd::KeychainLocked(reason) => {
                log::error!(
                    target: "wayloded",
                    "relay stopping because platform trust anchor is locked/unavailable: {reason}"
                );
                let _ = supervisor.on_disconnect(DisconnectCause::AuthDenied, now_unix_ms() as u64);
                break (
                    EXIT_CODE_FREE_OR_DISABLED,
                    TunnelSessionEnd::KeychainLocked(reason),
                );
            }
            TunnelSessionEnd::RevocationStale => {
                log::warn!(
                    target: "wayloded",
                    "relay stopping because revocation cache is stale past TTL"
                );
                let _ = supervisor.on_disconnect(DisconnectCause::AuthDenied, now_unix_ms() as u64);
                break (
                    EXIT_CODE_FREE_OR_DISABLED,
                    TunnelSessionEnd::RevocationStale,
                );
            }
            TunnelSessionEnd::GoingAway(reason) => {
                reconnects = reconnects.saturating_add(1);
                let delay = backoff.next_delay();
                let _ =
                    supervisor.on_disconnect(DisconnectCause::NetworkDrop, now_unix_ms() as u64);
                log::info!(
                    target: "wayloded",
                    "relay sent 1001 GoingAway ({reason}); reconnecting in {}ms (attempt {attempts})",
                    delay.as_millis()
                );
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = shutdown.changed() => {
                        if *shutdown.borrow() {
                            break (0, TunnelSessionEnd::Shutdown);
                        }
                    }
                }
            }
            TunnelSessionEnd::TransportError(reason) => {
                reconnects = reconnects.saturating_add(1);
                let delay = backoff.next_delay();
                let _ =
                    supervisor.on_disconnect(DisconnectCause::NetworkDrop, now_unix_ms() as u64);
                log::warn!(
                    target: "wayloded",
                    "relay transport error ({reason}); reconnecting in {}ms (attempt {attempts})",
                    delay.as_millis()
                );
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = shutdown.changed() => {
                        if *shutdown.borrow() {
                            break (0, TunnelSessionEnd::Shutdown);
                        }
                    }
                }
            }
        }
    };

    // Release any held waylode-ptyd link on shutdown so Desktop never blocks.
    #[cfg(unix)]
    if handoff.holds_ptyd_link() {
        let _ = handoff.handle_takeover(TakeoverPtydRequest {
            desktop_pid: std::process::id(),
        });
    }

    if let Some(handle) = control_task {
        handle.abort();
    }

    if matches!(last_end, TunnelSessionEnd::Shutdown) {
        let _ = write_remote_approval_state(
            &params.state_dir,
            &RemoteApprovalState::ReleasedToNative {
                reason: "daemon_stopped".into(),
                updated_at_ms: now_unix_ms(),
            },
        );
    }

    SupervisedRelayOutcome {
        exit_code,
        last_end,
        attempts,
        reconnects,
        takeovers_handled: takeovers_handled.load(Ordering::Relaxed),
    }
}

fn derive_host_device_id(seed: &[u8; 32]) -> String {
    let pub_bytes = waylode_protocol::crypto::ed25519_public_from_secret(seed);
    let mut hex = String::with_capacity(16);
    for byte in &pub_bytes[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    format!("host-{hex}")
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

    let identity_pub = match trust.pinned_identity_key_ed25519() {
        Ok(pk) => pk,
        Err(err) => {
            log::error!(target: "wayloded", "failed to load pinned identity key: {err}");
            return EXIT_CODE_FREE_OR_DISABLED;
        }
    };
    let host_seed = match trust.host_device_ed25519_seed() {
        Ok(seed) => seed,
        Err(err) => {
            log::error!(target: "wayloded", "failed to load host Ed25519 seed: {err}");
            return EXIT_CODE_FREE_OR_DISABLED;
        }
    };
    let host_device_id = derive_host_device_id(&host_seed);
    let host_epoch = now_unix_secs().max(1) as u64;
    let params = HostTunnelParams {
        relay_url: effective.relay_url.clone(),
        host_device_id: host_device_id.clone(),
        state_dir: config_dir.to_path_buf(),
        after_epoch: host_epoch,
        after_seq: 0,
    };
    let revocations = Arc::new(Mutex::new(RevocationCache::new(
        identity_pub,
        DEFAULT_REVOCATION_STALE_TTL,
    )));
    let noise_mgr = Arc::new(Mutex::new(HostNoiseManager::new(
        host_device_id,
        host_epoch,
    )));
    let snapshot_provider: Arc<dyn InboxSnapshotProvider> =
        Arc::new(StaticInboxSnapshotProvider::default());
    let handoff = Arc::new(PtydHandoffCoordinator::new());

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

    let outcome = rt.block_on(async move {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (_control_tx, control_rx) = mpsc::channel::<RelayControlCommand>(16);
        let ctrl_c_handle = tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            let _ = shutdown_tx.send(true);
        });

        let outcome = run_supervised_relay_loop(
            params,
            trust,
            revocations,
            noise_mgr,
            snapshot_provider,
            handoff,
            Some(control_rx),
            shutdown_rx,
            None,
            None,
        )
        .await;
        ctrl_c_handle.abort();
        outcome
    });
    outcome.exit_code
}
