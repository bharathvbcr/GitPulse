//! `pty.input` RCE gate and read-only lossy PTY streaming buffer (Opus P0-7 / R7).
//!
//! All P-256 step-up signature, certificate, and mandatory revocation checks
//! delegate strictly to `waylode-protocol` (zero local crypto duplication).
//!
//! # Security Model (Opus P0-7)
//!
//! Writing bytes to a live PTY is remote code execution. Therefore:
//! 1. **Read-only PTY streaming is the default** (`LossyPtyStreamBuffer`, `<= 16 KiB`
//!    chunk cap, lossy drop-oldest so a slow mobile link never stalls `waylode-ptyd`).
//! 2. **`pty.input` is gated behind a separate entitlement and is OFF by default.**
//! 3. Even when entitled, every `pty.input` authorization MUST present:
//!    - an active, in-memory, Desktop-granted, time-boxed [`PtyInputConsentToken`]
//!      bound to `(session_id, mobile_device_id)` (never read from an agent-writable file);
//!    - a fresh mobile hardware **P-256** [`SignedApprovalDecision`] verified via
//!      `waylode_protocol::crypto::verify_approval_decision` against the
//!      Keychain-pinned Account `IdentityKey` and mandatory non-stale [`RevocationCache`];
//!    - an unspent nonce and valid payload digest (`<= 16 KiB`).
//! 4. Every attempt (both allowed and denied) is appended to [`PtyAuditEntry`]
//!    log with its SHA-256 digest and outcome (never logging raw keystrokes).
//!
//! # Accepted Residual Risk (Opus Review Board #23)
//!
//! Within an active Desktop-granted, time-boxed consent window (after initial
//! biometric step-up authorization), individual interactive keystrokes are
//! authenticated by the Noise `IK` tunnel and audited rather than prompting
//! biometrics per keystroke. Consent tokens remain strictly bounded in time
//! (`<= 15m`), session-scoped, device-scoped, and revocable immediately by Desktop.

use crate::remote::config::RemoteApprovalPolicy;
use crate::remote::revocations::RevocationCache;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use waylode_protocol::canonical::{hex_encode, input_sha256_hex};
use waylode_protocol::crypto::{verify_approval_decision, RevocationPolicy};
use waylode_protocol::wire::{
    ApprovalDecisionKind, DeviceCertificate, SignedApprovalDecision, MAX_PTY_FRAME_BYTES,
};

/// Canonical tool name used when hashing the `PtyInputUnlock` payload so mobile
/// `WaylodeCrypto.presentApprovalSheet` and host [`PtyInputGate::unlock_session`]
/// produce identical SHA-256 digests.
pub const PTY_INPUT_UNLOCK_TOOL_NAME: &str = "pty_input_unlock";

/// Computes the canonical SHA-256 digest binding `(session_id, consent_token_id)`
/// for a session-scoped hardware P-256 [`PtyInputUnlockRequest`].
pub fn pty_unlock_digest(
    session_id: &str,
    consent_token_id: &str,
) -> Result<String, PtyGateDenial> {
    let payload = serde_json::json!({
        "consent_grant_id": consent_token_id,
        "session_key": session_id,
    });
    input_sha256_hex(PTY_INPUT_UNLOCK_TOOL_NAME, &payload, "")
        .map_err(|e| PtyGateDenial::ProtocolVerificationFailed(e.to_string()))
}

/// Re-exported `<= 16 KiB` PTY chunk ceiling from `waylode-protocol`.
pub const MAX_PTY_CHUNK_BYTES: usize = MAX_PTY_FRAME_BYTES;

/// Maximum time-box for a Desktop-granted `pty.input` consent token (15 min).
pub const MAX_PTY_CONSENT_TTL_SECS: i64 = 15 * 60;
pub(super) const MAX_USED_NONCES: usize = 4096;
const MAX_PTY_CONSENTS: usize = 1024;
const MAX_PTY_AUDIT_ENTRIES: usize = 1024;

/// Bounded FIFO replay cache preventing unbounded memory growth across long-lived gates.
#[derive(Debug)]
pub(super) struct BoundedNonceSet {
    order: VecDeque<String>,
    seen: HashSet<String>,
    max_entries: usize,
}

