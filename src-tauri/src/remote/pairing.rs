//! Canonical desktop pairing module and Tauri IPC commands for Waylode remote
//! mobile enrollment.
//!
//! # Security & Entitlement Invariants
//! 1. **Hard Free/Local Invariant:** every pairing operation enforces
//!    [`evaluate_relay_gate`] BEFORE touching the OS Keychain or opening any
//!    socket. Free-tier or disabled hosts fail closed with
//!    [`EXIT_CODE_FREE_OR_DISABLED`] (`4`).
//! 2. **Platform Trust Anchor Invariant:** production commands always verify
//!    [`PlatformTrustAnchor::verify_ready`] before generating pairing tokens,
//!    issuing certificates, listing devices, or revoking devices. Locked or
//!    unprovisioned Keychains fail closed with an actionable error.
//! 3. **Cryptographic Safety-Code Verification:** safety codes are derived
//!    strictly via `waylode_protocol::crypto::derive_pairing_safety_code` from
//!    `(host_x25519_pub_b64, mobile_x25519_pub_b64, pairing_token)` — desktop
//!    never accepts an unverified or mismatched code.
//! 4. **Short-Lived `DeviceCertificate` v2:** issued mobile certificates carry
//!    a lifetime `<= 30 days` (`MAX_CERT_TTL_SECS`) and bind the mobile
//!    Ed25519, X25519, and hardware P-256 public keys.

use crate::remote::config::{
    evaluate_relay_gate, RelayGateError, RemoteControlConfig, EXIT_CODE_FREE_OR_DISABLED,
};
use crate::remote::revocations::{
    issue_device_certificate, issue_revocation_list, DeviceCertificate, DeviceKind,
    PlatformTrustAnchor, SignedRevocationList, TrustAnchorError, TrustAnchorProvider,
};
use crate::remote::tunnel::{now_unix_ms, now_unix_secs};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use waylode_protocol::crypto::{
    derive_pairing_safety_code, ed25519_public_from_secret, x25519_public_from_secret,
};
use waylode_protocol::wire::MAX_CERT_TTL_SECS;

/// Default lifetime of a single-use pairing QR token (5 minutes).
pub const DEFAULT_PAIRING_TOKEN_TTL_MS: i64 = 5 * 60 * 1000;

/// Maximum lifetime of a single-use pairing QR token (10 minutes, matching mobile parser).
pub const MAX_PAIRING_TOKEN_TTL_MS: i64 = 10 * 60 * 1000;

/// Default lifetime of an issued `SignedRevocationList` (24 hours).
const REVOCATION_LIST_TTL_SECS: i64 = 24 * 60 * 60;

/// Maximum number of pending pairing sessions retained in memory simultaneously.
const MAX_PENDING_PAIRINGS: usize = 16;

/// Structured error returned by desktop pairing operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingError {
    /// Refused by the Free/Local gate (exit code `4`, zero sockets opened).
    FreeOrDisabled(String),
    /// Refused because the OS Keychain / Secret Service is locked.
    KeychainLocked(String),
    /// Refused because the OS trust anchor is unavailable or unprovisioned.
    TrustAnchorUnavailable(String),
    /// Invalid or untrusted configuration / enterprise policy bundle.
    ConfigInvalid(String),
    /// Malformed or invalid caller input.
    InvalidInput(String),
    /// Pairing token not found, already consumed, or expired.
    TokenInvalidOrExpired(String),
    /// User-confirmed safety code did not match the cryptographically derived code.
    SafetyCodeMismatch,
    /// Target device not found during revocation.
    DeviceNotFound(String),
    /// Cryptographic or protocol error from `waylode-protocol`.
    Protocol(String),
}

impl PairingError {
    /// Exit code parity with `wayloded --relay` (`4` for free/disabled/locked-keychain).
    pub fn exit_code(&self) -> Option<i32> {
        match self {
            PairingError::FreeOrDisabled(_)
            | PairingError::KeychainLocked(_)
            | PairingError::TrustAnchorUnavailable(_) => Some(EXIT_CODE_FREE_OR_DISABLED),
            _ => None,
        }
    }
}

