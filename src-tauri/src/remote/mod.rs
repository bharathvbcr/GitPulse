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
pub mod session_ops;
pub mod tunnel;
pub mod workspace_broker;

#[cfg(test)]
mod tests;

use config::{
    acquire_relay_lock, discover_trusted_repositories, evaluate_relay_gate, EffectiveRelayConfig,
    KeychainStatus, RemoteControlConfig, EXIT_CODE_FREE_OR_DISABLED,
};
use revocations::{
    PlatformTrustAnchor, RevocationCache, TrustAnchorError, TrustAnchorProvider,
    DEFAULT_REVOCATION_STALE_TTL,
};
use serde::Serialize;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use tunnel::{
    approve_relay_enrollment, build_relay_http_client, fetch_pending_enrollments,
    fetch_signed_revocation_list, now_unix_ms, now_unix_secs, relay_ws_to_http_base,
    run_host_tunnel_once, write_remote_approval_state, EnrollmentApprover, HostNoiseManager,
    HostTunnelParams, InboxSnapshotProvider, NoopEnrollmentApprover, ReconnectBackoff,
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

    let host_device_id = match trust.host_device_ed25519_seed() {
        Ok(seed) => {
            let pub_key = waylode_protocol::crypto::ed25519_public_from_secret(&seed);
            let hex = waylode_protocol::canonical::hex_encode(&pub_key);
            format!("host-{}", &hex[..16])
        }
        Err(err) => {
            log::error!(target: "wayloded", "failed to derive host device id: {err}");
            let _ = write_remote_approval_state(
                config_dir,
                &RemoteApprovalState::ReleasedToNative {
                    reason: err.to_string(),
                    updated_at_ms: now_unix_ms(),
                },
            );
            return EXIT_CODE_FREE_OR_DISABLED;
        }
    };

    let revocations = match RevocationCache::from_trust_anchor(trust, DEFAULT_REVOCATION_STALE_TTL)
    {
        Ok(cache) => Arc::new(Mutex::new(cache)),
        Err(err) => {
            log::error!(target: "wayloded", "failed to initialize revocation cache: {err}");
            let _ = write_remote_approval_state(
                config_dir,
                &RemoteApprovalState::ReleasedToNative {
                    reason: err.to_string(),
                    updated_at_ms: now_unix_ms(),
                },
            );
            return EXIT_CODE_FREE_OR_DISABLED;
        }
    };

    let noise_mgr = Arc::new(Mutex::new(HostNoiseManager::new(host_device_id.clone(), 1)));
    let snapshot_provider = StaticInboxSnapshotProvider::default();
    let enrollment_approver = NoopEnrollmentApprover;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let outcome = rt.block_on(async move {
        let signal_tx = shutdown_tx.clone();
        tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            let _ = signal_tx.send(true);
        });
        run_relay_supervisor(
            config_dir,
            &effective.relay_url,
            &host_device_id,
            trust,
            &revocations,
            &noise_mgr,
            &snapshot_provider,
            &enrollment_approver,
            shutdown_rx,
        )
        .await
    });

    match outcome {
        SupervisorExit::Shutdown => {
            let _ = write_remote_approval_state(
                config_dir,
                &RemoteApprovalState::ReleasedToNative {
                    reason: "daemon_stopped".into(),
                    updated_at_ms: now_unix_ms(),
                },
            );
            0
        }
        SupervisorExit::RevokedOrDowngraded(_) | SupervisorExit::KeychainLocked(_) => 0,
        SupervisorExit::Fatal(reason) => {
            log::error!(target: "wayloded", "relay supervisor stopped with fatal error: {reason}");
            let _ = write_remote_approval_state(
                config_dir,
                &RemoteApprovalState::ReleasedToNative {
                    reason,
                    updated_at_ms: now_unix_ms(),
                },
            );
            1
        }
    }
}

/// Terminal outcome of [`run_relay_supervisor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupervisorExit {
    Shutdown,
    RevokedOrDowngraded(String),
    KeychainLocked(String),
    Fatal(String),
}

const REVOCATION_REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60);
const ENROLLMENT_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// Refreshes `SignedRevocationList` from the relay, updates `RevocationCache`,
/// and evicts any newly revoked mobile sessions from `HostNoiseManager`.
pub async fn sync_revocations_once(
    http: &reqwest::Client,
    http_base: &str,
    host_device_id: &str,
    trust: &dyn TrustAnchorProvider,
    revocations: &Arc<Mutex<RevocationCache>>,
    noise_mgr: &Arc<Mutex<HostNoiseManager>>,
) -> Result<(), String> {
    let seed = trust
        .host_device_ed25519_seed()
        .map_err(|e| e.to_string())?;
    let list = fetch_signed_revocation_list(http, http_base, host_device_id, &seed).await?;
    let now = now_unix_secs();
    let evicted = {
        let mut rev = revocations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rev.update(list, now).map_err(|e| e.to_string())?;
        let mut mgr = noise_mgr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        mgr.evict_revoked(&rev)
    };
    if !evicted.is_empty() {
        log::info!(
            target: "wayloded",
            "evicted {} revoked mobile session(s) after SignedRevocationList refresh",
            evicted.len()
        );
    }
    Ok(())
}

