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

use base64::Engine as _;
use config::{
    acquire_relay_lock, discover_trusted_repositories, evaluate_relay_gate, EffectiveRelayConfig,
    KeychainStatus, RemoteControlConfig, EXIT_CODE_FREE_OR_DISABLED,
};
use revocations::{
    fetch_revocation_list_from_relay, issue_device_certificate, DeviceCertificate,
    PlatformTrustAnchor, RevocationCache, TrustAnchorError, TrustAnchorProvider,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tunnel::{
    now_unix_ms, now_unix_secs, write_remote_approval_state, ControlPlaneEvent, RemoteApprovalState,
};
use waylode_protocol::crypto::{ed25519_public_from_secret, sign_cert_renew_proof};
use waylode_protocol::wire::MAX_CERT_TTL_SECS;
use zeroize::Zeroizing;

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

    rt.block_on(async move {
        let _ = tokio::signal::ctrl_c().await;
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

/// Record of an enrolled peer `DeviceCertificate` v2 tracked by the desktop host.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrolledDeviceRecord {
    pub cert: DeviceCertificate,
    pub platform: String,
    pub last_seen_at: i64,
}

/// Thread-safe registry of enrolled peer `DeviceCertificate` v2 records used during
/// in-tunnel certificate renewal and peer verification.
#[derive(Debug, Default)]
pub struct DeviceCertRegistry {
    devices: Mutex<HashMap<String, EnrolledDeviceRecord>>,
}

impl DeviceCertRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, cert: DeviceCertificate, platform: &str, now_secs: i64) {
        let mut guard = self
            .devices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(
            cert.device_id.clone(),
            EnrolledDeviceRecord {
                cert,
                platform: platform.to_string(),
                last_seen_at: now_secs,
            },
        );
    }

    pub fn get_record(&self, device_id: &str) -> Option<EnrolledDeviceRecord> {
        self.devices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(device_id)
            .cloned()
    }

    pub fn remove(&self, device_id: &str) -> Option<EnrolledDeviceRecord> {
        self.devices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(device_id)
    }

    pub fn list(&self) -> Vec<EnrolledDeviceRecord> {
        self.devices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect()
    }
}

/// Provider returning the 32-byte Account `IdentityKey` Ed25519 signing seed.
pub type IdentitySeedProvider = Arc<dyn Fn() -> Result<Zeroizing<[u8; 32]>, String> + Send + Sync>;

/// Runtime context for fail-closed `DeviceCertificate` v2 renewal (`CertRenewReq`).
#[derive(Clone)]
pub struct CertRenewExecutorContext {
    pub relay_url: String,
    pub host_device_id: String,
    pub host_ed25519_seed: Zeroizing<[u8; 32]>,
    pub rev_cache: Arc<Mutex<RevocationCache>>,
    pub device_certs: Arc<DeviceCertRegistry>,
    pub identity_seed_provider: IdentitySeedProvider,
    /// Optional platform trust anchor checked before every renewal (fails closed
    /// when the Keychain is locked or unavailable).
    pub trust_anchor: Option<Arc<dyn TrustAnchorProvider>>,
}

fn cert_renew_error_resp(
    request_id: &str,
    device_id: &str,
    reason: impl Into<String>,
) -> ControlPlaneEvent {
    ControlPlaneEvent::CertRenewResp {
        request_id: request_id.to_string(),
        device_id: device_id.to_string(),
        ok: false,
        certificate_b64: None,
        issued_at: None,
        expires_at: None,
        identity_sig_b64: None,
        error: Some(reason.into()),
    }
}