impl BoundedNonceSet {
    pub(super) fn with_capacity(max_entries: usize) -> Self {
        Self {
            order: VecDeque::new(),
            seen: HashSet::new(),
            max_entries: max_entries.max(1),
        }
    }

    pub(super) fn insert(&mut self, nonce: String) -> bool {
        if self.seen.contains(&nonce) {
            return false;
        }
        while self.seen.len() >= self.max_entries {
            if let Some(oldest) = self.order.pop_front() {
                self.seen.remove(&oldest);
            } else {
                break;
            }
        }
        self.order.push_back(nonce.clone());
        self.seen.insert(nonce)
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.seen.len()
    }

    #[cfg(test)]
    pub(super) fn contains(&self, nonce: &str) -> bool {
        self.seen.contains(nonce)
    }
}

/// Lossy drop-oldest buffer for read-only mobile PTY streaming (`<= 16 KiB` per chunk).
///
/// Guarantees a slow or disconnected mobile client can never apply backpressure
/// to `waylode-ptyd`.
#[derive(Debug)]
pub struct LossyPtyStreamBuffer {
    max_chunks: usize,
    queue: VecDeque<Vec<u8>>,
    dropped_chunks: u64,
    dropped_bytes: u64,
}

impl LossyPtyStreamBuffer {
    pub fn new(max_chunks: usize) -> Self {
        Self {
            max_chunks: max_chunks.max(1),
            queue: VecDeque::new(),
            dropped_chunks: 0,
            dropped_bytes: 0,
        }
    }

    /// Pushes PTY output bytes, slicing into `<= 16 KiB` chunks and dropping
    /// the oldest queued chunks when at capacity.
    pub fn push(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        for slice in data.chunks(MAX_PTY_CHUNK_BYTES) {
            if self.queue.len() >= self.max_chunks {
                if let Some(evicted) = self.queue.pop_front() {
                    self.dropped_chunks += 1;
                    self.dropped_bytes += evicted.len() as u64;
                }
            }
            self.queue.push_back(slice.to_vec());
        }
    }

    pub fn pop(&mut self) -> Option<Vec<u8>> {
        self.queue.pop_front()
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub fn dropped_chunks(&self) -> u64 {
        self.dropped_chunks
    }

    pub fn dropped_bytes(&self) -> u64 {
        self.dropped_bytes
    }
}

/// In-memory Desktop-granted, time-boxed consent token authorizing one mobile
/// device to send step-up-authorized `pty.input` to one specific terminal session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtyInputConsentToken {
    pub token_id: String,
    pub session_id: String,
    pub mobile_device_id: String,
    pub granted_at: i64,
    pub expires_at: i64,
}

/// Mobile request to unlock interactive PTY input for an active Desktop-granted
/// consent window via one hardware P-256 [`SignedApprovalDecision`]
/// (`ticket_id == consent_token_id`, `input_sha256 == pty_unlock_digest(session_id, consent_token_id)`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtyInputUnlockRequest {
    pub session_id: String,
    pub consent_token_id: String,
    /// Hardware P-256 step-up authorization verified via `waylode-protocol`.
    pub step_up: SignedApprovalDecision,
}

/// Interactive `pty_input` frame carried over an authenticated Noise `IK` tunnel
/// after a valid [`PtyInputUnlockRequest`] has unlocked the consent window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtySessionInputRequest {
    pub session_id: String,
    pub consent_token_id: String,
    /// Authenticated peer device identifier from the Noise `IK` tunnel.
    pub device_id: String,
    /// Base64-encoded raw bytes to write (`<= 16 KiB` decoded).
    pub payload_b64: String,
}

/// Mobile request to inject keystrokes into a PTY session with a per-payload
/// hardware P-256 [`SignedApprovalDecision`] (`ticket_id == consent_token_id`,
/// `input_sha256 == sha256(payload)`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedPtyInputRequest {
    pub session_id: String,
    pub consent_token_id: String,
    /// Base64-encoded raw bytes to write (`<= 16 KiB` decoded).
    pub payload_b64: String,
    /// Hardware P-256 step-up authorization verified via `waylode-protocol`.
    pub step_up: SignedApprovalDecision,
}

