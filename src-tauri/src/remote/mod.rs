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
    KeychainStatus, RemoteControlConfig, EXIT_CODE_FREE_OR_DISABLED,
};
use revocations::{
    PlatformTrustAnchor, RevocationCache, TrustAnchorError, TrustAnchorProvider,
    DEFAULT_REVOCATION_STALE_TTL,
};
use serde::Serialize;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;
use tunnel::{
    now_unix_ms, now_unix_secs, relay_http_base_url, run_host_tunnel_once, sign_relay_request,
    write_remote_approval_state, HostNoiseManager, HostTunnelParams, InboxSnapshotProvider,
    ReconnectBackoff, RemoteApprovalState, StaticInboxSnapshotProvider, TunnelSessionEnd,
    DEVICE_HEADER, SIGNATURE_HEADER, TIMESTAMP_HEADER,
};
use waylode_protocol::crypto::ed25519_public_from_secret;
use waylode_protocol::wire::SignedRevocationList;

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

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let snapshot_provider = StaticInboxSnapshotProvider::new(Vec::new());

    rt.block_on(async move {
        let supervisor = run_relay_supervisor(
            config_dir,
            effective,
            trust,
            &snapshot_provider,
            shutdown_rx,
        );
        tokio::pin!(supervisor);
        tokio::select! {
            () = &mut supervisor => {}
            _ = tokio::signal::ctrl_c() => {
                let _ = shutdown_tx.send(true);
                supervisor.await;
            }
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

fn derive_host_device_id(trust: &dyn TrustAnchorProvider) -> Result<String, TrustAnchorError> {
    let seed = trust.host_device_ed25519_seed()?;
    let pub_key = ed25519_public_from_secret(&seed);
    let mut suffix = String::with_capacity(16);
    for b in &pub_key[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut suffix, "{b:02x}");
    }
    Ok(format!("host-{suffix}"))
}

async fn refresh_revocation_cache(
    relay_url: &str,
    host_device_id: &str,
    trust: &dyn TrustAnchorProvider,
    revocations: &Arc<Mutex<RevocationCache>>,
) -> Result<(), String> {
    let seed = trust
        .host_device_ed25519_seed()
        .map_err(|e| format!("load host ed25519 seed: {e}"))?;
    let request_uri = "/v1/identity/revocations";
    let headers = sign_relay_request(
        host_device_id,
        &seed,
        "GET",
        request_uri,
        now_unix_ms(),
        &[],
    )
    .map_err(|e| format!("sign revocation request: {e}"))?;

    let url = format!("{}{request_uri}", relay_http_base_url(relay_url));
    let client = reqwest::Client::new();
    let resp = client
        .get(&url)
        .header(DEVICE_HEADER, headers.device_id)
        .header(TIMESTAMP_HEADER, headers.timestamp_ms)
        .header(SIGNATURE_HEADER, headers.signature_b64)
        .send()
        .await
        .map_err(|e| format!("GET {request_uri}: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("GET {request_uri} returned {}", resp.status()));
    }
    let body = resp
        .text()
        .await
        .map_err(|e| format!("read SignedRevocationList body: {e}"))?;
    let list: SignedRevocationList =
        serde_json::from_str(&body).map_err(|e| format!("decode SignedRevocationList: {e}"))?;
    let mut guard = revocations
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard
        .update(list, now_unix_secs())
        .map_err(|e| format!("verify SignedRevocationList: {e}"))
}

/// Long-running outbound relay tunnel supervisor for `wayloded --relay`.
///
/// Refreshes the signed revocation list, runs [`run_host_tunnel_once`] with
/// jittered exponential backoff (`250ms` -> `15s`), handles inbound
/// `noise_ik_init` -> `noise_ik_resp` -> `inbox_snapshot` handshakes, and
/// terminates cleanly on shutdown or `4003` revocation/downgrade.
pub async fn run_relay_supervisor(
    config_dir: &Path,
    effective: &EffectiveRelayConfig,
    trust: &dyn TrustAnchorProvider,
    snapshot_provider: &dyn InboxSnapshotProvider,
    mut shutdown: watch::Receiver<bool>,
) {
    let identity_pub = match trust.pinned_identity_key_ed25519() {
        Ok(pk) => pk,
        Err(err) => {
            log::error!(target: "wayloded", "relay supervisor missing identity key: {err}");
            return;
        }
    };
    let host_device_id = match derive_host_device_id(trust) {
        Ok(id) => id,
        Err(err) => {
            log::error!(target: "wayloded", "relay supervisor missing host ed25519 seed: {err}");
            return;
        }
    };

    let revocations = Arc::new(Mutex::new(RevocationCache::new(
        identity_pub,
        DEFAULT_REVOCATION_STALE_TTL,
    )));
    let noise_mgr = Arc::new(Mutex::new(HostNoiseManager::new(&host_device_id, 1)));
    let params = HostTunnelParams {
        relay_url: effective.relay_url.clone(),
        host_device_id: host_device_id.clone(),
        state_dir: config_dir.to_path_buf(),
        after_epoch: 0,
        after_seq: 0,
    };
    let mut backoff = ReconnectBackoff::default();

    loop {
        if *shutdown.borrow() {
            break;
        }

        let needs_refresh = revocations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .should_bypass_remote_holds(now_unix_secs());
        if needs_refresh {
            if let Err(err) =
                refresh_revocation_cache(&effective.relay_url, &host_device_id, trust, &revocations)
                    .await
            {
                log::warn!(target: "wayloded", "failed to refresh revocation list: {err}");
            }
        }

        let outcome = run_host_tunnel_once(
            &params,
            trust,
            &revocations,
            &noise_mgr,
            snapshot_provider,
            None,
            None,
            shutdown.clone(),
        )
        .await;

        match outcome {
            TunnelSessionEnd::Shutdown => break,
            TunnelSessionEnd::RevokedOrDowngraded(reason) => {
                log::error!(
                    target: "wayloded",
                    "relay closed tunnel with 4003 (revoked/downgraded): {reason}"
                );
                break;
            }
            TunnelSessionEnd::GoingAway(reason) => {
                log::info!(target: "wayloded", "relay going away ({reason}); reconnecting");
                backoff.reset();
            }
            TunnelSessionEnd::RevocationStale => {
                log::warn!(target: "wayloded", "revocation cache stale; retrying after backoff");
            }
            TunnelSessionEnd::KeychainLocked(reason) => {
                log::warn!(target: "wayloded", "keychain locked ({reason}); retrying after backoff");
            }
            TunnelSessionEnd::TransportError(err) => {
                log::warn!(target: "wayloded", "relay transport error ({err}); reconnecting");
            }
        }

        let delay = backoff.next_delay();
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
            _ = tokio::time::sleep(delay) => {}
        }
    }
}
