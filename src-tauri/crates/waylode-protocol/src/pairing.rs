//! Shared QR pairing verification, key-derived safety codes, and four-step relay
//! enrollment protocol helpers for `waylode-protocol` (Opus M2/M4).
//!
//! Security invariants:
//! - Safety codes are ALWAYS derived deterministically in Rust from the 32-byte
//!   host X25519 public key (`SHA-256("gitpulse-pairing/v1/safety-code\0" || host_x25519_pub)`).
//!   Any QR payload whose embedded `safety_code` disagrees with the key-derived code
//!   is rejected with [`ProtocolError::BindingMismatch`] before any network call.
//! - Pairing QR URLs MUST use `wss://` (plaintext WebSocket schemes are rejected, even for loopback) and
//!   MUST NOT contain embedded credentials.
//! - Returned `DeviceCertificate` v2 blobs from `/v1/enrolments/self` are
//!   cryptographically verified against the Account `IdentityKey` and checked for
//!   exact key binding before persisting `PairedRelayHostRecord`.

use crate::canonical::validate_non_empty_id;
use crate::crypto::{
    issue_device_certificate, sign_relay_request, verify_device_certificate, RelayAuthHeaders,
    RevocationPolicy, DEVICE_CERT_VERSION,
};
use crate::error::{ProtocolError, Result};
use crate::wire::{DeviceCertificate, DeviceKind, SignedRevocationList, MAX_CERT_TTL_SECS};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Current pairing QR schema version.
pub const PAIRING_QR_VERSION: u8 = 1;

/// Maximum lifetime of a single-use pairing QR code (10 minutes in milliseconds).
pub const PAIRING_QR_MAX_TTL_MS: i64 = 10 * 60 * 1000;

/// Domain prefix for deriving 6-digit (`NNN-NNN`) safety codes from a host X25519 public key.
const DOMAIN_SAFETY_CODE: &[u8] = b"gitpulse-pairing/v1/safety-code\0";

/// Raw pairing QR JSON payload scanned from Desktop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingQrPayload {
    /// Schema version (must be `1`).
    pub v: u8,
    /// Desktop host device identifier.
    pub host_id: String,
    /// Optional human-readable host label (e.g. `"host-macbook-pro"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_label: Option<String>,
    /// Relay WebSocket URL (`wss://...`, no embedded credentials).
    pub relay_url: String,
    /// Host static X25519 public key (canonical standard base64 of 32 bytes).
    pub host_x25519_pub_b64: String,
    /// Single-use base64url pairing token (`22..=128` chars).
    pub pairing_token: String,
    /// Optional hint safety code (`NNN-NNN`); if present, MUST match the key-derived code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safety_code: Option<String>,
    /// Optional Account `IdentityKey` Ed25519 public key (standard base64 of 32 bytes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_pub_ed25519_b64: Option<String>,
    /// QR expiration timestamp in Unix milliseconds.
    pub expires_at_ms: i64,
}

/// Verified pairing QR payload produced exclusively by Rust [`verify_pairing_qr`].
///
/// The `safety_code` field is ALWAYS derived in Rust from `host_x25519_pub_b64`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedPairingQr {
    /// Desktop host device identifier.
    pub host_id: String,
    /// Optional human-readable desktop host label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_label: Option<String>,
    /// Normalized `wss://` relay URL.
    pub relay_url: String,
    /// Validated 32-byte host static X25519 public key (standard base64).
    pub host_x25519_pub_b64: String,
    /// Validated single-use pairing token.
    pub pairing_token: String,
    /// Key-derived 6-digit safety code (`NNN-NNN`) computed in Rust.
    pub safety_code: String,
    /// Optional validated 32-byte Account `IdentityKey` Ed25519 public key (standard base64).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_pub_ed25519_b64: Option<String>,
    /// Expiration timestamp in Unix milliseconds.
    pub expires_at_ms: i64,
    /// Always `true` when produced by native Rust verification.
    pub verified_in_native: bool,
}

/// Signed relay HTTP request descriptor returned to native iOS/Android URLSession/HttpURLConnection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedRelayHttpRequest {
    /// Uppercase HTTP method (`"POST"`, `"PUT"`, `"GET"`).
    pub method: String,
    /// Request URI path (e.g. `"/v1/devices/me/enc-key"`).
    pub request_uri: String,
    /// Ed25519 authentication headers (`X-GitPulse-Device`, `X-GitPulse-Timestamp`, `X-GitPulse-Signature`).
    pub headers: RelayRequestHeadersJson,
    /// Optional UTF-8 JSON request body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_json: Option<String>,
}

/// JSON-serializable mirror of [`RelayAuthHeaders`] with exact wire header names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayRequestHeadersJson {
    /// `X-GitPulse-Device` header value.
    #[serde(rename = "X-GitPulse-Device")]
    pub device: String,
    /// `X-GitPulse-Timestamp` header value.
    #[serde(rename = "X-GitPulse-Timestamp")]
    pub timestamp: String,
    /// `X-GitPulse-Signature` header value.
    #[serde(rename = "X-GitPulse-Signature")]
    pub signature: String,
}