/// Why a `pty.input` request was refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PtyGateDenial {
    EntitlementDisabled,
    EnterprisePolicyDenied,
    ConsentMissing,
    ConsentExpired,
    ConsentSessionMismatch,
    ConsentDeviceMismatch,
    UnlockRequired,
    DeviceRevoked,
    PayloadInvalidBase64,
    PayloadEmpty,
    PayloadTooLarge,
    StepUpMustAllowOnce,
    NonceReplayed,
    ProtocolVerificationFailed(String),
    /// The system entropy source failed, so no consent token was minted.
    EntropyUnavailable(String),
}

impl std::fmt::Display for PtyGateDenial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PtyGateDenial::EntitlementDisabled => {
                write!(f, "pty.input is disabled by default (entitlement off)")
            }
            PtyGateDenial::EnterprisePolicyDenied => {
                write!(f, "enterprise policy forbids remote pty.input")
            }
            PtyGateDenial::ConsentMissing => {
                write!(f, "no active Desktop-granted pty.input consent token")
            }
            PtyGateDenial::ConsentExpired => write!(f, "Desktop pty.input consent token expired"),
            PtyGateDenial::ConsentSessionMismatch => {
                write!(f, "consent token is bound to a different terminal session")
            }
            PtyGateDenial::ConsentDeviceMismatch => {
                write!(f, "consent token is bound to a different mobile device")
            }
            PtyGateDenial::UnlockRequired => {
                write!(
                    f,
                    "pty.input requires a verified P-256 PtyInputUnlock handshake for this consent window"
                )
            }
            PtyGateDenial::DeviceRevoked => {
                write!(f, "mobile device has been revoked; pty.input refused")
            }
            PtyGateDenial::PayloadInvalidBase64 => write!(f, "payload_b64 is invalid base64"),
            PtyGateDenial::PayloadEmpty => write!(f, "pty.input payload is empty"),
            PtyGateDenial::PayloadTooLarge => {
                write!(f, "pty.input payload exceeds {MAX_PTY_CHUNK_BYTES} bytes")
            }
            PtyGateDenial::StepUpMustAllowOnce => {
                write!(f, "pty.input step-up decision must be allow_once")
            }
            PtyGateDenial::NonceReplayed => {
                write!(f, "pty.input step-up nonce already used")
            }
            PtyGateDenial::ProtocolVerificationFailed(reason) => {
                write!(f, "waylode-protocol verification failed: {reason}")
            }
            PtyGateDenial::EntropyUnavailable(reason) => {
                write!(
                    f,
                    "no consent token minted: system randomness unavailable: {reason}"
                )
            }
        }
    }
}

impl std::error::Error for PtyGateDenial {}

/// `ptyc_` plus 128 random bits, hex-encoded. Fails closed: a failed entropy
/// source mints nothing, rather than the all-zero id anyone could guess and
/// present as a consent token. `fill` is the entropy source.
fn consent_token_id(
    fill: impl FnOnce(&mut [u8]) -> Result<(), getrandom::Error>,
) -> Result<String, PtyGateDenial> {
    let mut raw_id = [0u8; 16];
    fill(&mut raw_id).map_err(|e| PtyGateDenial::EntropyUnavailable(e.to_string()))?;
    Ok(format!("ptyc_{}", hex_encode(&raw_id)))
}

#[cfg(test)]
mod consent_token_id_tests {
    use super::{consent_token_id, PtyGateDenial};

    /// Before: the failed fill was discarded and the token id was `ptyc_` plus
    /// 32 zeros.
    #[test]
    fn a_failed_entropy_source_mints_no_consent_token() {
        let err = consent_token_id(|_| Err(getrandom::Error::UNSUPPORTED)).unwrap_err();
        assert!(matches!(err, PtyGateDenial::EntropyUnavailable(_)), "{err}");
    }

    #[test]
    fn a_working_entropy_source_mints_a_prefixed_hex_id() {
        let id = consent_token_id(|buf| {
            buf.fill(0xcd);
            Ok(())
        })
        .unwrap();
        assert_eq!(id, format!("ptyc_{}", "cd".repeat(16)));
    }
}