/// Handles a tunnel `CertRenewReq` fail-closed:
/// 1. Verifies the `PlatformTrustAnchor` keychain is unlocked (when configured).
/// 2. Forces a fresh `GET /v1/identity/revocations` fetch from the relay.
/// 3. Updates the host `RevocationCache` and refuses if stale, rejected, or revoked
///    (removing any revoked device's stored certificate).
/// 4. Validates the peer's existing enrolled `DeviceCertificate` v2 under
///    `RevocationPolicy::Enforced`.
/// 5. Co-signs a fresh 30-day (`MAX_CERT_TTL_SECS`) `DeviceCertificate` v2 and
///    `CertRenewSigningBytes` proof with the Account `IdentityKey`, registering
///    the renewed cert in `DeviceCertRegistry` and (optionally) `ApprovalBroker`.
pub async fn execute_cert_renew_request(
    ctx: &CertRenewExecutorContext,
    broker: Option<&Arc<crate::alerts::approval_broker::ApprovalBroker>>,
    from_device: &str,
    request_id: &str,
) -> ControlPlaneEvent {
    if let Some(trust) = &ctx.trust_anchor {
        if let Err(err) = trust.verify_ready() {
            return cert_renew_error_resp(request_id, from_device, err.to_string());
        }
    }

    let fresh_srl = match fetch_revocation_list_from_relay(
        &ctx.relay_url,
        &ctx.host_device_id,
        &ctx.host_ed25519_seed,
    )
    .await
    {
        Ok(list) => list,
        Err(err) => {
            return cert_renew_error_resp(
                request_id,
                from_device,
                format!("revocation_fetch_failed: {err}"),
            );
        }
    };

    let now_secs = now_unix_secs();
    let (id_pub, existing_record) = {
        let mut rev = ctx
            .rev_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Err(err) = rev.update(fresh_srl, now_secs) {
            return cert_renew_error_resp(
                request_id,
                from_device,
                format!("revocation_list_rejected: {err}"),
            );
        }
        if rev.is_stale(now_secs) {
            return cert_renew_error_resp(request_id, from_device, "revocation_list_stale");
        }
        if rev.is_revoked(from_device) {
            let _ = ctx.device_certs.remove(from_device);
            return cert_renew_error_resp(request_id, from_device, "device_revoked");
        }
        if rev.is_revoked(&ctx.host_device_id) {
            return cert_renew_error_resp(request_id, from_device, "host_device_revoked");
        }
        let Some(rec) = ctx.device_certs.get_record(from_device) else {
            return cert_renew_error_resp(
                request_id,
                from_device,
                format!("unknown_device_certificate: {from_device}"),
            );
        };
        if let Err(err) = rev.verify_device_certificate(&rec.cert, now_secs) {
            return cert_renew_error_resp(
                request_id,
                from_device,
                format!("device_certificate_invalid: {err}"),
            );
        }
        if let (Some(b), Some(list)) = (broker, rev.current_list()) {
            let _ = b.keys().install_revocation_list(list.clone(), now_secs);
        }
        (*rev.identity_pub_ed25519(), rec)
    };

    let id_seed = match (ctx.identity_seed_provider)() {
        Ok(seed) => seed,
        Err(err) => return cert_renew_error_resp(request_id, from_device, err),
    };
    if ed25519_public_from_secret(&id_seed) != id_pub {
        return cert_renew_error_resp(
            request_id,
            from_device,
            "identity_key_mismatch: signing key does not match pinned account identity",
        );
    }

    let ed_pub_vec = match base64::engine::general_purpose::STANDARD
        .decode(&existing_record.cert.ed25519_pub_b64)
    {
        Ok(v) if v.len() == 32 => v,
        _ => {
            return cert_renew_error_resp(
                request_id,
                from_device,
                "stored device certificate has invalid ed25519_pub_b64",
            );
        }
    };
    let mut ed_pub = [0u8; 32];
    ed_pub.copy_from_slice(&ed_pub_vec);

    let x_pub_vec = match base64::engine::general_purpose::STANDARD
        .decode(&existing_record.cert.x25519_pub_b64)
    {
        Ok(v) if v.len() == 32 => v,
        _ => {
            return cert_renew_error_resp(
                request_id,
                from_device,
                "stored device certificate has invalid x25519_pub_b64",
            );
        }
    };
    let mut x_pub = [0u8; 32];
    x_pub.copy_from_slice(&x_pub_vec);

    let p256_sec1 = match existing_record.cert.approval_pub_p256_b64.as_deref() {
        Some(b64) if !b64.trim().is_empty() => {
            match base64::engine::general_purpose::STANDARD.decode(b64) {
                Ok(v) => Some(v),
                Err(_) => {
                    return cert_renew_error_resp(
                        request_id,
                        from_device,
                        "stored device certificate has invalid approval_pub_p256_b64",
                    );
                }
            }
        }
        _ => None,
    };

    let issued_at = now_secs;
    let expires_at = issued_at.saturating_add(MAX_CERT_TTL_SECS);
    let renewed_cert = match issue_device_certificate(
        &id_seed,
        &existing_record.cert.device_id,
        existing_record.cert.kind,
        &existing_record.cert.name,
        &ed_pub,
        &x_pub,
        p256_sec1.as_deref(),
        issued_at,
        expires_at,
    ) {
        Ok(c) => c,
        Err(err) => {
            return cert_renew_error_resp(
                request_id,
                from_device,
                format!("cert_issue_failed: {err}"),
            );
        }
    };
    let cert_json = match serde_json::to_vec(&renewed_cert) {
        Ok(bytes) => bytes,
        Err(err) => {
            return cert_renew_error_resp(
                request_id,
                from_device,
                format!("cert_encode_failed: {err}"),
            );
        }
    };
    let identity_sig_b64 = match sign_cert_renew_proof(
        &id_seed,
        &existing_record.cert.device_id,
        &cert_json,
        issued_at,
        expires_at,
    ) {
        Ok(sig) => sig,
        Err(err) => {
            return cert_renew_error_resp(
                request_id,
                from_device,
                format!("cert_renew_sign_failed: {err}"),
            );
        }
    };

    ctx.device_certs
        .register(renewed_cert.clone(), &existing_record.platform, issued_at);
    if let Some(b) = broker {
        let _ = b.keys().enroll_device_cert(renewed_cert, issued_at);
    }

    ControlPlaneEvent::CertRenewResp {
        request_id: request_id.to_string(),
        device_id: existing_record.cert.device_id,
        ok: true,
        certificate_b64: Some(base64::engine::general_purpose::STANDARD.encode(&cert_json)),
        issued_at: Some(issued_at),
        expires_at: Some(expires_at),
        identity_sig_b64: Some(identity_sig_b64),
        error: None,
    }
}