impl From<RelayAuthHeaders> for RelayRequestHeadersJson {
    fn from(h: RelayAuthHeaders) -> Self {
        Self {
            device: h.device_id,
            timestamp: h.timestamp_ms.to_string(),
            signature: h.signature_b64,
        }
    }
}

/// Native-only persisted paired host record stored inside iOS Keychain / Android Keystore.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedRelayHostRecord {
    /// Paired desktop host device identifier.
    pub host_id: String,
    /// Human-readable desktop host label.
    pub host_label: String,
    /// Relay WebSocket URL (`wss://...`).
    pub relay_url: String,
    /// Key-derived safety code (`NNN-NNN`).
    pub safety_code: String,
    /// Opaque handle passed to JS for Noise `IK` tunnel setup without exposing raw trust blobs.
    pub cert_handle: String,
    /// Certificate schema version (`2`).
    pub cert_version: u8,
    /// Unix epoch milliseconds when pairing completed.
    pub paired_at_ms: i64,
    /// Certificate expiration timestamp in Unix seconds.
    pub cert_expires_at_sec: i64,
    /// Canonical JSON of the enrolled mobile `DeviceCertificate` v2.
    pub device_cert_json: String,
    /// Canonical JSON of the desktop host `DeviceCertificate` v2 (when returned by relay).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_cert_json: Option<String>,
    /// Pinned Account `IdentityKey` Ed25519 public key (standard base64 of 32 bytes).
    pub identity_pub_ed25519_b64: String,
}

/// Public-only paired host summary safe to cross the JS bridge (Opus M2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedHostSummary {
    /// Paired desktop host device identifier.
    pub host_id: String,
    /// Human-readable desktop host label.
    pub host_label: String,
    /// Relay WebSocket URL (`wss://...`).
    pub relay_url: String,
    /// Key-derived safety code (`NNN-NNN`).
    pub safety_code: String,
    /// Opaque certificate handle resolved natively from Keychain/Keystore.
    pub cert_handle: String,
    /// Certificate schema version (`2`).
    pub cert_version: u8,
    /// Unix epoch milliseconds when pairing completed.
    pub paired_at_ms: i64,
    /// Certificate expiration timestamp in Unix seconds.
    pub cert_expires_at_sec: i64,
}

impl PairedRelayHostRecord {
    /// Projects only public summary fields safe for the JS layer.
    pub fn to_public_summary(&self) -> PairedHostSummary {
        PairedHostSummary {
            host_id: self.host_id.clone(),
            host_label: self.host_label.clone(),
            relay_url: self.relay_url.clone(),
            safety_code: self.safety_code.clone(),
            cert_handle: self.cert_handle.clone(),
            cert_version: self.cert_version,
            paired_at_ms: self.paired_at_ms,
            cert_expires_at_sec: self.cert_expires_at_sec,
        }
    }
}

/// Verified outcome of `GET /v1/enrolments/self`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedEnrollment {
    /// Full native record to persist in iOS Keychain / Android Keystore.
    pub record: PairedRelayHostRecord,
    /// Public summary safe to return across the JS bridge.
    pub summary: PairedHostSummary,
}

/// Raw JSON shape of `GET /v1/enrolments/self` returned by `gitpulse-relay`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrolmentSelfResponse {
    /// Enrollment status (`"pending"`, `"approved"`, `"rejected"`).
    pub status: String,
    /// Base64-encoded JSON of the enrolled mobile [`DeviceCertificate`] v2.
    #[serde(default)]
    pub certificate: Option<String>,
    /// Optional base64-encoded JSON of the desktop host [`DeviceCertificate`] v2.
    #[serde(default)]
    pub host_certificate: Option<String>,
    /// Optional base64-encoded 32-byte Account `IdentityKey` Ed25519 public key.
    #[serde(default)]
    pub identity_public_key: Option<String>,
    /// Optional opaque sealed pairing blob from the host.
    #[serde(default)]
    pub payload: Option<String>,
}

/// Derives the deterministic 6-digit safety code (`NNN-NNN`) from a 32-byte host
/// X25519 public key using domain-separated SHA-256.
pub fn derive_safety_code(host_x25519_pub: &[u8; 32]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(DOMAIN_SAFETY_CODE);
    hasher.update(host_x25519_pub);
    let digest = hasher.finalize();
    let val = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    format!("{:03}-{:03}", val / 1000, val % 1000)
}

/// Decodes a canonical standard base64 32-byte host X25519 public key and derives
/// its 6-digit safety code (`NNN-NNN`).
pub fn derive_safety_code_from_b64(host_x25519_pub_b64: &str) -> Result<String> {
    let key = decode_canonical_key32(host_x25519_pub_b64, "host_x25519_pub_b64")?;
    if key.iter().all(|&b| b == 0) {
        return Err(ProtocolError::InvalidInput(
            "host_x25519_pub_b64 must not be the all-zero key".to_string(),
        ));
    }
    Ok(derive_safety_code(&key))
}

