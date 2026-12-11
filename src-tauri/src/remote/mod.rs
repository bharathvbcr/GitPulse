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
use revocations::{PlatformTrustAnchor, RevocationCache, TrustAnchorError, TrustAnchorProvider};
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tunnel::{now_unix_ms, now_unix_secs, write_remote_approval_state, RemoteApprovalState};
use waylode_protocol::crypto::{
    issue_device_certificate, sign_cert_renew_proof, verify_device_certificate,
    verify_key_rotation_proof,
};
use waylode_protocol::wire::{
    ControlPlaneEvent, DeviceCertificate, KeyRotationProofKind, MAX_CERT_TTL_SECS,
};
use zeroize::Zeroizing;

/// Thread-safe registry of paired mobile/peer [`DeviceCertificate`] v2 records on the desktop host.
///
/// Updated atomically when a paired mobile device completes in-tunnel certificate renewal with
/// X25519 static key rotation so subsequent Noise `IK` handshakes and wake-push preview sealing
/// pin to the newly rotated X25519 public key. Desktop's own static key is never rotated here.
#[derive(Debug, Default)]
pub struct PairedPeerRegistry {
    peers: Mutex<HashMap<String, DeviceCertificate>>,
}

impl PairedPeerRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn upsert(&self, cert: DeviceCertificate) {
        let mut guard = self
            .peers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(cert.device_id.clone(), cert);
    }

    pub fn get(&self, device_id: &str) -> Option<DeviceCertificate> {
        let guard = self
            .peers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(device_id).cloned()
    }

    pub fn remove(&self, device_id: &str) -> Option<DeviceCertificate> {
        let mut guard = self
            .peers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(device_id)
    }

    pub fn list(&self) -> Vec<DeviceCertificate> {
        let guard = self
            .peers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.values().cloned().collect()
    }
}

/// Runtime context for fail-closed in-tunnel `DeviceCertificate` v2 renewal with X25519 key rotation.
pub struct CertRenewExecutorContext {
    /// Account `IdentityKey` Ed25519 signing seed used to co-sign renewed certificates and proofs.
    pub identity_ed25519_seed: Zeroizing<[u8; 32]>,
    /// Freshness-enforced revocation list cache.
    pub revocations: Arc<Mutex<RevocationCache>>,
    /// Host registry of paired peer certificates updated upon successful renewal.
    pub peer_registry: Arc<PairedPeerRegistry>,
}

fn cert_renew_error_resp(
    request_id: &str,
    device_id: &str,
    error: impl Into<String>,
) -> ControlPlaneEvent {
    ControlPlaneEvent::CertRenewResp {
        request_id: request_id.to_string(),
        device_id: device_id.to_string(),
        ok: false,
        certificate_b64: None,
        issued_at: None,
        expires_at: None,
        identity_sig_b64: None,
        error: Some(error.into()),
    }
}

