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

#[cfg(unix)]
use crate::alerts::approval_broker::ApprovalBrokerServer;
use crate::alerts::approval_broker::{
    default_presence_provider, ApprovalBroker, TrustedApprovalKeyStore,
    SOCKET_NAME as APPROVAL_BROKER_SOCKET,
};
use crate::alerts::control_plane::{ControlPlaneLock, ControlPlaneOwnerMode};
use config::{
    acquire_relay_lock, discover_trusted_repositories, evaluate_relay_gate, EffectiveRelayConfig,
    KeychainStatus, RemoteControlConfig, EXIT_CODE_FREE_OR_DISABLED,
};
use revocations::{
    fetch_revocation_list_from_relay, PlatformTrustAnchor, RevocationCache, TrustAnchorError,
    TrustAnchorProvider, DEFAULT_REVOCATION_STALE_TTL,
};
use serde::Serialize;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;
use tunnel::{
    now_unix_ms, now_unix_secs, run_host_tunnel_once_with_refresh_interval,
    write_remote_approval_state, HostNoiseManager, HostTunnelParams, ReconnectBackoff,
    RemoteApprovalState, StaticInboxSnapshotProvider, TunnelSessionEnd,
    DEFAULT_REVOCATION_REFRESH_INTERVAL,
};
use waylode_protocol::crypto::ed25519_public_from_secret;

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

    let exit_code = rt.block_on(async move {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let signal_tx = shutdown_tx.clone();
        tokio::spawn(async move {
            #[cfg(unix)]
            {
                use tokio::signal::unix::{signal, SignalKind};
                let mut sigterm = signal(SignalKind::terminate()).ok();
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = async {
                        match sigterm.as_mut() {
                            Some(s) => {
                                let _ = s.recv().await;
                            }
                            None => std::future::pending::<()>().await,
                        }
                    } => {}
                }
            }
            #[cfg(not(unix))]
            {
                let _ = tokio::signal::ctrl_c().await;
            }
            let _ = signal_tx.send(true);
        });
        run_relay_supervisor_with_shutdown(
            config_dir,
            effective,
            trust,
            shutdown_rx,
            DEFAULT_REVOCATION_REFRESH_INTERVAL,
        )
        .await
    });
    let _ = write_remote_approval_state(
        config_dir,
        &RemoteApprovalState::ReleasedToNative {
            reason: "daemon_stopped".into(),
            updated_at_ms: now_unix_ms(),
        },
    );
    exit_code
}

/// Synchronizes [`TrustedApprovalKeyStore`] with the pinned Account `IdentityKey`
/// and the latest verified [`SignedRevocationList`] from [`RevocationCache`].
pub fn sync_broker_trusted_keys(
    broker_keys: &TrustedApprovalKeyStore,
    rev_cache: &RevocationCache,
    now_secs: i64,
) {
    broker_keys.set_identity_pub_ed25519(*rev_cache.identity_pub_ed25519());
    if let Some(list) = rev_cache.current_list() {
        if let Err(err) = broker_keys.install_revocation_list(list.clone(), now_secs) {
            log::warn!(target: "wayloded", "broker revocation sync rejected: {err}");
        }
    }
}