impl std::fmt::Display for PairingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PairingError::FreeOrDisabled(msg) => {
                write!(
                    f,
                    "pairing refused (exit {EXIT_CODE_FREE_OR_DISABLED}): {msg}"
                )
            }
            PairingError::KeychainLocked(msg) => {
                write!(
                    f,
                    "pairing refused (exit {EXIT_CODE_FREE_OR_DISABLED}, keychain_locked): {msg}"
                )
            }
            PairingError::TrustAnchorUnavailable(msg) => {
                write!(
                    f,
                    "pairing refused (exit {EXIT_CODE_FREE_OR_DISABLED}, trust_anchor_unavailable): {msg}"
                )
            }
            PairingError::ConfigInvalid(msg) => write!(f, "remote config invalid: {msg}"),
            PairingError::InvalidInput(msg) => write!(f, "invalid pairing input: {msg}"),
            PairingError::TokenInvalidOrExpired(msg) => {
                write!(f, "pairing token invalid or expired: {msg}")
            }
            PairingError::SafetyCodeMismatch => write!(
                f,
                "safety code mismatch: derived safety code does not match confirmed code"
            ),
            PairingError::DeviceNotFound(id) => write!(f, "paired device not found: {id}"),
            PairingError::Protocol(msg) => write!(f, "protocol error: {msg}"),
        }
    }
}

impl std::error::Error for PairingError {}

impl From<RelayGateError> for PairingError {
    fn from(err: RelayGateError) -> Self {
        match err {
            RelayGateError::FreeOrDisabled(msg) => PairingError::FreeOrDisabled(msg),
            RelayGateError::InvalidEnterpriseBundle(msg) | RelayGateError::InvalidRelayUrl(msg) => {
                PairingError::ConfigInvalid(msg)
            }
        }
    }
}

impl From<TrustAnchorError> for PairingError {
    fn from(err: TrustAnchorError) -> Self {
        match err {
            TrustAnchorError::KeychainLocked(msg) => PairingError::KeychainLocked(msg),
            TrustAnchorError::Unavailable(msg) | TrustAnchorError::InvalidKeyMaterial(msg) => {
                PairingError::TrustAnchorUnavailable(msg)
            }
        }
    }
}

/// Pairing QR payload returned by `cmd_remote_start_pairing`.
///
/// Deliberately omits `safety_code`: mobile derives the 6-digit safety code
/// locally from `(host_x25519_pub_b64, mobile_x25519_pub_b64, pairing_token)`
/// via `waylode-protocol`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartPairingResponse {
    pub v: u8,
    pub host_id: String,
    pub relay_url: String,
    pub host_x25519_pub_b64: String,
    pub pairing_token: String,
    pub expires_at_ms: i64,
}

/// Request payload for `cmd_remote_complete_pairing`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletePairingRequest {
    pub pairing_token: String,
    pub mobile_device_id: String,
    pub mobile_device_name: String,
    pub mobile_ed25519_pub_b64: String,
    pub mobile_x25519_pub_b64: String,
    /// Required SEC1-encoded NIST P-256 hardware approval public key (33B or 65B, standard base64).
    pub mobile_approval_pub_p256_b64: String,
    /// 6-digit `DDD-DDD` safety code confirmed by the user on both devices.
    pub confirmed_safety_code: String,
    /// Optional certificate lifetime in seconds (defaults to 30 days; `> 30 days` is rejected).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<i64>,
}

/// Summary of an enrolled device returned by `cmd_remote_list_paired_devices`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedDeviceRecord {
    pub device_id: String,
    pub name: String,
    pub kind: DeviceKind,
    pub created_at: i64,
    pub expires_at: i64,
    pub revoked: bool,
    pub hardware_backed: bool,
}

/// Result returned by `cmd_remote_complete_pairing`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletePairingResponse {
    pub host_id: String,
    pub relay_url: String,
    pub device_cert: DeviceCertificate,
    pub host_cert: DeviceCertificate,
    pub paired_device: PairedDeviceRecord,
}

/// Result returned by `cmd_remote_revoke_device`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokeDeviceResponse {
    pub device_id: String,
    pub revocation_list: SignedRevocationList,
}

#[derive(Debug, Clone)]
struct PendingPairingSession {
    host_id: String,
    relay_url: String,
    host_x25519_pub_b64: String,
    expires_at_ms: i64,
}

/// Stateful desktop pairing coordinator.
///
/// Production Tauri commands share a process-wide instance via
/// [`global_pairing_service`]; tests instantiate isolated instances directly.
#[derive(Debug, Default)]
pub struct PairingService {
    pending: HashMap<String, PendingPairingSession>,
    devices: HashMap<String, PairedDeviceRecord>,
    revocation_version: u64,
}

impl PairingService {
    pub fn new() -> Self {
        Self::default()
    }

