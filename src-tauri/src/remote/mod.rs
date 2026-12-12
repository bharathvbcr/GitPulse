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
    acquire_relay_lock, discover_trusted_repositories, evaluate_relay_gate, relay_running,
    EffectiveRelayConfig, KeychainStatus, RelayAdmission, RelayGateError, RemoteControlConfig,
    EXIT_CODE_FREE_OR_DISABLED, MAX_ADMISSION_LEASE_TTL_SECS,
};
use pty_gate::PtyInputGate;
use revocations::{
    fetch_relay_admission_from_relay_with_bearer, PlatformTrustAnchor, TrustAnchorError,
    TrustAnchorProvider,
};
use serde::Serialize;
use sha2::{Digest as _, Sha256};
use std::path::Path;
use std::sync::Arc;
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

fn resolve_host_device_id(cfg: &RemoteControlConfig, seed: &[u8; 32]) -> String {
    cfg.host_device_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| derive_host_device_id(seed))
}

/// Persists `ReleasedToNative` only when no other live `wayloded --relay`
/// process currently owns `wayloded-relay.lock`, preventing a refused probe or
/// second invocation from clobbering an active daemon's handoff state while
/// ensuring stale `Active` state from a crashed/previous daemon is cleared.
fn release_approval_state_if_unowned(config_dir: &Path, reason: String) {
    let lock_dir = config_dir.join("wayloded");
    if matches!(relay_running(&lock_dir), Ok(Some(_))) {
        log::warn!(
            target: "wayloded",
            "skipping ReleasedToNative write because another wayloded --relay owns this profile"
        );
        return;
    }
    let _ = write_remote_approval_state(
        config_dir,
        &RemoteApprovalState::ReleasedToNative {
            reason,
            updated_at_ms: now_unix_ms(),
        },
    );
}

struct LiveAdmissionContext {
    admission: RelayAdmission,
    seed: zeroize::Zeroizing<[u8; 32]>,
    host_device_id: String,
    bearer_token: Option<zeroize::Zeroizing<String>>,
    lease_expires_at: Instant,
}

fn acquire_live_relay_admission(
    cfg: &RemoteControlConfig,
    validated_relay_url: &str,
    trust: &dyn TrustAnchorProvider,
) -> Result<LiveAdmissionContext, String> {
    let seed = trust
        .host_device_ed25519_seed()
        .map_err(|e| format!("host signing seed unavailable: {e}"))?;
    let host_device_id = resolve_host_device_id(cfg, &seed);
    let bearer_token = trust.relay_session_token();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("failed to build admission runtime: {e}"))?;
    let admission = rt.block_on(fetch_relay_admission_from_relay_with_bearer(
        validated_relay_url,
        &host_device_id,
        &seed,
        bearer_token.as_deref().map(String::as_str),
    ))?;
    let ttl = Duration::from_secs(
        admission
            .lease_ttl_secs
            .clamp(1, MAX_ADMISSION_LEASE_TTL_SECS),
    );
    let lease_expires_at = Instant::now() + ttl;
    Ok(LiveAdmissionContext {
        admission,
        seed,
        host_device_id,
        bearer_token,
        lease_expires_at,
    })
}

/// Optional parameters for [`spawn_relay_lease_refresh_task_with_options`].
pub struct LeaseRefreshOptions {
    pub bearer_token: Option<zeroize::Zeroizing<String>>,
    pub pty_gate: Option<Arc<PtyInputGate>>,
    pub initial_pty_entitled: bool,
    pub org_allow_pty_input: bool,
}

impl Default for LeaseRefreshOptions {
    fn default() -> Self {
        Self {
            bearer_token: None,
            pty_gate: None,
            initial_pty_entitled: false,
            org_allow_pty_input: true,
        }
    }
}

/// Background periodic entitlement lease refresh for `wayloded --relay`.
///
/// Terminates the active relay session immediately if the relay downgrades the
/// account to `Free`, revokes `remote_control`, rejects the device, or the
/// granted monotonic lease deadline expires (both between polls and while a
/// refresh request is in flight).
#[allow(clippy::too_many_arguments)]
pub fn spawn_relay_lease_refresh_task(
    config_dir: std::path::PathBuf,
    relay_url: String,
    host_device_id: String,
    host_ed25519_seed: zeroize::Zeroizing<[u8; 32]>,
    refresh_interval: Duration,
    initial_ttl: Duration,
    shutdown_tx: watch::Sender<bool>,
    shutdown_rx: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    spawn_relay_lease_refresh_task_with_options(
        config_dir,
        relay_url,
        host_device_id,
        host_ed25519_seed,
        refresh_interval,
        Instant::now() + initial_ttl,
        LeaseRefreshOptions::default(),
        shutdown_tx,
        shutdown_rx,
    )
}

