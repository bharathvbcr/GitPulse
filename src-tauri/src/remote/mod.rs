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

use config::{
    acquire_relay_lock, discover_trusted_repositories, evaluate_relay_gate, EffectiveRelayConfig,
    KeychainStatus, RelayAdmission, RemoteControlConfig, EXIT_CODE_FREE_OR_DISABLED,
    MAX_ADMISSION_LEASE_TTL_SECS,
};
use revocations::{
    fetch_relay_admission_from_relay, PlatformTrustAnchor, TrustAnchorError, TrustAnchorProvider,
};
use serde::Serialize;
use sha2::{Digest as _, Sha256};
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tunnel::{now_unix_ms, now_unix_secs, write_remote_approval_state, RemoteApprovalState};

const LEASE_REFRESH_INTERVAL: Duration = Duration::from_secs(60);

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

fn derive_host_device_id(seed: &[u8; 32]) -> String {
    let vk = ed25519_dalek::SigningKey::from_bytes(seed).verifying_key();
    let digest = Sha256::digest(vk.as_bytes());
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    format!("host-{hex}")
}

fn acquire_live_relay_admission(
    cfg: &RemoteControlConfig,
    trust: &dyn TrustAnchorProvider,
) -> Result<RelayAdmission, String> {
    let seed = trust
        .host_device_ed25519_seed()
        .map_err(|e| format!("host signing seed unavailable: {e}"))?;
    let host_device_id = derive_host_device_id(&seed);
    let relay_url = cfg.candidate_relay_url();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("failed to build admission runtime: {e}"))?;
    rt.block_on(fetch_relay_admission_from_relay(
        &relay_url,
        &host_device_id,
        &seed,
    ))
}

/// Background periodic entitlement lease refresh for `wayloded --relay`.
///
/// Terminates the active relay session immediately if the relay downgrades the
/// account to `Free`, rejects the device, or remains unreachable past the
/// in-memory lease TTL ceiling.
pub fn spawn_relay_lease_refresh_task(
    config_dir: std::path::PathBuf,
    relay_url: String,
    host_device_id: String,
    host_ed25519_seed: zeroize::Zeroizing<[u8; 32]>,
    refresh_interval: Duration,
    initial_ttl: Duration,
    shutdown_tx: watch::Sender<bool>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut lease_expires_at = Instant::now() + initial_ttl;
        let mut ticker = tokio::time::interval(refresh_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    match fetch_relay_admission_from_relay(
                        &relay_url,
                        &host_device_id,
                        &host_ed25519_seed,
                    ).await {
                        Ok(admission) => {
                            if !admission.tier.allows_remote_control() {
                                let reason = format!(
                                    "entitlement_downgraded: relay returned tier '{}'",
                                    admission.tier.as_str()
                                );
                                log::warn!(target: "wayloded", "terminating relay session: {reason}");
                                let _ = write_remote_approval_state(
                                    &config_dir,
                                    &RemoteApprovalState::ReleasedToNative {
                                        reason,
                                        updated_at_ms: now_unix_ms(),
                                    },
                                );
                                let _ = shutdown_tx.send(true);
                                break;
                            }
                            let ttl = Duration::from_secs(
                                admission.lease_ttl_secs.clamp(1, MAX_ADMISSION_LEASE_TTL_SECS),
                            );
                            lease_expires_at = Instant::now() + ttl;
                        }
                        Err(err) => {
                            let is_auth_rejection = err.contains("HTTP 401") || err.contains("HTTP 403");
                            if is_auth_rejection || Instant::now() >= lease_expires_at {
                                let reason = if is_auth_rejection {
                                    format!("entitlement_revoked: {err}")
                                } else {
                                    format!("entitlement_lease_expired: {err}")
                                };
                                log::warn!(target: "wayloded", "terminating relay session: {reason}");
                                let _ = write_remote_approval_state(
                                    &config_dir,
                                    &RemoteApprovalState::ReleasedToNative {
                                        reason,
                                        updated_at_ms: now_unix_ms(),
                                    },
                                );
                                let _ = shutdown_tx.send(true);
                                break;
                            }
                            log::warn!(target: "wayloded", "transient relay lease refresh error (lease still valid): {err}");
                        }
                    }
                }
            }
        }
    })
}

/// Production entrypoint for `wayloded --relay`.
///
/// Always enforces:
/// 1. **Hard Free/Local Invariant:** checks `remote_control_enabled` BEFORE
///    touching Keychain, acquiring any lock, or opening any Unix/network socket;
///    exits **`4`** when `remote_control_enabled == false`.
/// 2. **Production Trust Anchor Invariant (Opus #15 & #31):** loads the
///    OS-backed [`PlatformTrustAnchor`] (macOS Data Protection Keychain Access
///    Group / Linux Secret Service) and NEVER falls back to an in-memory or
///    agent-writable file anchor.
/// 3. **Live Relay Admission:** performs an authenticated `GET /v1/entitlements`
///    against `gitpulse-relay` and passes the live [`RelayAdmission`] into
///    [`evaluate_relay_gate`], failing closed with exit **`4`** if unreachable
///    or on the `free` tier.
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

    if !cfg.remote_control_enabled {
        log::error!(
            target: "wayloded",
            "remote_control opt-in is disabled; refusing to open any socket or network connection"
        );
        return EXIT_CODE_FREE_OR_DISABLED;
    }

    // Production trust anchor ONLY — never falls back to an in-memory anchor!
    let platform_trust = PlatformTrustAnchor::new(&cfg.keychain_access_group);
    if let Err(err) = platform_trust.verify_ready() {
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

    let admission = match acquire_live_relay_admission(&cfg, &platform_trust) {
        Ok(admission) => admission,
        Err(err) => {
            log::error!(
                target: "wayloded",
                "live relay admission failed (failing closed): {err}"
            );
            let _ = write_remote_approval_state(
                config_dir,
                &RemoteApprovalState::ReleasedToNative {
                    reason: format!("relay_admission_failed: {err}"),
                    updated_at_ms: now_unix_ms(),
                },
            );
            return EXIT_CODE_FREE_OR_DISABLED;
        }
    };

    let effective: EffectiveRelayConfig =
        match evaluate_relay_gate(&cfg, &admission, pinned_org_key, now_unix_secs()) {
            Ok(effective) => effective,
            Err(refusal) => {
                log::error!(target: "wayloded", "{refusal}");
                return refusal.exit_code();
            }
        };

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

    let seed = trust.host_device_ed25519_seed().ok();
    let relay_url = effective.relay_url.clone();
    let config_dir_owned = config_dir.to_path_buf();

    rt.block_on(async move {
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let lease_task = seed.map(|seed| {
            let host_device_id = derive_host_device_id(&seed);
            spawn_relay_lease_refresh_task(
                config_dir_owned.clone(),
                relay_url,
                host_device_id,
                seed,
                LEASE_REFRESH_INTERVAL,
                Duration::from_secs(MAX_ADMISSION_LEASE_TTL_SECS),
                shutdown_tx.clone(),
                shutdown_rx.clone(),
            )
        });

        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                let _ = shutdown_tx.send(true);
            }
            _ = shutdown_rx.changed() => {}
        }
        if let Some(handle) = lease_task {
            let _ = handle.await;
        }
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