/// Handles an inbound [`ControlPlaneEvent::CertRenewReq`] fail-closed on the desktop host:
/// 1. Ensures `device_id` matches the authenticated Noise `IK` tunnel peer (`from_device`).
/// 2. Enforces a fresh `SignedRevocationList` and rejects revoked devices.
/// 3. Verifies the peer's existing [`DeviceCertificate`] in [`PairedPeerRegistry`].
/// 4. Verifies the device-signed X25519 key-rotation possession proof (Ed25519 or hardware P-256),
///    enforcing that `new_x25519_pub_b64` is distinct from the existing static X25519 key.
/// 5. Issues a new 30-day (`MAX_CERT_TTL_SECS`) `DeviceCertificate` v2 bound to the rotated X25519
///    public key and co-signs `cert_renew_signing_bytes` for `POST /v1/devices/me/cert-renew`.
/// 6. Updates [`PairedPeerRegistry`] with the renewed certificate without rotating desktop's own key.
#[allow(clippy::too_many_arguments)]
pub fn execute_cert_renew_request(
    ctx: &CertRenewExecutorContext,
    from_device: &str,
    request_id: &str,
    device_id: &str,
    new_x25519_pub_b64: &str,
    proof_kind: KeyRotationProofKind,
    key_rotation_proof_b64: &str,
    now_secs: i64,
) -> ControlPlaneEvent {
    if request_id.trim().is_empty() {
        return cert_renew_error_resp(request_id, from_device, "missing_request_id");
    }
    if device_id != from_device {
        return cert_renew_error_resp(request_id, from_device, "device_id_mismatch");
    }

    let existing_cert = match ctx.peer_registry.get(from_device) {
        Some(cert) => cert,
        None => return cert_renew_error_resp(request_id, from_device, "unknown_device"),
    };

    // Enforce fresh SignedRevocationList and verify existing certificate under it.
    {
        let rev_guard = ctx
            .revocations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if rev_guard.should_bypass_remote_holds(now_secs) {
            return cert_renew_error_resp(request_id, from_device, "revocation_list_stale");
        }
        if rev_guard.is_revoked(from_device) {
            return cert_renew_error_resp(request_id, from_device, "device_revoked");
        }
        let policy = match rev_guard.enforced_policy(now_secs) {
            Ok(policy) => policy,
            Err(_) => {
                return cert_renew_error_resp(request_id, from_device, "revocation_list_stale");
            }
        };
        if let Err(err) = verify_device_certificate(
            &existing_cert,
            rev_guard.identity_pub_ed25519(),
            policy,
            now_secs,
        ) {
            return cert_renew_error_resp(
                request_id,
                from_device,
                format!("existing_cert_invalid: {err}"),
            );
        }
    }

    // Verify device possession proof & enforce non-zero, strictly rotated X25519 public key.
    let new_x25519_pub = match verify_key_rotation_proof(
        &existing_cert,
        request_id,
        new_x25519_pub_b64,
        proof_kind,
        key_rotation_proof_b64,
    ) {
        Ok(pk) => pk,
        Err(err) => {
            return cert_renew_error_resp(
                request_id,
                from_device,
                format!("invalid_key_rotation_proof: {err}"),
            );
        }
    };

    let ed_pub_vec = match base64::engine::general_purpose::STANDARD
        .decode(existing_cert.ed25519_pub_b64.trim())
    {
        Ok(v) if v.len() == 32 => v,
        _ => {
            return cert_renew_error_resp(
                request_id,
                from_device,
                "stored_cert_invalid_ed25519_pub",
            );
        }
    };
    let mut ed_pub = [0u8; 32];
    ed_pub.copy_from_slice(&ed_pub_vec);

    let p256_sec1 = match existing_cert.approval_pub_p256_b64.as_deref() {
        Some(b64) if !b64.trim().is_empty() => {
            match base64::engine::general_purpose::STANDARD.decode(b64.trim()) {
                Ok(v) => Some(v),
                Err(_) => {
                    return cert_renew_error_resp(
                        request_id,
                        from_device,
                        "stored_cert_invalid_p256_pub",
                    );
                }
            }
        }
        _ => None,
    };

    let issued_at = now_secs;
    let expires_at = issued_at.saturating_add(MAX_CERT_TTL_SECS);
    let renewed_cert = match issue_device_certificate(
        &ctx.identity_ed25519_seed,
        &existing_cert.device_id,
        existing_cert.kind,
        &existing_cert.name,
        &ed_pub,
        &new_x25519_pub,
        p256_sec1.as_deref(),
        issued_at,
        expires_at,
    ) {
        Ok(cert) => cert,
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
        &ctx.identity_ed25519_seed,
        &existing_cert.device_id,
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

    // Update host peer registry with the rotated X25519 certificate.
    ctx.peer_registry.upsert(renewed_cert);

    ControlPlaneEvent::CertRenewResp {
        request_id: request_id.to_string(),
        device_id: existing_cert.device_id,
        ok: true,
        certificate_b64: Some(base64::engine::general_purpose::STANDARD.encode(&cert_json)),
        issued_at: Some(issued_at),
        expires_at: Some(expires_at),
        identity_sig_b64: Some(identity_sig_b64),
        error: None,
    }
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