/// Validates and verifies a raw pairing QR JSON string in Rust.
///
/// - Rejects invalid JSON, unsupported versions, non-`wss://` relay URLs, embedded
///   URL credentials, malformed X25519 keys, invalid pairing tokens, expired or
///   over-long (>10 min) TTLs.
/// - Derives the safety code directly from `host_x25519_pub_b64`.
/// - If the untrusted QR payload includes a `safety_code` field that does not match
///   the key-derived code, rejects the payload with [`ProtocolError::BindingMismatch`]
///   before any network call occurs.
pub fn verify_pairing_qr(raw_json: &str, now_ms: i64) -> Result<VerifiedPairingQr> {
    let payload: PairingQrPayload = serde_json::from_str(raw_json)
        .map_err(|e| ProtocolError::Malformed(format!("Invalid QR code JSON: {e}")))?;

    if payload.v != PAIRING_QR_VERSION {
        return Err(ProtocolError::InvalidInput(format!(
            "Unsupported pairing QR version: {}",
            payload.v
        )));
    }

    validate_non_empty_id(&payload.host_id, "host_id", 64)?;
    let relay_url = validate_pairing_relay_url(&payload.relay_url)?;

    let host_x25519_pub =
        decode_canonical_key32(&payload.host_x25519_pub_b64, "host_x25519_pub_b64")?;
    if host_x25519_pub.iter().all(|&b| b == 0) {
        return Err(ProtocolError::InvalidInput(
            "host_x25519_pub_b64 must not be all zeros".to_string(),
        ));
    }

    validate_pairing_token(&payload.pairing_token)?;

    if payload.expires_at_ms <= now_ms {
        return Err(ProtocolError::Expired(
            "pairing QR code has expired; generate a fresh code on Desktop".to_string(),
        ));
    }
    if payload.expires_at_ms > now_ms.saturating_add(PAIRING_QR_MAX_TTL_MS) {
        return Err(ProtocolError::InvalidInput(
            "pairing QR expires_at_ms is more than 10 minutes in the future".to_string(),
        ));
    }

    if let Some(ref id_b64) = payload.identity_pub_ed25519_b64 {
        let _ = decode_canonical_key32(id_b64, "identity_pub_ed25519_b64")?;
    }

    let derived_code = derive_safety_code(&host_x25519_pub);
    if let Some(ref claimed) = payload.safety_code {
        if !is_valid_safety_code_format(claimed) {
            return Err(ProtocolError::InvalidInput(
                "safety_code must match NNN-NNN".to_string(),
            ));
        }
        if claimed != &derived_code {
            return Err(ProtocolError::BindingMismatch(format!(
                "QR safety_code tampered: payload claimed {claimed}, host X25519 key derives {derived_code}"
            )));
        }
    }

    let host_label = payload
        .host_label
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    Ok(VerifiedPairingQr {
        host_id: payload.host_id,
        host_label,
        relay_url,
        host_x25519_pub_b64: payload.host_x25519_pub_b64,
        pairing_token: payload.pairing_token,
        safety_code: derived_code,
        identity_pub_ed25519_b64: payload.identity_pub_ed25519_b64,
        expires_at_ms: payload.expires_at_ms,
        verified_in_native: true,
    })
}

/// Step 1 of relay enrollment (`POST /v1/devices`): builds the JSON registration body.
pub fn build_register_device_body(
    device_name: &str,
    kind: DeviceKind,
    ed25519_pub_b64: &str,
) -> Result<String> {
    let trimmed = device_name.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(ProtocolError::InvalidInput(
            "device_name must be 1..=128 non-empty characters".to_string(),
        ));
    }
    let _ = decode_canonical_key32(ed25519_pub_b64, "ed25519_pub_b64")?;
    let kind_str = match kind {
        DeviceKind::Desktop => "desktop",
        DeviceKind::Mobile => "mobile",
    };
    serde_json::to_string(&serde_json::json!({
        "name": trimmed,
        "kind": kind_str,
        "ed25519_public_key": ed25519_pub_b64,
    }))
    .map_err(|e| ProtocolError::Json(e.to_string()))
}

/// Step 2 of relay enrollment (`PUT /v1/devices/me/enc-key`): builds and Ed25519-signs
/// the X25519 encryption key publication request.
pub fn build_publish_enc_key_request(
    device_id: &str,
    ed25519_seed: &[u8; 32],
    x25519_pub_b64: &str,
    timestamp_ms: i64,
) -> Result<SignedRelayHttpRequest> {
    let _ = decode_canonical_key32(x25519_pub_b64, "x25519_pub_b64")?;
    let body_json = serde_json::to_string(&serde_json::json!({
        "x25519_public_key": x25519_pub_b64,
    }))
    .map_err(|e| ProtocolError::Json(e.to_string()))?;
    let uri = "/v1/devices/me/enc-key";
    let headers = sign_relay_request(
        device_id,
        ed25519_seed,
        "PUT",
        uri,
        timestamp_ms,
        body_json.as_bytes(),
    )?;
    Ok(SignedRelayHttpRequest {
        method: "PUT".to_string(),
        request_uri: uri.to_string(),
        headers: headers.into(),
        body_json: Some(body_json),
    })
}