/// Polls pending mobile enrollments (`GET /v1/enrolments`) and submits signed
/// `DeviceCertificate` v2 approvals (`POST /v1/enrolments/{id}/approve`) for
/// any enrollment authorized by `enrollment_approver`.
pub async fn process_pending_enrollments_once(
    http: &reqwest::Client,
    http_base: &str,
    host_device_id: &str,
    trust: &dyn TrustAnchorProvider,
    enrollment_approver: &dyn EnrollmentApprover,
) -> Result<usize, String> {
    let seed = trust
        .host_device_ed25519_seed()
        .map_err(|e| e.to_string())?;
    let pending = fetch_pending_enrollments(http, http_base, host_device_id, &seed).await?;
    let mut approved_count = 0usize;
    for entry in &pending {
        if let Some(approval) = enrollment_approver.approve_pending(entry) {
            approve_relay_enrollment(
                http,
                http_base,
                host_device_id,
                &seed,
                &entry.device_id,
                &approval,
            )
            .await?;
            approved_count += 1;
        }
    }
    Ok(approved_count)
}

/// Supervised async relay host loop:
/// 1. Refreshes `SignedRevocationList` and processes pending enrollments.
/// 2. Runs [`run_host_tunnel_once`] outbound to `/v1/tunnel/ws`.
/// 3. Stops immediately without reconnecting on WS close `4003` or locked Keychain.
/// 4. Reconnects with jittered [`ReconnectBackoff`] on `1001` GoingAway, transient
///    transport errors, or stale revocation list.
#[allow(clippy::too_many_arguments)]
pub async fn run_relay_supervisor(
    state_dir: &Path,
    relay_url: &str,
    host_device_id: &str,
    trust: &dyn TrustAnchorProvider,
    revocations: &Arc<Mutex<RevocationCache>>,
    noise_mgr: &Arc<Mutex<HostNoiseManager>>,
    snapshot_provider: &dyn InboxSnapshotProvider,
    enrollment_approver: &dyn EnrollmentApprover,
    mut shutdown: watch::Receiver<bool>,
) -> SupervisorExit {
    let http_base = match relay_ws_to_http_base(relay_url) {
        Ok(base) => base,
        Err(err) => return SupervisorExit::Fatal(err),
    };
    let http = match build_relay_http_client(&http_base) {
        Ok(client) => client,
        Err(err) => return SupervisorExit::Fatal(err),
    };

    let mut backoff = ReconnectBackoff::default();
    let mut last_rev_refresh: Option<tokio::time::Instant> = None;
    let mut last_enrol_poll: Option<tokio::time::Instant> = None;

    loop {
        if *shutdown.borrow() {
            return SupervisorExit::Shutdown;
        }

        // Refresh SignedRevocationList before connecting or when due.
        let rev_due = last_rev_refresh
            .map(|t| t.elapsed() >= REVOCATION_REFRESH_INTERVAL)
            .unwrap_or(true)
            || revocations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_stale(now_unix_secs());
        if rev_due {
            match sync_revocations_once(
                &http,
                &http_base,
                host_device_id,
                trust,
                revocations,
                noise_mgr,
            )
            .await
            {
                Ok(()) => last_rev_refresh = Some(tokio::time::Instant::now()),
                Err(err) => {
                    log::warn!(target: "wayloded", "revocation refresh failed: {err}");
                }
            }
        }

        // Poll and process any pending enrollments.
        let enrol_due = last_enrol_poll
            .map(|t| t.elapsed() >= ENROLLMENT_POLL_INTERVAL)
            .unwrap_or(true);
        if enrol_due {
            match process_pending_enrollments_once(
                &http,
                &http_base,
                host_device_id,
                trust,
                enrollment_approver,
            )
            .await
            {
                Ok(n) if n > 0 => {
                    log::info!(target: "wayloded", "approved {n} pending mobile enrollment(s)");
                }
                Ok(_) => {}
                Err(err) => {
                    log::debug!(target: "wayloded", "pending enrollment poll skipped/failed: {err}");
                }
            }
            last_enrol_poll = Some(tokio::time::Instant::now());
        }

        let host_epoch = noise_mgr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .host_epoch();
        let params = HostTunnelParams {
            relay_url: relay_url.to_string(),
            host_device_id: host_device_id.to_string(),
            state_dir: state_dir.to_path_buf(),
            after_epoch: host_epoch,
            after_seq: 0,
            heartbeat_interval: None,
            read_timeout: None,
        };

        let end = run_host_tunnel_once(
            &params,
            trust,
            revocations,
            noise_mgr,
            snapshot_provider,
            None,
            None,
            shutdown.clone(),
        )
        .await;

        match end {
            TunnelSessionEnd::Shutdown => return SupervisorExit::Shutdown,
            TunnelSessionEnd::RevokedOrDowngraded(reason) => {
                log::error!(
                    target: "wayloded",
                    "relay closed tunnel with 4003 ({reason}); stopping without reconnect"
                );
                return SupervisorExit::RevokedOrDowngraded(reason);
            }
            TunnelSessionEnd::KeychainLocked(reason) => {
                log::error!(
                    target: "wayloded",
                    "keychain locked or trust anchor unavailable ({reason}); stopping without reconnect"
                );
                return SupervisorExit::KeychainLocked(reason);
            }
            TunnelSessionEnd::GoingAway(reason) => {
                log::info!(target: "wayloded", "relay going away ({reason}); reconnecting");
                backoff.reset();
            }
            TunnelSessionEnd::RevocationStale => {
                log::warn!(target: "wayloded", "revocation cache stale; retrying after backoff");
                last_rev_refresh = None;
            }
            TunnelSessionEnd::TransportError(reason) => {
                log::warn!(target: "wayloded", "relay tunnel disconnected ({reason}); retrying after backoff");
            }
        }

        let delay = backoff.next_delay();
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    return SupervisorExit::Shutdown;
                }
            }
            _ = tokio::time::sleep(delay) => {}
        }
    }
}