    /// Generates a short-lived, single-use pairing QR payload after verifying
    /// entitlement (`evaluate_relay_gate`) and OS Keychain readiness
    /// (`TrustAnchorProvider::verify_ready`).
    pub fn start_pairing(
        &mut self,
        cfg: &RemoteControlConfig,
        pinned_org_key: Option<&ed25519_dalek::VerifyingKey>,
        trust: &dyn TrustAnchorProvider,
        now_secs: i64,
        now_ms: i64,
    ) -> Result<StartPairingResponse, PairingError> {
        let effective = evaluate_relay_gate(cfg, pinned_org_key, now_secs)?;
        trust.verify_ready()?;

        let host_ed_seed = trust.host_device_ed25519_seed()?;
        let host_x_secret = trust.host_noise_static_x25519()?;
        let host_id = derive_host_device_id(&host_ed_seed);
        let host_x_pub = x25519_public_from_secret(&host_x_secret);
        let host_x25519_pub_b64 = base64::engine::general_purpose::STANDARD.encode(host_x_pub);

        self.prune_expired_pending(now_ms);
        if self.pending.len() >= MAX_PENDING_PAIRINGS {
            // Evict the oldest expiring token to keep memory bounded.
            if let Some(oldest_key) = self
                .pending
                .iter()
                .min_by_key(|(_, session)| session.expires_at_ms)
                .map(|(k, _)| k.clone())
            {
                self.pending.remove(&oldest_key);
            }
        }

        let pairing_token = generate_pairing_token()?;
        let expires_at_ms = now_ms.saturating_add(DEFAULT_PAIRING_TOKEN_TTL_MS);

        self.pending.insert(
            pairing_token.clone(),
            PendingPairingSession {
                host_id: host_id.clone(),
                relay_url: effective.relay_url.clone(),
                host_x25519_pub_b64: host_x25519_pub_b64.clone(),
                expires_at_ms,
            },
        );

        Ok(StartPairingResponse {
            v: 1,
            host_id,
            relay_url: effective.relay_url,
            host_x25519_pub_b64,
            pairing_token,
            expires_at_ms,
        })
    }

    /// Completes pairing by verifying the single-use token, checking the
    /// cryptographically derived 6-digit safety code, and minting a `<= 30 day`
    /// `DeviceCertificate` v2 binding the mobile Ed25519, X25519, and hardware
    /// P-256 public keys.
    #[allow(clippy::too_many_arguments)]
    pub fn complete_pairing(
        &mut self,
        cfg: &RemoteControlConfig,
        pinned_org_key: Option<&ed25519_dalek::VerifyingKey>,
        trust: &dyn TrustAnchorProvider,
        req: CompletePairingRequest,
        now_secs: i64,
        now_ms: i64,
    ) -> Result<CompletePairingResponse, PairingError> {
        let _effective = evaluate_relay_gate(cfg, pinned_org_key, now_secs)?;
        trust.verify_ready()?;

        self.prune_expired_pending(now_ms);
        let session = self
            .pending
            .get(&req.pairing_token)
            .cloned()
            .ok_or_else(|| {
                PairingError::TokenInvalidOrExpired(
                    "unknown, already-used, or expired pairing token".into(),
                )
            })?;

        if session.expires_at_ms <= now_ms
            || session.expires_at_ms > now_ms.saturating_add(MAX_PAIRING_TOKEN_TTL_MS)
        {
            self.pending.remove(&req.pairing_token);
            return Err(PairingError::TokenInvalidOrExpired(
                "pairing token has expired; generate a fresh QR code".into(),
            ));
        }

        let expected_safety_code = derive_pairing_safety_code(
            &session.host_x25519_pub_b64,
            &req.mobile_x25519_pub_b64,
            &req.pairing_token,
        )
        .map_err(|e| PairingError::InvalidInput(e.to_string()))?;

        if !constant_time_str_eq(
            expected_safety_code.as_bytes(),
            req.confirmed_safety_code.trim().as_bytes(),
        ) {
            return Err(PairingError::SafetyCodeMismatch);
        }

        let ttl_secs = req.ttl_secs.unwrap_or(MAX_CERT_TTL_SECS);
        if ttl_secs <= 0 || ttl_secs > MAX_CERT_TTL_SECS {
            return Err(PairingError::InvalidInput(format!(
                "certificate ttl_secs must be in 1..={MAX_CERT_TTL_SECS} (30 days), got {ttl_secs}"
            )));
        }

        let mobile_ed_pub = decode_fixed_32(&req.mobile_ed25519_pub_b64, "mobile_ed25519_pub_b64")?;
        let mobile_x_pub = decode_fixed_32(&req.mobile_x25519_pub_b64, "mobile_x25519_pub_b64")?;
        let mobile_p256_sec1 = base64::engine::general_purpose::STANDARD
            .decode(req.mobile_approval_pub_p256_b64.trim())
            .map_err(|_| {
                PairingError::InvalidInput(
                    "mobile_approval_pub_p256_b64 is not valid base64".into(),
                )
            })?;
        if mobile_p256_sec1.len() != 33 && mobile_p256_sec1.len() != 65 {
            return Err(PairingError::InvalidInput(
                "mobile_approval_pub_p256_b64 must be 33-byte compressed or 65-byte uncompressed SEC1"
                    .into(),
            ));
        }

        let identity_seed = trust.account_identity_ed25519_seed()?;
        let host_ed_seed = trust.host_device_ed25519_seed()?;
        let host_x_secret = trust.host_noise_static_x25519()?;
        let host_ed_pub = ed25519_public_from_secret(&host_ed_seed);
        let host_x_pub = x25519_public_from_secret(&host_x_secret);

        let expires_at = now_secs.saturating_add(ttl_secs);
        let device_cert = issue_device_certificate(
            &identity_seed,
            &req.mobile_device_id,
            DeviceKind::Mobile,
            &req.mobile_device_name,
            &mobile_ed_pub,
            &mobile_x_pub,
            Some(&mobile_p256_sec1),
            now_secs,
            expires_at,
        )
        .map_err(|e| PairingError::Protocol(e.to_string()))?;

        let host_cert = issue_device_certificate(
            &identity_seed,
            &session.host_id,
            DeviceKind::Desktop,
            "Waylode Desktop Host",
            &host_ed_pub,
            &host_x_pub,
            None,
            now_secs,
            expires_at,
        )
        .map_err(|e| PairingError::Protocol(e.to_string()))?;

        // Single-use token is consumed only after all checks & certificate issuance succeed.
        self.pending.remove(&req.pairing_token);

        let paired_device = PairedDeviceRecord {
            device_id: device_cert.device_id.clone(),
            name: device_cert.name.clone(),
            kind: device_cert.kind,
            created_at: device_cert.created_at,
            expires_at: device_cert.expires_at,
            revoked: false,
            hardware_backed: true,
        };
        self.devices
            .insert(paired_device.device_id.clone(), paired_device.clone());

        Ok(CompletePairingResponse {
            host_id: session.host_id,
            relay_url: session.relay_url,
            device_cert,
            host_cert,
            paired_device,
        })
    }