/// Step 3 of relay enrollment (`POST /v1/enrolments`): builds and Ed25519-signs
/// the enrollment creation request binding the mobile X25519 key, optional hardware
/// P-256 approval key, and pairing token.
pub fn build_create_enrolment_request(
    device_id: &str,
    ed25519_seed: &[u8; 32],
    x25519_pub_b64: &str,
    approval_pub_p256_b64: Option<&str>,
    pairing_token: &str,
    timestamp_ms: i64,
) -> Result<SignedRelayHttpRequest> {
    let _ = decode_canonical_key32(x25519_pub_b64, "x25519_pub_b64")?;
    validate_pairing_token(pairing_token)?;

    let mut map = serde_json::Map::new();
    map.insert(
        "x25519_public_key".to_string(),
        serde_json::Value::String(x25519_pub_b64.to_string()),
    );
    map.insert(
        "pairing_token".to_string(),
        serde_json::Value::String(pairing_token.to_string()),
    );
    if let Some(p256) = approval_pub_p256_b64 {
        let raw = STANDARD
            .decode(p256)
            .map_err(|_| ProtocolError::Malformed("approval_pub_p256_b64".to_string()))?;
        if raw.len() != 33 && raw.len() != 65 {
            return Err(ProtocolError::InvalidInput(
                "approval_pub_p256_b64 must decode to 33 or 65 SEC1 bytes".to_string(),
            ));
        }
        map.insert(
            "approval_pub_p256".to_string(),
            serde_json::Value::String(p256.to_string()),
        );
    }

    let body_json = serde_json::to_string(&serde_json::Value::Object(map))
        .map_err(|e| ProtocolError::Json(e.to_string()))?;
    let uri = "/v1/enrolments";
    let headers = sign_relay_request(
        device_id,
        ed25519_seed,
        "POST",
        uri,
        timestamp_ms,
        body_json.as_bytes(),
    )?;
    Ok(SignedRelayHttpRequest {
        method: "POST".to_string(),
        request_uri: uri.to_string(),
        headers: headers.into(),
        body_json: Some(body_json),
    })
}

/// Step 4 of relay enrollment (`GET /v1/enrolments/self`): builds and Ed25519-signs
/// the enrollment status poll request.
pub fn build_poll_enrolment_request(
    device_id: &str,
    ed25519_seed: &[u8; 32],
    timestamp_ms: i64,
) -> Result<SignedRelayHttpRequest> {
    let uri = "/v1/enrolments/self";
    let headers = sign_relay_request(device_id, ed25519_seed, "GET", uri, timestamp_ms, &[])?;
    Ok(SignedRelayHttpRequest {
        method: "GET".to_string(),
        request_uri: uri.to_string(),
        headers: headers.into(),
        body_json: None,
    })
}