/// Structured audit record emitted for every `pty.input` evaluation (Opus P0-7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtyAuditEntry {
    pub timestamp_secs: i64,
    pub host_id: String,
    pub session_id: String,
    pub device_id: String,
    pub consent_token_id: String,
    pub payload_sha256: String,
    pub payload_bytes: usize,
    pub allowed: bool,
    pub denial_reason: Option<String>,
}

/// Policy and state enforcing Opus P0-7 for `pty.input`.
pub struct PtyInputGate {
    host_id: String,
    /// Separate entitlement, OFF by default.
    pty_input_entitled: bool,
    enterprise_policy: RemoteApprovalPolicy,
    consents: Mutex<HashMap<String, PtyInputConsentToken>>,
    /// Active P-256-unlocked windows keyed by `(consent_token_id, session_id, device_id) -> expires_at`.
    unlocked_windows: Mutex<HashMap<(String, String, String), i64>>,
    used_nonces: Mutex<BoundedNonceSet>,
    audit_log: Mutex<VecDeque<PtyAuditEntry>>,
}

impl PtyInputGate {
    pub fn new(
        host_id: impl Into<String>,
        pty_input_entitled: bool,
        enterprise_policy: RemoteApprovalPolicy,
    ) -> Self {
        Self {
            host_id: host_id.into(),
            pty_input_entitled,
            enterprise_policy,
            consents: Mutex::new(HashMap::new()),
            unlocked_windows: Mutex::new(HashMap::new()),
            used_nonces: Mutex::new(BoundedNonceSet::with_capacity(MAX_USED_NONCES)),
            audit_log: Mutex::new(VecDeque::new()),
        }
    }

    /// Safe default: read-only PTY streaming only (`pty_input_entitled = false`).
    pub fn default_readonly(host_id: impl Into<String>) -> Self {
        Self::new(host_id, false, RemoteApprovalPolicy::Allow)
    }

    pub fn is_entitled(&self) -> bool {
        self.pty_input_entitled && self.enterprise_policy != RemoteApprovalPolicy::Deny
    }

    /// Grants an in-memory, time-boxed Desktop consent token for one session and
    /// one mobile device. Refuses if `pty_input` entitlement is off.
    pub fn grant_desktop_consent(
        &self,
        session_id: impl Into<String>,
        mobile_device_id: impl Into<String>,
        ttl_secs: i64,
        now_secs: i64,
    ) -> Result<PtyInputConsentToken, PtyGateDenial> {
        if !self.pty_input_entitled {
            return Err(PtyGateDenial::EntitlementDisabled);
        }
        if self.enterprise_policy == RemoteApprovalPolicy::Deny {
            return Err(PtyGateDenial::EnterprisePolicyDenied);
        }
        let clamped_ttl = ttl_secs.clamp(1, MAX_PTY_CONSENT_TTL_SECS);
        let token_id = consent_token_id(getrandom::fill)?;
        let token = PtyInputConsentToken {
            token_id: token_id.clone(),
            session_id: session_id.into(),
            mobile_device_id: mobile_device_id.into(),
            granted_at: now_secs,
            expires_at: now_secs + clamped_ttl,
        };
        let mut consents = self
            .consents
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        consents.retain(|_, existing| now_secs < existing.expires_at);
        while consents.len() >= MAX_PTY_CONSENTS {
            let Some(oldest_key) = consents
                .iter()
                .min_by_key(|(k, v)| (v.granted_at, v.expires_at, (*k).clone()))
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            consents.remove(&oldest_key);
        }
        consents.insert(token_id, token.clone());
        Ok(token)
    }