    /// Lists all paired devices after verifying entitlement and OS Keychain readiness.
    pub fn list_paired_devices(
        &self,
        cfg: &RemoteControlConfig,
        pinned_org_key: Option<&ed25519_dalek::VerifyingKey>,
        trust: &dyn TrustAnchorProvider,
        now_secs: i64,
    ) -> Result<Vec<PairedDeviceRecord>, PairingError> {
        let _effective = evaluate_relay_gate(cfg, pinned_org_key, now_secs)?;
        trust.verify_ready()?;

        let mut list: Vec<PairedDeviceRecord> = self.devices.values().cloned().collect();
        list.sort_by(|a, b| a.device_id.cmp(&b.device_id));
        Ok(list)
    }

    /// Revokes a paired device and issues a strictly monotonic Account
    /// `IdentityKey`-signed [`SignedRevocationList`].
    pub fn revoke_device(
        &mut self,
        cfg: &RemoteControlConfig,
        pinned_org_key: Option<&ed25519_dalek::VerifyingKey>,
        trust: &dyn TrustAnchorProvider,
        device_id: &str,
        now_secs: i64,
    ) -> Result<RevokeDeviceResponse, PairingError> {
        let _effective = evaluate_relay_gate(cfg, pinned_org_key, now_secs)?;
        trust.verify_ready()?;

        let trimmed = device_id.trim();
        if trimmed.is_empty() {
            return Err(PairingError::InvalidInput(
                "device_id must be non-empty".into(),
            ));
        }
        let record = self
            .devices
            .get_mut(trimmed)
            .ok_or_else(|| PairingError::DeviceNotFound(trimmed.to_string()))?;
        record.revoked = true;

        let revoked_ids: Vec<String> = self
            .devices
            .values()
            .filter(|d| d.revoked)
            .map(|d| d.device_id.clone())
            .collect();

        let identity_seed = trust.account_identity_ed25519_seed()?;
        let next_version = self.revocation_version.saturating_add(1);
        let revocation_list = issue_revocation_list(
            &identity_seed,
            next_version,
            now_secs,
            now_secs.saturating_add(REVOCATION_LIST_TTL_SECS),
            revoked_ids,
        )
        .map_err(|e| PairingError::Protocol(e.to_string()))?;
        self.revocation_version = next_version;

        Ok(RevokeDeviceResponse {
            device_id: trimmed.to_string(),
            revocation_list,
        })
    }

