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

use crate::bridge::state::{run_background_tick_loop, BridgeState};
use config::{
    acquire_relay_lock, discover_trusted_repositories, evaluate_relay_gate, EffectiveRelayConfig,
    KeychainStatus, RemoteControlConfig, EXIT_CODE_FREE_OR_DISABLED,
};
use ptyd_handoff::PtydHandoffCoordinator;
use revocations::{
    PlatformTrustAnchor, RevocationCache, TrustAnchorError, TrustAnchorProvider,
    DEFAULT_REVOCATION_STALE_TTL,
};
use serde::Serialize;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;
use tunnel::{
    now_unix_ms, now_unix_secs, run_host_tunnel_once, write_remote_approval_state,
    HostNoiseManager, HostTunnelParams, InboxSnapshotProvider, ReconnectBackoff,
    RemoteApprovalState, StaticInboxSnapshotProvider, TunnelSessionEnd,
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

    let identity_pub = match trust.pinned_identity_key_ed25519() {
        Ok(pub_key) => pub_key,
        Err(err) => {
            log::error!(target: "wayloded", "refusing --relay startup: {err}");
            return EXIT_CODE_FREE_OR_DISABLED;
        }
    };
    let host_seed = match trust.host_device_ed25519_seed() {
        Ok(seed) => seed,
        Err(err) => {
            log::error!(target: "wayloded", "refusing --relay startup: {err}");
            return EXIT_CODE_FREE_OR_DISABLED;
        }
    };
    let host_pub = waylode_protocol::crypto::ed25519_public_from_secret(&host_seed);
    let host_device_id = format!(
        "host-{}",
        host_pub[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );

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

    let ptyd_handoff = Arc::new(PtydHandoffCoordinator::new());
    let bridge_state = Arc::new(BridgeState::new_relay(Arc::clone(&ptyd_handoff)));
    let revocations = Arc::new(Mutex::new(RevocationCache::new(
        identity_pub,
        DEFAULT_REVOCATION_STALE_TTL,
    )));
    let noise_mgr = Arc::new(Mutex::new(HostNoiseManager::new(host_device_id.clone(), 1)));
    let snapshot_provider = StaticInboxSnapshotProvider::new(Vec::new());
    let tunnel_params = HostTunnelParams {
        relay_url: effective.relay_url.clone(),
        host_device_id,
        state_dir: config_dir.to_path_buf(),
        after_epoch: 0,
        after_seq: 0,
    };

    rt.block_on(async move {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let sig_tx = shutdown_tx.clone();
        let mut sig_rx = shutdown_rx.clone();
        let sig_handle = tokio::spawn(async move {
            #[cfg(unix)]
            {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {
                        let _ = sig_tx.send(true);
                    }
                    _ = crate::bridge::wait_unix_sigterm() => {
                        let _ = sig_tx.send(true);
                    }
                    _ = sig_rx.changed() => {}
                }
            }
            #[cfg(not(unix))]
            {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {
                        let _ = sig_tx.send(true);
                    }
                    _ = sig_rx.changed() => {}
                }
            }
        });

        let sock_path = crate::bridge::bridge_socket_path(config_dir);
        let _ = run_relay_supervisor(
            &sock_path,
            &tunnel_params,
            trust,
            &revocations,
            &noise_mgr,
            &snapshot_provider,
            bridge_state,
            shutdown_tx,
            shutdown_rx,
        )
        .await;

        sig_handle.abort();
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

/// Unified Tokio supervisor running under one runtime for `wayloded --relay`:
/// 1. Local private `0700` bridge Unix socket server (sharing [`PtydHandoffCoordinator`]).
/// 2. Background 30-second runner kill-switch & parallel liveness tick loop.
/// 3. Outbound host relay tunnel loop (`run_host_tunnel_once`) with jittered
///    [`ReconnectBackoff`].
#[allow(clippy::too_many_arguments)]
pub async fn run_relay_supervisor(
    bridge_socket_path: &Path,
    tunnel_params: &HostTunnelParams,
    trust: &dyn TrustAnchorProvider,
    revocations: &Arc<Mutex<RevocationCache>>,
    noise_mgr: &Arc<Mutex<HostNoiseManager>>,
    snapshot_provider: &dyn InboxSnapshotProvider,
    bridge_state: Arc<BridgeState>,
    shutdown_tx: watch::Sender<bool>,
    shutdown_rx: watch::Receiver<bool>,
) -> TunnelSessionEnd {
    let tick_state = Arc::clone(&bridge_state);
    let tick_shutdown = shutdown_rx.clone();
    let tick_handle = tokio::spawn(async move {
        run_background_tick_loop(tick_state, tick_shutdown).await;
    });

    #[cfg(unix)]
    let bridge_handle = {
        let sock = bridge_socket_path.to_path_buf();
        let st = Arc::clone(&bridge_state);
        let tx = shutdown_tx.clone();
        let rx = shutdown_rx.clone();
        tokio::spawn(async move {
            if let Err(err) = crate::bridge::server::serve_bridge_socket(&sock, st, tx, rx).await {
                log::warn!(target: "wayloded", "relay local bridge socket exited with error: {err}");
            }
        })
    };
    #[cfg(not(unix))]
    let _ = bridge_socket_path;

    let mut backoff = ReconnectBackoff::default();
    let final_end = loop {
        if *shutdown_rx.borrow() {
            break TunnelSessionEnd::Shutdown;
        }
        let end = run_host_tunnel_once(
            tunnel_params,
            trust,
            revocations,
            noise_mgr,
            snapshot_provider,
            None,
            None,
            shutdown_rx.clone(),
        )
        .await;

        match end {
            TunnelSessionEnd::Shutdown
            | TunnelSessionEnd::RevokedOrDowngraded(_)
            | TunnelSessionEnd::KeychainLocked(_)
            | TunnelSessionEnd::RevocationStale => {
                let _ = shutdown_tx.send(true);
                break end;
            }
            TunnelSessionEnd::GoingAway(ref reason)
            | TunnelSessionEnd::TransportError(ref reason) => {
                let delay = backoff.next_delay();
                log::warn!(
                    target: "wayloded",
                    "host relay tunnel ended ({reason}); reconnecting in {}ms",
                    delay.as_millis()
                );
                let mut wait_shutdown = shutdown_rx.clone();
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = wait_shutdown.changed() => {
                        if *wait_shutdown.borrow() {
                            break TunnelSessionEnd::Shutdown;
                        }
                    }
                }
            }
        }
    };

    let _ = shutdown_tx.send(true);
    let _ = tick_handle.await;
    #[cfg(unix)]
    {
        let _ = bridge_handle.await;
    }
    final_end
}