/// Verifies the JSON payload returned by `GET /v1/enrolments/self`, validates the
/// enrolled mobile `DeviceCertificate` v2 (and optional host `DeviceCertificate` v2)
/// against the Account `IdentityKey` and revocation policy, and constructs the
/// native [`PairedRelayHostRecord`] + public [`PairedHostSummary`].
#[allow(clippy::too_many_arguments)]
pub fn verify_enrolment_self_response(
    response_json: &str,
    verified_qr: &VerifiedPairingQr,
    expected_mobile_device_id: &str,
    expected_mobile_ed25519_pub_b64: &str,
    expected_mobile_x25519_pub_b64: &str,
    expected_mobile_p256_pub_b64: Option<&str>,
    pinned_identity_pub_ed25519: Option<&[u8; 32]>,
    revocations: Option<&SignedRevocationList>,
    min_revocation_version: u64,
    now_sec: i64,
    now_ms: i64,
) -> Result<VerifiedEnrollment> {
    let resp: EnrolmentSelfResponse = serde_json::from_str(response_json)
        .map_err(|e| ProtocolError::Json(format!("enrolments/self response: {e}")))?;

    if resp.status != "approved" {
        return Err(ProtocolError::InvalidInput(format!(
            "enrolment not approved yet (status: {})",
            resp.status
        )));
    }

    let cert_b64 = resp.certificate.as_deref().ok_or_else(|| {
        ProtocolError::Malformed("approved enrolment missing certificate field".to_string())
    })?;
    let cert_bytes = STANDARD
        .decode(cert_b64)
        .map_err(|_| ProtocolError::Malformed("enrolment certificate base64".to_string()))?;
    let mobile_cert: DeviceCertificate = serde_json::from_slice(&cert_bytes)
        .map_err(|e| ProtocolError::Json(format!("mobile DeviceCertificate: {e}")))?;

    // Resolve Account IdentityKey: prefer caller-pinned key, then QR key, then response key.
    let identity_pub: [u8; 32] = if let Some(pinned) = pinned_identity_pub_ed25519 {
        *pinned
    } else if let Some(ref qr_id_b64) = verified_qr.identity_pub_ed25519_b64 {
        decode_canonical_key32(qr_id_b64, "qr.identity_pub_ed25519_b64")?
    } else if let Some(ref resp_id_b64) = resp.identity_public_key {
        decode_canonical_key32(resp_id_b64, "enrolment.identity_public_key")?
    } else {
        return Err(ProtocolError::InvalidInput(
            "missing Account IdentityKey Ed25519 public key for certificate verification"
                .to_string(),
        ));
    };

    let policy = match revocations {
        Some(list) => RevocationPolicy::Enforced {
            list,
            min_version: min_revocation_version,
        },
        None => RevocationPolicy::NeverIssued {
            min_version: min_revocation_version,
        },
    };

    verify_device_certificate(&mobile_cert, &identity_pub, policy, now_sec)?;

    if mobile_cert.version != DEVICE_CERT_VERSION {
        return Err(ProtocolError::InvalidInput(format!(
            "expected DeviceCertificate v{DEVICE_CERT_VERSION}, got v{}",
            mobile_cert.version
        )));
    }
    if mobile_cert.kind != DeviceKind::Mobile {
        return Err(ProtocolError::BindingMismatch(
            "enrolled certificate kind must be mobile".to_string(),
        ));
    }
    if mobile_cert.device_id != expected_mobile_device_id {
        return Err(ProtocolError::BindingMismatch(format!(
            "enrolled certificate device_id mismatch: expected {expected_mobile_device_id}, got {}",
            mobile_cert.device_id
        )));
    }
    if mobile_cert.ed25519_pub_b64 != expected_mobile_ed25519_pub_b64 {
        return Err(ProtocolError::BindingMismatch(
            "enrolled certificate ed25519_pub_b64 does not match local device key".to_string(),
        ));
    }
    if mobile_cert.x25519_pub_b64 != expected_mobile_x25519_pub_b64 {
        return Err(ProtocolError::BindingMismatch(
            "enrolled certificate x25519_pub_b64 does not match local device key".to_string(),
        ));
    }
    if let Some(expected_p256) = expected_mobile_p256_pub_b64 {
        if mobile_cert.approval_pub_p256_b64.as_deref() != Some(expected_p256) {
            return Err(ProtocolError::BindingMismatch(
                "enrolled certificate approval_pub_p256_b64 does not match hardware P-256 key"
                    .to_string(),
            ));
        }
    }

    let mut remote_cert_json: Option<String> = None;
    let mut host_label = verified_qr
        .host_label
        .clone()
        .unwrap_or_else(|| verified_qr.host_id.clone());

    if let Some(ref host_cert_b64) = resp.host_certificate {
        let host_cert_bytes = STANDARD
            .decode(host_cert_b64)
            .map_err(|_| ProtocolError::Malformed("host_certificate base64".to_string()))?;
        let host_cert: DeviceCertificate = serde_json::from_slice(&host_cert_bytes)
            .map_err(|e| ProtocolError::Json(format!("host DeviceCertificate: {e}")))?;
        verify_device_certificate(&host_cert, &identity_pub, policy, now_sec)?;
        if host_cert.kind != DeviceKind::Desktop {
            return Err(ProtocolError::BindingMismatch(
                "host_certificate kind must be desktop".to_string(),
            ));
        }
        if host_cert.device_id != verified_qr.host_id {
            return Err(ProtocolError::BindingMismatch(format!(
                "host_certificate device_id mismatch: expected {}, got {}",
                verified_qr.host_id, host_cert.device_id
            )));
        }
        if host_cert.x25519_pub_b64 != verified_qr.host_x25519_pub_b64 {
            return Err(ProtocolError::BindingMismatch(
                "host_certificate x25519_pub_b64 does not match QR host key".to_string(),
            ));
        }
        if !host_cert.name.trim().is_empty() {
            host_label = host_cert.name.clone();
        }
        remote_cert_json = Some(
            serde_json::to_string(&host_cert).map_err(|e| ProtocolError::Json(e.to_string()))?,
        );
    }

    let device_cert_json =
        serde_json::to_string(&mobile_cert).map_err(|e| ProtocolError::Json(e.to_string()))?;
    let cert_handle = format!("native:cert:v2:{}", verified_qr.host_id);
    let record = PairedRelayHostRecord {
        host_id: verified_qr.host_id.clone(),
        host_label,
        relay_url: verified_qr.relay_url.clone(),
        safety_code: verified_qr.safety_code.clone(),
        cert_handle,
        cert_version: mobile_cert.version,
        paired_at_ms: now_ms,
        cert_expires_at_sec: mobile_cert.expires_at,
        device_cert_json,
        remote_cert_json,
        identity_pub_ed25519_b64: STANDARD.encode(identity_pub),
    };
    let summary = record.to_public_summary();

    Ok(VerifiedEnrollment { record, summary })
}

