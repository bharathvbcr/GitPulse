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

use crate::alerts::approval_broker::TrustedApprovalKeyStore;
use config::{
    acquire_relay_lock, discover_trusted_repositories, evaluate_relay_gate, EffectiveRelayConfig,
    KeychainStatus, RemoteControlConfig, EXIT_CODE_FREE_OR_DISABLED,
};
use revocations::{
    fetch_org_revocation_list_from_relay, fetch_revocation_list_from_relay, DeviceCertificate,
    PlatformTrustAnchor, RevocationCache, TrustAnchorError, TrustAnchorProvider,
    DEFAULT_REVOCATION_STALE_TTL,
};
use serde::Serialize;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use tunnel::{
    now_unix_ms, now_unix_secs, run_host_tunnel_once, write_remote_approval_state,
    HostNoiseManager, HostTunnelParams, ReconnectBackoff, RemoteApprovalState,
    StaticInboxSnapshotProvider, TunnelSessionEnd,
};

/// Interval at which `wayloded --relay` refreshes the Account-SRL (and Org-SRL
/// for enterprise deployments) from the relay. Kept well below
/// [`DEFAULT_REVOCATION_STALE_TTL`] (15 minutes).
pub const REVOCATION_REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// Wires the host's pinned Account `IdentityKey`, optional enterprise Org-SRL
/// trust anchor, verified revocation lists, and enrolled paired mobile
/// `DeviceCertificate`s into [`TrustedApprovalKeyStore`] on startup and after
/// every verified SRL refresh.
pub fn sync_trusted_approval_key_store(
    key_store: &TrustedApprovalKeyStore,
    rev_cache: &RevocationCache,
    device_certs: &[DeviceCertificate],
    now_secs: i64,
) {
    key_store.set_identity_pub_ed25519(*rev_cache.identity_pub_ed25519());
    if let Some((org_id, org_pub)) = rev_cache.org_anchor() {
        key_store.set_org_trust_anchor(org_id.to_string(), *org_pub);
    }
    if let Some(list) = rev_cache.current_list() {
        if let Err(err) = key_store.install_revocation_list(list.clone(), now_secs) {
            log::warn!(target: "wayloded", "broker account revocation sync rejected: {err}");
        }
    }
    if let Some(org_list) = rev_cache.current_org_list() {
        if let Err(err) = key_store.install_org_revocation_list(org_list.clone(), now_secs) {
            log::warn!(target: "wayloded", "broker org revocation sync rejected: {err}");
        }
    }
    for cert in device_certs {
        if !rev_cache.is_revoked(&cert.device_id) {
            if let Err(err) = key_store.enroll_device_cert(cert.clone(), now_secs) {
                log::warn!(
                    target: "wayloded",
                    "broker device cert enrollment rejected for {}: {err}",
                    cert.device_id
                );
            }
        }
    }
}

/// Initializes a fail-closed [`RevocationCache`] from `trust` and configures
/// the enterprise org trust anchor when `effective` carries a verified
/// `OrgPolicyBundle`.
pub fn init_revocation_cache(
    effective: &EffectiveRelayConfig,
    trust: &dyn TrustAnchorProvider,
) -> Result<RevocationCache, TrustAnchorError> {
    let mut cache = RevocationCache::from_trust_anchor(trust, DEFAULT_REVOCATION_STALE_TTL)?;
    if let (Some(org_id), Some(org_pub)) = (&effective.org_id, effective.org_verifying_key_ed25519)
    {
        cache.set_org_anchor(org_id.clone(), org_pub);
    }
    Ok(cache)
}

fn load_persisted_device_certs(config_dir: &Path) -> Vec<DeviceCertificate> {
    let path = config_dir.join("paired-devices.json");
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<DeviceCertificate>>(&raw).unwrap_or_default()
}