    fn prune_expired_pending(&mut self, now_ms: i64) {
        self.pending
            .retain(|_, session| session.expires_at_ms > now_ms);
    }
}

fn global_pairing_service() -> &'static Mutex<PairingService> {
    static SERVICE: OnceLock<Mutex<PairingService>> = OnceLock::new();
    SERVICE.get_or_init(|| Mutex::new(PairingService::new()))
}

fn load_production_config_and_anchor(
) -> Result<(RemoteControlConfig, PlatformTrustAnchor), PairingError> {
    let config_dir = crate::tool_config::default_config_dir().ok_or_else(|| {
        PairingError::ConfigInvalid("application config directory unavailable".into())
    })?;
    let cfg =
        RemoteControlConfig::load_from_dir(&config_dir).map_err(PairingError::ConfigInvalid)?;
    // Enforce evaluate_relay_gate before touching any Keychain API.
    let effective = evaluate_relay_gate(&cfg, None, now_unix_secs())?;
    let trust = PlatformTrustAnchor::new(&effective.keychain_access_group);
    Ok((cfg, trust))
}

fn derive_host_device_id(host_ed25519_seed: &[u8; 32]) -> String {
    let pub_bytes = ed25519_public_from_secret(host_ed25519_seed);
    let digest = Sha256::digest(pub_bytes);
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    format!("host-{hex}")
}

fn generate_pairing_token() -> Result<String, PairingError> {
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw)
        .map_err(|e| PairingError::Protocol(format!("OS CSPRNG unavailable: {e}")))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw))
}

fn decode_fixed_32(b64: &str, field: &str) -> Result<[u8; 32], PairingError> {
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|_| PairingError::InvalidInput(format!("{field} is not valid base64")))?;
    decoded
        .try_into()
        .map_err(|_| PairingError::InvalidInput(format!("{field} must be exactly 32 bytes")))
}

fn constant_time_str_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Starts a short-lived, single-use mobile pairing session on desktop.
///
/// Fails closed on `Tier::Free`, disabled remote-control opt-in, or locked /
/// unprovisioned OS Keychains without opening any network socket.
#[cfg_attr(feature = "gui", tauri::command(async))]
pub fn cmd_remote_start_pairing() -> Result<StartPairingResponse, String> {
    let (cfg, trust) = load_production_config_and_anchor().map_err(|e| e.to_string())?;
    let mut svc = global_pairing_service()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    svc.start_pairing(&cfg, None, &trust, now_unix_secs(), now_unix_ms())
        .map_err(|e| e.to_string())
}

/// Verifies the single-use pairing token and locally-derived 6-digit safety
/// code, then mints a `<= 30 day` `DeviceCertificate` v2 for the mobile device.
#[cfg_attr(feature = "gui", tauri::command(async))]
pub fn cmd_remote_complete_pairing(
    request: CompletePairingRequest,
) -> Result<CompletePairingResponse, String> {
    let (cfg, trust) = load_production_config_and_anchor().map_err(|e| e.to_string())?;
    let mut svc = global_pairing_service()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    svc.complete_pairing(&cfg, None, &trust, request, now_unix_secs(), now_unix_ms())
        .map_err(|e| e.to_string())
}

/// Lists paired mobile devices enrolled on this desktop host.
#[cfg_attr(feature = "gui", tauri::command(async))]
pub fn cmd_remote_list_paired_devices() -> Result<Vec<PairedDeviceRecord>, String> {
    let (cfg, trust) = load_production_config_and_anchor().map_err(|e| e.to_string())?;
    let svc = global_pairing_service()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    svc.list_paired_devices(&cfg, None, &trust, now_unix_secs())
        .map_err(|e| e.to_string())
}

/// Revokes a paired mobile device and issues an updated monotonic
/// Account `IdentityKey`-signed `SignedRevocationList`.
#[cfg_attr(feature = "gui", tauri::command(async))]
pub fn cmd_remote_revoke_device(device_id: String) -> Result<RevokeDeviceResponse, String> {
    let (cfg, trust) = load_production_config_and_anchor().map_err(|e| e.to_string())?;
    let mut svc = global_pairing_service()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    svc.revoke_device(&cfg, None, &trust, &device_id, now_unix_secs())
        .map_err(|e| e.to_string())
}