/// Shared desktop host helper: issues a mobile [`DeviceCertificate`] v2 and builds
/// the signed `POST /v1/enrolments/{mobile_device_id}/approve` request matching
/// `src-tauri/tests/remote_relay_e2e.rs`.
#[allow(clippy::too_many_arguments)]
pub fn build_host_enrolment_approval_request(
    identity_seed: &[u8; 32],
    host_device_id: &str,
    host_ed25519_seed: &[u8; 32],
    mobile_device_id: &str,
    mobile_name: &str,
    mobile_ed25519_pub: &[u8; 32],
    mobile_x25519_pub: &[u8; 32],
    mobile_approval_pub_p256_sec1: Option<&[u8]>,
    host_cert: Option<&DeviceCertificate>,
    sealed_payload: &[u8],
    now_sec: i64,
    ttl_sec: i64,
    timestamp_ms: i64,
) -> Result<(DeviceCertificate, SignedRelayHttpRequest)> {
    validate_non_empty_id(mobile_device_id, "mobile_device_id", 64)?;
    if ttl_sec <= 0 || ttl_sec > MAX_CERT_TTL_SECS {
        return Err(ProtocolError::CertTtlExceeded);
    }

    let mobile_cert = issue_device_certificate(
        identity_seed,
        mobile_device_id,
        DeviceKind::Mobile,
        mobile_name,
        mobile_ed25519_pub,
        mobile_x25519_pub,
        mobile_approval_pub_p256_sec1,
        now_sec - 60,
        now_sec + ttl_sec,
    )?;

    let mobile_cert_bytes =
        serde_json::to_vec(&mobile_cert).map_err(|e| ProtocolError::Json(e.to_string()))?;

    let mut body_map = serde_json::Map::new();
    body_map.insert(
        "certificate".to_string(),
        serde_json::Value::String(STANDARD.encode(&mobile_cert_bytes)),
    );
    body_map.insert(
        "payload".to_string(),
        serde_json::Value::String(STANDARD.encode(sealed_payload)),
    );
    if let Some(hc) = host_cert {
        let host_cert_bytes =
            serde_json::to_vec(hc).map_err(|e| ProtocolError::Json(e.to_string()))?;
        body_map.insert(
            "host_certificate".to_string(),
            serde_json::Value::String(STANDARD.encode(&host_cert_bytes)),
        );
    }

    let body_json = serde_json::to_string(&serde_json::Value::Object(body_map))
        .map_err(|e| ProtocolError::Json(e.to_string()))?;
    let uri = format!("/v1/enrolments/{mobile_device_id}/approve");
    let headers = sign_relay_request(
        host_device_id,
        host_ed25519_seed,
        "POST",
        &uri,
        timestamp_ms,
        body_json.as_bytes(),
    )?;

    Ok((
        mobile_cert,
        SignedRelayHttpRequest {
            method: "POST".to_string(),
            request_uri: uri,
            headers: headers.into(),
            body_json: Some(body_json),
        },
    ))
}