fn derive_host_device_id(trust: &dyn TrustAnchorProvider) -> Result<String, TrustAnchorError> {
    let seed = trust.host_device_ed25519_seed()?;
    let pubkey = waylode_protocol::crypto::ed25519_public_from_secret(&seed);
    let mut hex = String::with_capacity(16);
    for b in &pubkey[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(format!("host-{hex}"))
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

    let rev_cache = match init_revocation_cache(effective, trust) {
        Ok(cache) => Arc::new(Mutex::new(cache)),
        Err(err) => {
            log::error!(target: "wayloded", "failed initializing RevocationCache: {err}");
            let _ = write_remote_approval_state(
                config_dir,
                &RemoteApprovalState::ReleasedToNative {
                    reason: format!("trust_anchor_unavailable: {err}"),
                    updated_at_ms: now_unix_ms(),
                },
            );
            return EXIT_CODE_FREE_OR_DISABLED;
        }
    };
    let host_device_id = match derive_host_device_id(trust) {
        Ok(id) => id,
        Err(err) => {
            log::error!(target: "wayloded", "failed deriving host device id: {err}");
            return EXIT_CODE_FREE_OR_DISABLED;
        }
    };
    let host_seed = match trust.host_device_ed25519_seed() {
        Ok(seed) => seed,
        Err(err) => {
            log::error!(target: "wayloded", "failed reading host Ed25519 seed: {err}");
            return EXIT_CODE_FREE_OR_DISABLED;
        }
    };

    let approval_key_store = Arc::new(TrustedApprovalKeyStore::new());
    let paired_certs = load_persisted_device_certs(config_dir);
    {
        let rev = rev_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        sync_trusted_approval_key_store(&approval_key_store, &rev, &paired_certs, now_unix_secs());
    }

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

    rt.block_on(async move {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let signal_tx = shutdown_tx.clone();
        tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            let _ = signal_tx.send(true);
        });

        let noise_mgr = Arc::new(Mutex::new(HostNoiseManager::new(&host_device_id, 1)));
        let snapshot_provider = StaticInboxSnapshotProvider::default();

        // Initial SRL (+ Org-SRL if enterprise) fetch before opening the first tunnel.
        refresh_revocations_once(
            &effective.relay_url,
            &host_device_id,
            &host_seed,
            config_dir,
            &rev_cache,
            &noise_mgr,
            &approval_key_store,
            &paired_certs,
        )
        .await;

        // Periodic background SRL (+ Org-SRL) refresh task.
        let rev_url = effective.relay_url.clone();
        let rev_dev_id = host_device_id.clone();
        let rev_seed = host_seed.clone();
        let rev_state_dir = config_dir.to_path_buf();
        let rev_cache_bg = Arc::clone(&rev_cache);
        let noise_mgr_bg = Arc::clone(&noise_mgr);
        let key_store_bg = Arc::clone(&approval_key_store);
        let certs_bg = paired_certs.clone();
        let mut rev_shutdown = shutdown_rx.clone();
        let rev_handle = tokio::spawn(async move {
            let mut interval = tokio::time::interval(REVOCATION_REFRESH_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            interval.tick().await;
            loop {
                tokio::select! {
                    _ = rev_shutdown.changed() => {
                        if *rev_shutdown.borrow() {
                            break;
                        }
                    }
                    _ = interval.tick() => {
                        refresh_revocations_once(
                            &rev_url,
                            &rev_dev_id,
                            &rev_seed,
                            &rev_state_dir,
                            &rev_cache_bg,
                            &noise_mgr_bg,
                            &key_store_bg,
                            &certs_bg,
                        )
                        .await;
                    }
                }
            }
        });

        let mut backoff = ReconnectBackoff::default();
        let mut tunnel_shutdown = shutdown_rx.clone();
        loop {
            if *tunnel_shutdown.borrow() {
                break;
            }
            let params = HostTunnelParams {
                relay_url: effective.relay_url.clone(),
                host_device_id: host_device_id.clone(),
                state_dir: config_dir.to_path_buf(),
                after_epoch: noise_mgr
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .host_epoch(),
                after_seq: 0,
            };
            match run_host_tunnel_once(
                &params,
                trust,
                &rev_cache,
                &noise_mgr,
                &snapshot_provider,
                None,
                None,
                tunnel_shutdown.clone(),
            )
            .await
            {
                TunnelSessionEnd::Shutdown
                | TunnelSessionEnd::RevokedOrDowngraded(_)
                | TunnelSessionEnd::KeychainLocked(_) => break,
                TunnelSessionEnd::RevocationStale
                | TunnelSessionEnd::GoingAway(_)
                | TunnelSessionEnd::TransportError(_) => {
                    let delay = backoff.next_delay();
                    tokio::select! {
                        _ = tunnel_shutdown.changed() => {
                            if *tunnel_shutdown.borrow() {
                                break;
                            }
                        }
                        _ = tokio::time::sleep(delay) => {}
                    }
                }
            }
        }

        let _ = shutdown_tx.send(true);
        let _ = rev_handle.await;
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

#[allow(clippy::too_many_arguments)]
async fn refresh_revocations_once(
    relay_url: &str,
    host_device_id: &str,
    host_seed: &[u8; 32],
    state_dir: &Path,
    rev_cache: &Arc<Mutex<RevocationCache>>,
    noise_mgr: &Arc<Mutex<HostNoiseManager>>,
    key_store: &Arc<TrustedApprovalKeyStore>,
    paired_certs: &[DeviceCertificate],
) {
    let now_secs = now_unix_secs();
    match fetch_revocation_list_from_relay(relay_url, host_device_id, host_seed).await {
        Ok(list) => {
            let mut rev = rev_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Err(err) = rev.update(list, now_secs) {
                log::warn!(target: "wayloded", "account revocation refresh rejected: {err}");
            }
        }
        Err(err) => {
            log::warn!(target: "wayloded", "account revocation refresh failed: {err}");
        }
    }

    let org_id_opt = rev_cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .org_anchor()
        .map(|(id, _)| id.to_string());
    if let Some(org_id) = org_id_opt {
        match fetch_org_revocation_list_from_relay(relay_url, &org_id, host_device_id, host_seed)
            .await
        {
            Ok(org_list) => {
                let mut rev = rev_cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Err(err) = rev.update_org(org_list, now_secs) {
                    log::warn!(target: "wayloded", "org revocation refresh rejected: {err}");
                }
            }
            Err(err) => {
                log::warn!(target: "wayloded", "org revocation refresh failed: {err}");
            }
        }
    }

    let is_stale = {
        let rev = rev_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        sync_trusted_approval_key_store(key_store, &rev, paired_certs, now_secs);
        let mut mgr = noise_mgr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if rev.should_bypass_remote_holds(now_secs) {
            mgr.clear_sessions();
            true
        } else {
            let evicted = mgr.evict_revoked(&rev);
            if !evicted.is_empty() {
                log::info!(target: "wayloded", "evicted revoked Noise sessions: {evicted:?}");
            }
            false
        }
    };

    if is_stale {
        let _ = write_remote_approval_state(
            state_dir,
            &RemoteApprovalState::ReleasedToNative {
                reason: "revocation_list_stale".into(),
                updated_at_ms: now_unix_ms(),
            },
        );
    }
}