fn resolve_host_device_id(trust: &dyn TrustAnchorProvider) -> Result<String, TrustAnchorError> {
    let seed = trust.host_device_ed25519_seed()?;
    let pubkey = ed25519_public_from_secret(&seed);
    let mut hex = String::with_capacity(16);
    for b in &pubkey[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(format!("host-{hex}"))
}

/// Async relay supervisor invoked by [`run_relay_with_trust_anchor`].
///
/// Initializes [`RevocationCache`] from `trust`, configures and synchronizes
/// [`TrustedApprovalKeyStore`] (and [`ApprovalBroker`] when `control-plane.lock`
/// is acquired), polls SRL updates, and drives [`run_host_tunnel_once`] with
/// jittered reconnect backoff until `shutdown` fires or the relay returns `4003`.
pub async fn run_relay_supervisor_with_shutdown(
    config_dir: &Path,
    effective: &EffectiveRelayConfig,
    trust: &dyn TrustAnchorProvider,
    mut shutdown_rx: watch::Receiver<bool>,
    revocation_refresh_interval: std::time::Duration,
) -> i32 {
    let broker_keys = Arc::new(TrustedApprovalKeyStore::new());
    run_relay_supervisor_with_broker_keys(
        config_dir,
        effective,
        trust,
        broker_keys,
        &mut shutdown_rx,
        revocation_refresh_interval,
    )
    .await
}

pub(crate) async fn run_relay_supervisor_with_broker_keys(
    config_dir: &Path,
    effective: &EffectiveRelayConfig,
    trust: &dyn TrustAnchorProvider,
    broker_keys: Arc<TrustedApprovalKeyStore>,
    shutdown_rx: &mut watch::Receiver<bool>,
    revocation_refresh_interval: std::time::Duration,
) -> i32 {
    let host_device_id = match resolve_host_device_id(trust) {
        Ok(id) => id,
        Err(err) => {
            log::error!(target: "wayloded", "failed resolving host device id: {err}");
            return EXIT_CODE_FREE_OR_DISABLED;
        }
    };

    let rev_cache = match RevocationCache::from_trust_anchor(trust, DEFAULT_REVOCATION_STALE_TTL) {
        Ok(cache) => Arc::new(Mutex::new(cache)),
        Err(err) => {
            log::error!(target: "wayloded", "failed initializing RevocationCache: {err}");
            return EXIT_CODE_FREE_OR_DISABLED;
        }
    };
    {
        let rev = rev_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        sync_broker_trusted_keys(&broker_keys, &rev, now_unix_secs());
    }

    let broker_sock = config_dir.join(APPROVAL_BROKER_SOCKET);
    let _cp_lock =
        ControlPlaneLock::try_acquire(config_dir, ControlPlaneOwnerMode::Daemon, &broker_sock)
            .ok()
            .flatten();
    let (approval_broker, mut _broker_server) = if _cp_lock.is_some() {
        let b = Arc::new(ApprovalBroker::new(
            &host_device_id,
            config_dir.join("agent-mailbox"),
            default_presence_provider(),
            Arc::clone(&broker_keys),
        ));
        b.set_remote_approval_active(true);
        #[cfg(unix)]
        let srv = ApprovalBrokerServer::bind_and_start(broker_sock, Arc::clone(&b)).ok();
        #[cfg(not(unix))]
        let srv: Option<()> = None;
        (Some(b), srv)
    } else {
        (None, None)
    };

    let noise_mgr = Arc::new(Mutex::new(HostNoiseManager::new(&host_device_id, 1)));
    let snapshot_provider = StaticInboxSnapshotProvider::default();

    // Immediate initial SRL fetch before opening the first outbound WS tunnel.
    if let Ok(seed) = trust.host_device_ed25519_seed() {
        match fetch_revocation_list_from_relay(&effective.relay_url, &host_device_id, &seed).await {
            Ok(list) => {
                let now_s = now_unix_secs();
                let mut rev = rev_cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Err(err) = rev.update(list, now_s) {
                    log::warn!(target: "wayloded", "initial revocation list rejected: {err}");
                } else {
                    sync_broker_trusted_keys(&broker_keys, &rev, now_s);
                }
            }
            Err(err) => {
                log::warn!(target: "wayloded", "initial revocation list fetch failed: {err}");
            }
        }
    }

    // Background periodic SRL refresh + broker synchronization + fail-closed staleness guard.
    let rev_task = if let Ok(seed) = trust.host_device_ed25519_seed() {
        let rev_url = effective.relay_url.clone();
        let dev_id = host_device_id.clone();
        let rev_arc = Arc::clone(&rev_cache);
        let mgr_arc = Arc::clone(&noise_mgr);
        let keys_arc = Arc::clone(&broker_keys);
        let broker_opt = approval_broker.clone();
        let state_dir = config_dir.to_path_buf();
        let mut rev_shutdown = shutdown_rx.clone();

        Some(tokio::spawn(async move {
            let mut interval = tokio::time::interval_at(
                tokio::time::Instant::now() + revocation_refresh_interval,
                revocation_refresh_interval,
            );
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = rev_shutdown.changed() => {
                        if *rev_shutdown.borrow() {
                            break;
                        }
                    }
                    _ = interval.tick() => {
                        let now_s = now_unix_secs();
                        let updated = match fetch_revocation_list_from_relay(&rev_url, &dev_id, &seed).await {
                            Ok(list) => {
                                let mut rev = rev_arc
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                match rev.update(list, now_s) {
                                    Ok(()) => {
                                        sync_broker_trusted_keys(&keys_arc, &rev, now_s);
                                        let mut mgr = mgr_arc
                                            .lock()
                                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                                        let evicted = mgr.evict_revoked(&rev);
                                        if !evicted.is_empty() {
                                            log::info!(
                                                target: "wayloded",
                                                "evicted revoked Noise sessions: {evicted:?}"
                                            );
                                        }
                                        true
                                    }
                                    Err(err) => {
                                        log::warn!(target: "wayloded", "revocation refresh rejected: {err}");
                                        false
                                    }
                                }
                            }
                            Err(err) => {
                                log::warn!(target: "wayloded", "revocation refresh failed: {err}");
                                false
                            }
                        };
                        let is_stale = {
                            let rev = rev_arc
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            rev.should_bypass_remote_holds(now_unix_secs())
                        };
                        if is_stale {
                            mgr_arc
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .clear_sessions();
                            if let Some(b) = &broker_opt {
                                b.release_all_holds("revocation_list_stale");
                                b.set_remote_approval_active(false);
                            }
                            let _ = write_remote_approval_state(
                                &state_dir,
                                &RemoteApprovalState::ReleasedToNative {
                                    reason: "revocation_list_stale".into(),
                                    updated_at_ms: now_unix_ms(),
                                },
                            );
                        } else if updated {
                            if let Some(b) = &broker_opt {
                                b.set_remote_approval_active(true);
                            }
                        }
                    }
                }
            }
        }))
    } else {
        None
    };

    let mut backoff = ReconnectBackoff::default();
    let mut exit_code = 0;

    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        let after_epoch = noise_mgr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .host_epoch();
        let params = HostTunnelParams {
            relay_url: effective.relay_url.clone(),
            host_device_id: host_device_id.clone(),
            state_dir: config_dir.to_path_buf(),
            after_epoch,
            after_seq: 0,
        };
        let end = run_host_tunnel_once_with_refresh_interval(
            &params,
            trust,
            &rev_cache,
            &noise_mgr,
            &snapshot_provider,
            None,
            None,
            shutdown_rx.clone(),
            revocation_refresh_interval,
        )
        .await;

        match end {
            TunnelSessionEnd::Shutdown => break,
            TunnelSessionEnd::RevokedOrDowngraded(reason) => {
                log::warn!(
                    target: "wayloded",
                    "relay closed tunnel with 4003 ({reason}); stopping --relay"
                );
                if let Some(b) = &approval_broker {
                    b.release_all_holds("relay_close_4003");
                    b.set_remote_approval_active(false);
                }
                exit_code = EXIT_CODE_FREE_OR_DISABLED;
                break;
            }
            TunnelSessionEnd::GoingAway(reason) => {
                log::info!(target: "wayloded", "relay draining ({reason}); reconnecting with backoff");
            }
            TunnelSessionEnd::RevocationStale => {
                if let Some(b) = &approval_broker {
                    b.release_all_holds("revocation_list_stale");
                    b.set_remote_approval_active(false);
                }
                if let Ok(seed) = trust.host_device_ed25519_seed() {
                    if let Ok(list) = fetch_revocation_list_from_relay(
                        &effective.relay_url,
                        &host_device_id,
                        &seed,
                    )
                    .await
                    {
                        let now_s = now_unix_secs();
                        let mut rev = rev_cache
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if rev.update(list, now_s).is_ok() {
                            sync_broker_trusted_keys(&broker_keys, &rev, now_s);
                            if let Some(b) = &approval_broker {
                                b.set_remote_approval_active(true);
                            }
                            backoff.reset();
                            continue;
                        }
                    }
                }
            }
            TunnelSessionEnd::KeychainLocked(reason) => {
                log::warn!(target: "wayloded", "keychain locked/unavailable ({reason}); backing off");
                if let Some(b) = &approval_broker {
                    b.release_all_holds("keychain_locked");
                    b.set_remote_approval_active(false);
                }
            }
            TunnelSessionEnd::TransportError(err) => {
                log::warn!(target: "wayloded", "relay transport ended ({err}); backing off");
            }
        }

        let delay = backoff.next_delay();
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = tokio::time::sleep(delay) => {}
        }
    }

    if let Some(task) = rev_task {
        task.abort();
    }
    #[cfg(unix)]
    if let Some(mut srv) = _broker_server {
        srv.shutdown();
    }
    exit_code
}