fn validate_pairing_relay_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.len() < 7 {
        return Err(ProtocolError::InvalidInput(
            "Invalid pairing QR payload: \"relay_url\" must be a wss:// URL.".to_string(),
        ));
    }
    let prefix = &trimmed[..6];
    if !prefix.eq_ignore_ascii_case("wss://") {
        return Err(ProtocolError::InvalidInput(
            "Invalid pairing QR payload: \"relay_url\" must be a wss:// URL.".to_string(),
        ));
    }
    let rest = &trimmed[6..];
    if rest.is_empty() || rest.bytes().any(|b| b <= b' ' || b == 0x7f) {
        return Err(ProtocolError::InvalidInput(
            "Invalid pairing QR payload: \"relay_url\" is not a valid URL.".to_string(),
        ));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err(ProtocolError::InvalidInput(
            "Invalid pairing QR payload: \"relay_url\" must be a wss:// URL.".to_string(),
        ));
    }
    if authority.contains('@') {
        return Err(ProtocolError::InvalidInput(
            "Invalid pairing QR payload: \"relay_url\" must not contain credentials.".to_string(),
        ));
    }
    // Extract host without port (supporting IPv6 literals like [2001:db8::1]:443).
    let host = if let Some(after_open) = authority.strip_prefix('[') {
        let Some(end) = after_open.find(']') else {
            return Err(ProtocolError::InvalidInput(
                "Invalid pairing QR payload: \"relay_url\" is not a valid URL.".to_string(),
            ));
        };
        &after_open[..end]
    } else {
        authority.split(':').next().unwrap_or("")
    };
    if host.is_empty() {
        return Err(ProtocolError::InvalidInput(
            "Invalid pairing QR payload: \"relay_url\" must be a wss:// URL.".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_pairing_token(token: &str) -> Result<()> {
    if token.len() < 22 || token.len() > 128 {
        return Err(ProtocolError::InvalidInput(
            "Invalid pairing QR payload: \"pairing_token\" must be base64url, 22 to 128 characters."
                .to_string(),
        ));
    }
    if !token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(ProtocolError::InvalidInput(
            "Invalid pairing QR payload: \"pairing_token\" must be base64url, 22 to 128 characters."
                .to_string(),
        ));
    }
    Ok(())
}

fn is_valid_safety_code_format(code: &str) -> bool {
    let bytes = code.as_bytes();
    bytes.len() == 7
        && bytes[0].is_ascii_digit()
        && bytes[1].is_ascii_digit()
        && bytes[2].is_ascii_digit()
        && bytes[3] == b'-'
        && bytes[4].is_ascii_digit()
        && bytes[5].is_ascii_digit()
        && bytes[6].is_ascii_digit()
}

fn decode_canonical_key32(b64: &str, field: &str) -> Result<[u8; 32]> {
    let decoded = STANDARD
        .decode(b64)
        .map_err(|_| ProtocolError::Malformed(format!("{field}: invalid base64")))?;
    let arr: [u8; 32] = decoded.try_into().map_err(|_| {
        ProtocolError::InvalidInput(format!("{field}: must be base64 of exactly 32 bytes"))
    })?;
    if STANDARD.encode(arr) != b64 {
        return Err(ProtocolError::Malformed(format!(
            "{field}: non-canonical base64 encoding"
        )));
    }
    Ok(arr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{
        ed25519_public_from_secret, issue_revocation_list, verify_relay_request,
        x25519_public_from_secret,
    };

    #[test]
    fn safety_code_is_deterministic_and_rejects_tampered_qr() {
        let host_x_pub = x25519_public_from_secret(&[0x42u8; 32]);
        let host_x_b64 = STANDARD.encode(host_x_pub);
        let derived = derive_safety_code(&host_x_pub);
        assert!(is_valid_safety_code_format(&derived));
        assert_eq!(derive_safety_code_from_b64(&host_x_b64).unwrap(), derived);

        let now_ms = 1_800_000_000_000i64;
        let qr = serde_json::json!({
            "v": 1,
            "host_id": "host-macbook-pro",
            "host_label": "MacBook Pro",
            "relay_url": "wss://relay.gitpulse.dev/v1/tunnel/ws",
            "host_x25519_pub_b64": host_x_b64,
            "pairing_token": "abcdefghijklmnopqrstuvwxyz012345",
            "safety_code": derived,
            "expires_at_ms": now_ms + 300_000,
        });

        let verified = verify_pairing_qr(&qr.to_string(), now_ms).expect("valid QR");
        assert_eq!(verified.safety_code, derived);
        assert!(verified.verified_in_native);
        assert_eq!(verified.host_label.as_deref(), Some("MacBook Pro"));

        // Tampered safety code MUST be rejected before any network call
        let tampered_code = if derived == "000-000" {
            "999-999"
        } else {
            "000-000"
        };
        let tampered_qr = serde_json::json!({
            "v": 1,
            "host_id": "host-macbook-pro",
            "relay_url": "wss://relay.gitpulse.dev/v1/tunnel/ws",
            "host_x25519_pub_b64": host_x_b64,
            "pairing_token": "abcdefghijklmnopqrstuvwxyz012345",
            "safety_code": tampered_code,
            "expires_at_ms": now_ms + 300_000,
        });
        let err = verify_pairing_qr(&tampered_qr.to_string(), now_ms).unwrap_err();
        assert!(matches!(err, ProtocolError::BindingMismatch(_)));
    }

    #[test]
    fn verify_pairing_qr_rejects_non_wss_credentials_and_expiry() {
        let host_x_b64 = STANDARD.encode(x25519_public_from_secret(&[0x11u8; 32]));
        let now_ms = 1_800_000_000_000i64;

        let make = |relay_url: &str, expires_at_ms: i64| {
            serde_json::json!({
                "v": 1,
                "host_id": "host-1",
                "relay_url": relay_url,
                "host_x25519_pub_b64": host_x_b64,
                "pairing_token": "abcdefghijklmnopqrstuvwxyz012345",
                "expires_at_ms": expires_at_ms,
            })
            .to_string()
        };

        assert!(verify_pairing_qr(
            &make("ws://127.0.0.1:8080/v1/tunnel/ws", now_ms + 60_000),
            now_ms
        )
        .is_err());
        assert!(
            verify_pairing_qr(&make("https://relay.gitpulse.dev", now_ms + 60_000), now_ms)
                .is_err()
        );
        assert!(verify_pairing_qr(
            &make("wss://u:p@relay.gitpulse.dev/v1/tunnel/ws", now_ms + 60_000),
            now_ms
        )
        .is_err());
        assert!(matches!(
            verify_pairing_qr(
                &make("wss://relay.gitpulse.dev/v1/tunnel/ws", now_ms - 1),
                now_ms
            ),
            Err(ProtocolError::Expired(_))
        ));
        assert!(verify_pairing_qr(
            &make(
                "wss://relay.gitpulse.dev/v1/tunnel/ws",
                now_ms + PAIRING_QR_MAX_TTL_MS + 1
            ),
            now_ms
        )
        .is_err());
    }

    #[test]
    fn four_step_enrollment_and_host_approval_roundtrip() {
        let identity_seed = [0xA1u8; 32];
        let identity_pub = ed25519_public_from_secret(&identity_seed);
        let host_ed_seed = [0xB1u8; 32];
        let host_ed_pub = ed25519_public_from_secret(&host_ed_seed);
        let host_x_pub = x25519_public_from_secret(&[0xB2u8; 32]);
        let mobile_ed_seed = [0xC1u8; 32];
        let mobile_ed_pub = ed25519_public_from_secret(&mobile_ed_seed);
        let mobile_x_pub = x25519_public_from_secret(&[0xC2u8; 32]);
        let p256_sec1 = STANDARD
            .decode("Awu7xei8hL0z0dPOA/+smnR/TBmT/dsuyTpBFqhvAip3")
            .unwrap();

        let now_sec = 1_800_000_000i64;
        let now_ms = now_sec * 1000;

        let qr_json = serde_json::json!({
            "v": 1,
            "host_id": "host-macbook-pro",
            "host_label": "MacBook Pro",
            "relay_url": "wss://relay.gitpulse.dev/v1/tunnel/ws",
            "host_x25519_pub_b64": STANDARD.encode(host_x_pub),
            "identity_pub_ed25519_b64": STANDARD.encode(identity_pub),
            "pairing_token": "tok_enrolment_test_0123456789",
            "expires_at_ms": now_ms + 300_000,
        })
        .to_string();
        let verified_qr = verify_pairing_qr(&qr_json, now_ms).unwrap();

        // Step 1: POST /v1/devices body
        let reg_body = build_register_device_body(
            "iPhone 16 Pro",
            DeviceKind::Mobile,
            &STANDARD.encode(mobile_ed_pub),
        )
        .unwrap();
        assert!(reg_body.contains("\"kind\":\"mobile\""));

        // Step 2: PUT /v1/devices/me/enc-key
        let enc_req = build_publish_enc_key_request(
            "mob-iphone-16",
            &mobile_ed_seed,
            &STANDARD.encode(mobile_x_pub),
            now_ms,
        )
        .unwrap();
        assert_eq!(enc_req.method, "PUT");
        assert_eq!(enc_req.request_uri, "/v1/devices/me/enc-key");
        verify_relay_request(
            &mobile_ed_pub,
            &enc_req.method,
            &enc_req.request_uri,
            now_ms,
            enc_req.body_json.as_deref().unwrap().as_bytes(),
            &enc_req.headers.signature,
        )
        .unwrap();

        // Step 3: POST /v1/enrolments
        let enrol_req = build_create_enrolment_request(
            "mob-iphone-16",
            &mobile_ed_seed,
            &STANDARD.encode(mobile_x_pub),
            Some(&STANDARD.encode(&p256_sec1)),
            &verified_qr.pairing_token,
            now_ms + 10,
        )
        .unwrap();
        assert_eq!(enrol_req.method, "POST");
        assert_eq!(enrol_req.request_uri, "/v1/enrolments");

        // Host approves mobile enrollment using shared logic
        let host_cert = issue_device_certificate(
            &identity_seed,
            "host-macbook-pro",
            DeviceKind::Desktop,
            "MacBook Pro",
            &host_ed_pub,
            &host_x_pub,
            None,
            now_sec - 60,
            now_sec + 7 * 86_400,
        )
        .unwrap();
        let (mobile_cert, approve_req) = build_host_enrolment_approval_request(
            &identity_seed,
            "host-macbook-pro",
            &host_ed_seed,
            "mob-iphone-16",
            "iPhone 16 Pro",
            &mobile_ed_pub,
            &mobile_x_pub,
            Some(&p256_sec1),
            Some(&host_cert),
            b"sealed-pairing-blob",
            now_sec,
            7 * 86_400,
            now_ms + 20,
        )
        .unwrap();
        assert_eq!(
            approve_req.request_uri,
            "/v1/enrolments/mob-iphone-16/approve"
        );
        verify_relay_request(
            &host_ed_pub,
            &approve_req.method,
            &approve_req.request_uri,
            now_ms + 20,
            approve_req.body_json.as_deref().unwrap().as_bytes(),
            &approve_req.headers.signature,
        )
        .unwrap();

        // Step 4: GET /v1/enrolments/self + verify DeviceCertificate v2
        let poll_req =
            build_poll_enrolment_request("mob-iphone-16", &mobile_ed_seed, now_ms + 30).unwrap();
        assert_eq!(poll_req.method, "GET");
        assert_eq!(poll_req.request_uri, "/v1/enrolments/self");

        let rev_list =
            issue_revocation_list(&identity_seed, 1, now_sec - 30, now_sec + 3600, Vec::new())
                .unwrap();

        let self_resp = serde_json::json!({
            "status": "approved",
            "certificate": STANDARD.encode(serde_json::to_vec(&mobile_cert).unwrap()),
            "host_certificate": STANDARD.encode(serde_json::to_vec(&host_cert).unwrap()),
            "identity_public_key": STANDARD.encode(identity_pub),
            "payload": STANDARD.encode(b"sealed-pairing-blob"),
        })
        .to_string();

        let verified = verify_enrolment_self_response(
            &self_resp,
            &verified_qr,
            "mob-iphone-16",
            &STANDARD.encode(mobile_ed_pub),
            &STANDARD.encode(mobile_x_pub),
            Some(&STANDARD.encode(&p256_sec1)),
            Some(&identity_pub),
            Some(&rev_list),
            1,
            now_sec,
            now_ms + 30,
        )
        .unwrap();

        assert_eq!(verified.summary.host_id, "host-macbook-pro");
        assert_eq!(verified.summary.safety_code, verified_qr.safety_code);
        assert_eq!(verified.summary.cert_version, 2);
        assert!(verified.record.remote_cert_json.is_some());
    }
}