/// Extended lease refresh task that preserves an exact monotonic
/// `lease_expires_at` deadline and propagates live `pty_input_entitled` updates
/// into the active [`PtyInputGate`].
#[allow(clippy::too_many_arguments)]
pub fn spawn_relay_lease_refresh_task_with_options(
    config_dir: std::path::PathBuf,
    relay_url: String,
    host_device_id: String,
    host_ed25519_seed: zeroize::Zeroizing<[u8; 32]>,
    refresh_interval: Duration,
    initial_deadline: Instant,
    options: LeaseRefreshOptions,
    shutdown_tx: watch::Sender<bool>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut lease_expires_at = initial_deadline;
        let mut last_pty_entitled = options.initial_pty_entitled;
        let pty_gate = options.pty_gate;
        let org_allow_pty_input = options.org_allow_pty_input;
        let bearer_token = options.bearer_token;

        let expire_and_shutdown = |reason: String| {
            log::warn!(target: "wayloded", "terminating relay session: {reason}");
            let _ = write_remote_approval_state(
                &config_dir,
                &RemoteApprovalState::ReleasedToNative {
                    reason,
                    updated_at_ms: now_unix_ms(),
                },
            );
            let _ = shutdown_tx.send(true);
        };

        loop {
            let now = Instant::now();
            if now >= lease_expires_at {
                expire_and_shutdown(
                    "entitlement_lease_expired: admission lease deadline reached".into(),
                );
                break;
            }
            let remaining = lease_expires_at.saturating_duration_since(now);
            let half_remaining = remaining / 2;
            let wait_for = refresh_interval
                .min(half_remaining.max(Duration::from_millis(10)))
                .min(remaining);
            let next_refresh_at = now + wait_for;

            let deadline_sleep = tokio::time::sleep_until(lease_expires_at.into());
            let refresh_sleep = tokio::time::sleep_until(next_refresh_at.into());
            tokio::pin!(deadline_sleep);
            tokio::pin!(refresh_sleep);

            tokio::select! {
                biased;
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                    continue;
                }
                _ = &mut deadline_sleep => {
                    expire_and_shutdown(
                        "entitlement_lease_expired: admission lease deadline reached".into(),
                    );
                    break;
                }
                _ = &mut refresh_sleep => {}
            }

            if Instant::now() >= lease_expires_at {
                expire_and_shutdown(
                    "entitlement_lease_expired: admission lease deadline reached".into(),
                );
                break;
            }

            let fetch_fut = fetch_relay_admission_from_relay_with_bearer(
                &relay_url,
                &host_device_id,
                &host_ed25519_seed,
                bearer_token.as_deref().map(String::as_str),
            );
            let inflight_deadline = tokio::time::sleep_until(lease_expires_at.into());
            tokio::pin!(fetch_fut);
            tokio::pin!(inflight_deadline);

            let outcome = tokio::select! {
                biased;
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                    continue;
                }
                _ = &mut inflight_deadline => {
                    expire_and_shutdown(
                        "entitlement_lease_expired: lease expired while refresh was in flight"
                            .into(),
                    );
                    break;
                }
                res = &mut fetch_fut => res,
            };

            if Instant::now() >= lease_expires_at {
                expire_and_shutdown(
                    "entitlement_lease_expired: lease expired before refresh completed".into(),
                );
                break;
            }

            match outcome {
                Ok(admission) => {
                    if !admission.allows_remote_control() {
                        expire_and_shutdown(format!(
                            "entitlement_downgraded: relay returned tier '{}' (remote_control={})",
                            admission.tier.as_str(),
                            admission.remote_control_entitled
                        ));
                        break;
                    }
                    let new_pty = admission.pty_input_entitled && org_allow_pty_input;
                    if let Some(gate) = &pty_gate {
                        gate.set_pty_input_entitled(new_pty);
                    } else if last_pty_entitled && !new_pty {
                        expire_and_shutdown(
                            "entitlement_pty_revoked: relay revoked pty_input entitlement; readmission required"
                                .into(),
                        );
                        break;
                    }
                    last_pty_entitled = new_pty;
                    let ttl = Duration::from_secs(
                        admission
                            .lease_ttl_secs
                            .clamp(1, MAX_ADMISSION_LEASE_TTL_SECS),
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
                        expire_and_shutdown(reason);
                        break;
                    }
                    log::warn!(
                        target: "wayloded",
                        "transient relay lease refresh error (lease still valid): {err}"
                    );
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
/// 2. **Pre-Egress Authority Validation:** validates any `org_policy_bundle`
///    against `pinned_org_key` and rejects non-default or plaintext non-loopback
///    relay URLs BEFORE accessing the trust anchor or sending credentials.
/// 3. **Production Trust Anchor Invariant (Opus #15 & #31):** loads the
///    OS-backed [`PlatformTrustAnchor`] (macOS Data Protection Keychain Access
///    Group / Linux Secret Service) and NEVER falls back to an in-memory or
///    agent-writable file anchor.
/// 4. **Live Relay Admission:** performs an authenticated `GET /v1/entitlements`
///    against the validated relay URL and passes the live [`RelayAdmission`]
///    into [`evaluate_relay_gate`], failing closed with exit **`4`** if
///    unreachable or on the `free` tier.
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

    let now = now_unix_secs();
    let admission_relay_url = match cfg.resolve_admission_relay_url(pinned_org_key, now) {
        Ok(url) => url,
        Err(refusal) => {
            log::error!(target: "wayloded", "{refusal}");
            return refusal.exit_code();
        }
    };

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
        release_approval_state_if_unowned(config_dir, code_reason);
        return EXIT_CODE_FREE_OR_DISABLED;
    }

    let live_ctx = match acquire_live_relay_admission(&cfg, &admission_relay_url, &platform_trust) {
        Ok(ctx) => ctx,
        Err(err) => {
            log::error!(
                target: "wayloded",
                "live relay admission failed (failing closed): {err}"
            );
            release_approval_state_if_unowned(config_dir, format!("relay_admission_failed: {err}"));
            return EXIT_CODE_FREE_OR_DISABLED;
        }
    };

    let effective: EffectiveRelayConfig =
        match evaluate_relay_gate(&cfg, &live_ctx.admission, pinned_org_key, now_unix_secs()) {
            Ok(effective) => effective,
            Err(refusal) => {
                log::error!(target: "wayloded", "{refusal}");
                if matches!(refusal, RelayGateError::FreeOrDisabled(_)) {
                    release_approval_state_if_unowned(
                        config_dir,
                        format!("entitlement_denied: {refusal}"),
                    );
                }
                return refusal.exit_code();
            }
        };

    if effective.relay_url != admission_relay_url {
        log::error!(
            target: "wayloded",
            "refusing --relay startup: admission authority mismatch between '{}' and '{}'",
            admission_relay_url,
            effective.relay_url
        );
        release_approval_state_if_unowned(
            config_dir,
            "relay_admission_failed: admission authority mismatch".into(),
        );
        return 1;
    }

    let org_allow_pty_input = cfg
        .org_policy_bundle
        .as_ref()
        .map_or(true, |b| b.allow_pty_input);

    run_relay_with_trust_anchor_inner(
        config_dir,
        once,
        &effective,
        &platform_trust,
        Some((
            live_ctx.seed,
            live_ctx.host_device_id,
            live_ctx.bearer_token,
            live_ctx.lease_expires_at,
            org_allow_pty_input,
        )),
    )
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
    run_relay_with_trust_anchor_inner(config_dir, once, effective, trust, None)
}