    /// Immediately revokes a Desktop consent token and any unlocked windows bound to it.
    pub fn revoke_consent(&self, token_id: &str) -> bool {
        let removed = self
            .consents
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(token_id)
            .is_some();
        self.unlocked_windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|(tok, _, _), _| tok != token_id);
        removed
    }

    /// Explicitly relocks a previously unlocked `(consent_token_id, session_id, device_id)` window.
    pub fn lock_session(&self, consent_token_id: &str, session_id: &str, device_id: &str) -> bool {
        self.unlocked_windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&(
                consent_token_id.to_string(),
                session_id.to_string(),
                device_id.to_string(),
            ))
            .is_some()
    }

    /// Returns whether `(consent_token_id, session_id, device_id)` currently has an unexpired P-256 unlock window.
    pub fn is_window_unlocked(
        &self,
        consent_token_id: &str,
        session_id: &str,
        device_id: &str,
        now_secs: i64,
    ) -> bool {
        let unlocked_until = self
            .unlocked_windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&(
                consent_token_id.to_string(),
                session_id.to_string(),
                device_id.to_string(),
            ))
            .copied();
        unlocked_until.is_some_and(|exp| now_secs < exp)
    }

    /// Verifies one hardware P-256 [`SignedApprovalDecision`] for a `PtyInputUnlock`
    /// handshake bound to `(consent_token_id, session_id, device_id)`.
    ///
    /// On success, records an active unlocked window expiring at `consent.expires_at`
    /// so subsequent Noise `IK` `PtyInput` frames can be authorized via
    /// [`Self::authorize_session_input`] without per-keystroke biometric prompts.
    pub fn unlock_session(
        &self,
        req: &PtyInputUnlockRequest,
        device_cert: &DeviceCertificate,
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> Result<i64, PtyGateDenial> {
        let digest = pty_unlock_digest(&req.session_id, &req.consent_token_id)
            .unwrap_or_else(|_| req.step_up.input_sha256.clone());
        let result = self.evaluate_unlock(req, device_cert, revocations, now_secs, &digest);
        let (allowed, denial_reason) = match &result {
            Ok(_) => (true, None),
            Err(denial) => (false, Some(denial.to_string())),
        };
        self.record_audit(PtyAuditEntry {
            timestamp_secs: now_secs,
            host_id: self.host_id.clone(),
            session_id: req.session_id.clone(),
            device_id: req.step_up.device_id.clone(),
            consent_token_id: req.consent_token_id.clone(),
            payload_sha256: digest,
            payload_bytes: 0,
            allowed,
            denial_reason,
        });
        result
    }

    fn evaluate_unlock(
        &self,
        req: &PtyInputUnlockRequest,
        device_cert: &DeviceCertificate,
        revocations: &RevocationCache,
        now_secs: i64,
        expected_digest: &str,
    ) -> Result<i64, PtyGateDenial> {
        if !self.pty_input_entitled {
            return Err(PtyGateDenial::EntitlementDisabled);
        }
        if self.enterprise_policy == RemoteApprovalPolicy::Deny {
            return Err(PtyGateDenial::EnterprisePolicyDenied);
        }

        let consent = self.validate_consent(
            &req.consent_token_id,
            &req.session_id,
            &req.step_up.device_id,
            now_secs,
        )?;
        if device_cert.device_id != req.step_up.device_id {
            return Err(PtyGateDenial::ConsentDeviceMismatch);
        }

        let policy = revocations
            .enforced_policy(now_secs)
            .map_err(|e| PtyGateDenial::ProtocolVerificationFailed(e.to_string()))?;
        let kind = verify_approval_decision(
            &req.step_up,
            device_cert,
            revocations.identity_pub_ed25519(),
            &self.host_id,
            &req.consent_token_id,
            expected_digest,
            policy,
            now_secs,
        )
        .map_err(|e| PtyGateDenial::ProtocolVerificationFailed(e.to_string()))?;

        if kind != ApprovalDecisionKind::AllowOnce {
            return Err(PtyGateDenial::StepUpMustAllowOnce);
        }

        let mut nonces = self
            .used_nonces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !nonces.insert(req.step_up.nonce.clone()) {
            return Err(PtyGateDenial::NonceReplayed);
        }
        drop(nonces);

        let mut windows = self
            .unlocked_windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        windows.retain(|_, exp| now_secs < *exp);
        while windows.len() >= MAX_PTY_CONSENTS {
            let Some(oldest) = windows
                .iter()
                .min_by_key(|(k, exp)| (**exp, (*k).clone()))
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            windows.remove(&oldest);
        }
        windows.insert(
            (
                req.consent_token_id.clone(),
                req.session_id.clone(),
                req.step_up.device_id.clone(),
            ),
            consent.expires_at,
        );
        Ok(consent.expires_at)
    }

    /// Authorizes a Noise `IK` `PtyInput` frame within an active P-256-unlocked
    /// consent window, logging a SHA-256 digest in [`PtyAuditEntry`] without
    /// recording raw keystrokes.
    pub fn authorize_session_input(
        &self,
        req: &PtySessionInputRequest,
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> Result<Vec<u8>, PtyGateDenial> {
        let decoded_for_audit = base64::engine::general_purpose::STANDARD
            .decode(req.payload_b64.trim())
            .ok();
        let payload_sha256 = decoded_for_audit
            .as_deref()
            .map(sha256_hex)
            .unwrap_or_else(|| sha256_hex(req.payload_b64.as_bytes()));

        let result = self.evaluate_session_input(req, revocations, now_secs);
        let (allowed, payload_bytes, denial_reason) = match &result {
            Ok(bytes) => (true, bytes.len(), None),
            Err(denial) => (false, 0, Some(denial.to_string())),
        };
        self.record_audit(PtyAuditEntry {
            timestamp_secs: now_secs,
            host_id: self.host_id.clone(),
            session_id: req.session_id.clone(),
            device_id: req.device_id.clone(),
            consent_token_id: req.consent_token_id.clone(),
            payload_sha256,
            payload_bytes,
            allowed,
            denial_reason,
        });
        result
    }

    fn evaluate_session_input(
        &self,
        req: &PtySessionInputRequest,
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> Result<Vec<u8>, PtyGateDenial> {
        if !self.pty_input_entitled {
            return Err(PtyGateDenial::EntitlementDisabled);
        }
        if self.enterprise_policy == RemoteApprovalPolicy::Deny {
            return Err(PtyGateDenial::EnterprisePolicyDenied);
        }

        // 1. Validate active Desktop-granted consent token.
        let consent = self.validate_consent(
            &req.consent_token_id,
            &req.session_id,
            &req.device_id,
            now_secs,
        )?;

        // 2. Enforce non-stale revocation cache and fail closed if device was revoked.
        let policy = revocations
            .enforced_policy(now_secs)
            .map_err(|e| PtyGateDenial::ProtocolVerificationFailed(e.to_string()))?;
        if let RevocationPolicy::Enforced { list, .. } = policy {
            if list
                .revoked_device_ids
                .iter()
                .any(|id| id == &req.device_id)
            {
                self.lock_session(&req.consent_token_id, &req.session_id, &req.device_id);
                return Err(PtyGateDenial::DeviceRevoked);
            }
        }

        // 3. Require an active, unexpired P-256 unlock handshake for this exact tuple.
        let window_key = (
            req.consent_token_id.clone(),
            req.session_id.clone(),
            req.device_id.clone(),
        );
        let unlocked_until = self
            .unlocked_windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&window_key)
            .copied()
            .ok_or(PtyGateDenial::UnlockRequired)?;
        if now_secs >= unlocked_until || now_secs >= consent.expires_at {
            self.lock_session(&req.consent_token_id, &req.session_id, &req.device_id);
            return Err(PtyGateDenial::ConsentExpired);
        }

        // 4. Decode and bound payload bytes (`<= 16 KiB`).
        let payload = base64::engine::general_purpose::STANDARD
            .decode(req.payload_b64.trim())
            .map_err(|_| PtyGateDenial::PayloadInvalidBase64)?;
        if payload.is_empty() {
            return Err(PtyGateDenial::PayloadEmpty);
        }
        if payload.len() > MAX_PTY_CHUNK_BYTES {
            return Err(PtyGateDenial::PayloadTooLarge);
        }

        Ok(payload)
    }

    fn validate_consent(
        &self,
        consent_token_id: &str,
        session_id: &str,
        device_id: &str,
        now_secs: i64,
    ) -> Result<PtyInputConsentToken, PtyGateDenial> {
        let consent = {
            let guard = self
                .consents
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .get(consent_token_id)
                .cloned()
                .ok_or(PtyGateDenial::ConsentMissing)?
        };
        if now_secs >= consent.expires_at {
            return Err(PtyGateDenial::ConsentExpired);
        }
        if consent.session_id != session_id {
            return Err(PtyGateDenial::ConsentSessionMismatch);
        }
        if consent.mobile_device_id != device_id {
            return Err(PtyGateDenial::ConsentDeviceMismatch);
        }
        Ok(consent)
    }

    fn record_audit(&self, entry: PtyAuditEntry) {
        let mut log = self
            .audit_log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while log.len() >= MAX_PTY_AUDIT_ENTRIES {
            log.pop_front();
        }
        log.push_back(entry);
    }

    /// Validates a per-payload signed mobile `pty.input` request against all Opus P0-7
    /// gates via `waylode-protocol`, records an audit entry regardless of outcome, and
    /// returns the verified raw payload bytes only if every check passes.
    pub fn authorize_input(
        &self,
        req: &SignedPtyInputRequest,
        device_cert: &DeviceCertificate,
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> Result<Vec<u8>, PtyGateDenial> {
        let result = self.evaluate(req, device_cert, revocations, now_secs);
        let (allowed, payload_bytes, denial_reason) = match &result {
            Ok(bytes) => (true, bytes.len(), None),
            Err(denial) => (false, 0, Some(denial.to_string())),
        };
        self.record_audit(PtyAuditEntry {
            timestamp_secs: now_secs,
            host_id: self.host_id.clone(),
            session_id: req.session_id.clone(),
            device_id: req.step_up.device_id.clone(),
            consent_token_id: req.consent_token_id.clone(),
            payload_sha256: req.step_up.input_sha256.clone(),
            payload_bytes,
            allowed,
            denial_reason,
        });
        result
    }

    fn evaluate(
        &self,
        req: &SignedPtyInputRequest,
        device_cert: &DeviceCertificate,
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> Result<Vec<u8>, PtyGateDenial> {
        if !self.pty_input_entitled {
            return Err(PtyGateDenial::EntitlementDisabled);
        }
        if self.enterprise_policy == RemoteApprovalPolicy::Deny {
            return Err(PtyGateDenial::EnterprisePolicyDenied);
        }

        // 1. Validate Desktop-granted, in-memory, time-boxed consent token.
        let consent = {
            let guard = self
                .consents
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .get(&req.consent_token_id)
                .cloned()
                .ok_or(PtyGateDenial::ConsentMissing)?
        };
        if now_secs >= consent.expires_at {
            return Err(PtyGateDenial::ConsentExpired);
        }
        if consent.session_id != req.session_id {
            return Err(PtyGateDenial::ConsentSessionMismatch);
        }
        if consent.mobile_device_id != req.step_up.device_id
            || device_cert.device_id != req.step_up.device_id
        {
            return Err(PtyGateDenial::ConsentDeviceMismatch);
        }

        // 2. Decode & bound payload bytes, computing exact SHA-256 binding.
        let payload = base64::engine::general_purpose::STANDARD
            .decode(req.payload_b64.trim())
            .map_err(|_| PtyGateDenial::PayloadInvalidBase64)?;
        if payload.is_empty() {
            return Err(PtyGateDenial::PayloadEmpty);
        }
        if payload.len() > MAX_PTY_CHUNK_BYTES {
            return Err(PtyGateDenial::PayloadTooLarge);
        }
        let payload_sha256 = sha256_hex(&payload);

        // 3. Delegate cert + mandatory RevocationPolicy::Enforced + P-256 DER
        //    signature verification strictly to `waylode-protocol`!
        let policy = revocations
            .enforced_policy(now_secs)
            .map_err(|e| PtyGateDenial::ProtocolVerificationFailed(e.to_string()))?;
        let kind = verify_approval_decision(
            &req.step_up,
            device_cert,
            revocations.identity_pub_ed25519(),
            &self.host_id,
            &req.consent_token_id,
            &payload_sha256,
            policy,
            now_secs,
        )
        .map_err(|e| PtyGateDenial::ProtocolVerificationFailed(e.to_string()))?;

        if kind != ApprovalDecisionKind::AllowOnce {
            return Err(PtyGateDenial::StepUpMustAllowOnce);
        }

        // 4. Commit nonce only after P-256 signature succeeds.
        let mut nonces = self
            .used_nonces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !nonces.insert(req.step_up.nonce.clone()) {
            return Err(PtyGateDenial::NonceReplayed);
        }

        Ok(payload)
    }

    pub fn audit_entries(&self) -> Vec<PtyAuditEntry> {
        self.audit_log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .cloned()
            .collect()
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex_encode(&h.finalize())
}