type PreAcquiredLeaseContext = (
    zeroize::Zeroizing<[u8; 32]>,
    String,
    Option<zeroize::Zeroizing<String>>,
    Instant,
    bool,
);

fn run_relay_with_trust_anchor_inner(
    config_dir: &Path,
    once: bool,
    effective: &EffectiveRelayConfig,
    trust: &dyn TrustAnchorProvider,
    pre_acquired: Option<PreAcquiredLeaseContext>,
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
        release_approval_state_if_unowned(config_dir, code_reason);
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

    let (seed, host_device_id, bearer_token, lease_expires_at, org_allow_pty_input) =
        match pre_acquired {
            Some(ctx) => ctx,
            None => match trust.host_device_ed25519_seed() {
                Ok(seed) => {
                    let host_device_id = derive_host_device_id(&seed);
                    let bearer_token = trust.relay_session_token();
                    let lease_expires_at =
                        Instant::now() + Duration::from_secs(MAX_ADMISSION_LEASE_TTL_SECS);
                    (seed, host_device_id, bearer_token, lease_expires_at, true)
                }
                Err(err) => {
                    let reason = format!("trust_anchor_unavailable: {err}");
                    log::error!(
                        target: "wayloded",
                        "refusing --relay runtime without lease refresh seed: {reason}"
                    );
                    let _ = write_remote_approval_state(
                        config_dir,
                        &RemoteApprovalState::ReleasedToNative {
                            reason,
                            updated_at_ms: now_unix_ms(),
                        },
                    );
                    return EXIT_CODE_FREE_OR_DISABLED;
                }
            },
        };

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

    let relay_url = effective.relay_url.clone();
    let config_dir_owned = config_dir.to_path_buf();
    let pty_gate = Arc::new(PtyInputGate::new(
        host_device_id.clone(),
        effective.pty_input_entitled,
        effective.remote_approval_policy,
    ));

    let stopped_by_ctrl_c = rt.block_on(async move {
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let lease_task = spawn_relay_lease_refresh_task_with_options(
            config_dir_owned,
            relay_url,
            host_device_id,
            seed,
            LEASE_REFRESH_INTERVAL,
            lease_expires_at,
            LeaseRefreshOptions {
                bearer_token,
                pty_gate: Some(pty_gate),
                initial_pty_entitled: effective.pty_input_entitled,
                org_allow_pty_input,
            },
            shutdown_tx.clone(),
            shutdown_rx.clone(),
        );

        let by_ctrl_c = tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                let _ = shutdown_tx.send(true);
                true
            }
            _ = shutdown_rx.changed() => false,
        };
        let _ = lease_task.await;
        by_ctrl_c
    });

    if stopped_by_ctrl_c {
        let _ = write_remote_approval_state(
            config_dir,
            &RemoteApprovalState::ReleasedToNative {
                reason: "daemon_stopped".into(),
                updated_at_ms: now_unix_ms(),
            },
        );
    }
    0
}
