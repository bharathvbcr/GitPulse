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
use waylode_protocol::canonical::hex_encode;
use waylode_protocol::crypto::verify_approval_decision;
use waylode_protocol::wire::{
    ApprovalDecisionKind, DeviceCertificate, SignedApprovalDecision, MAX_PTY_FRAME_BYTES,
};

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

/// Canonical SHA-256 challenge digest bound by a hardware P-256 `SignedApprovalDecision`
/// during Phase 1 (`PtyUnlockSession`) of two-phase Opus P0-7 authorization.
pub fn pty_unlock_challenge_sha256(session_id: &str, consent_token_id: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"waylode-pty-unlock/v1\n");
    h.update(session_id.as_bytes());
    h.update(b"\n");
    h.update(consent_token_id.as_bytes());
    hex_encode(&h.finalize())
}

/// Phase 1 mobile request (`PtyUnlockSession`) carrying a single hardware P-256
/// [`SignedApprovalDecision`] (`ticket_id == consent_token_id`,
/// `input_sha256 == pty_unlock_challenge_sha256(session_id, consent_token_id)`)
/// and single-use nonce to activate an interactive session window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtyUnlockSessionRequest {
    pub session_id: String,
    pub consent_token_id: String,
    /// Hardware P-256 step-up authorization verified via `waylode-protocol`.
    pub step_up: SignedApprovalDecision,
}

/// Phase 2 mobile `PtyInput` request received over an already-authenticated
/// Noise `IK` tunnel during an unlocked Desktop consent window (Opus Review Board #23).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnlockedPtyInputRequest {
    pub session_id: String,
    pub consent_token_id: String,
    /// Authenticated peer device ID from the decrypted Noise `IK` `OuterFrame.from_device`.
    pub mobile_device_id: String,
    /// Base64-encoded raw bytes to write (`<= 16 KiB` decoded).
    pub payload_b64: String,
}

/// Active unlocked PTY session window established by Phase 1 (`PtyUnlockSession`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct UnlockedPtyWindow {
    session_id: String,
    mobile_device_id: String,
    unlocked_at: i64,
    expires_at: i64,
}

/// Mobile request to inject keystrokes into a PTY session, carrying a hardware
/// P-256 [`SignedApprovalDecision`] (`ticket_id == consent_token_id`,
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
    SessionNotUnlocked,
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
            PtyGateDenial::SessionNotUnlocked => {
                write!(
                    f,
                    "pty session has not completed hardware P-256 biometric unlock"
                )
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
    unlocked_sessions: Mutex<HashMap<String, UnlockedPtyWindow>>,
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
            unlocked_sessions: Mutex::new(HashMap::new()),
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

    /// Immediately revokes a Desktop consent token and terminates any unlocked
    /// interactive window bound to it.
    pub fn revoke_consent(&self, token_id: &str) -> bool {
        let removed_consent = self
            .consents
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(token_id)
            .is_some();
        let removed_unlock = self
            .unlocked_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(token_id)
            .is_some();
        removed_consent || removed_unlock
    }

    /// Returns true if `consent_token_id` currently has an unexpired Desktop consent
    /// AND an active hardware-P-256-attested unlock window for `(session_id, mobile_device_id)`.
    pub fn is_session_unlocked(
        &self,
        session_id: &str,
        consent_token_id: &str,
        mobile_device_id: &str,
        now_secs: i64,
    ) -> bool {
        let consent_ok = {
            let guard = self
                .consents
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.get(consent_token_id).is_some_and(|c| {
                now_secs < c.expires_at
                    && c.session_id == session_id
                    && c.mobile_device_id == mobile_device_id
            })
        };
        if !consent_ok {
            return false;
        }
        let guard = self
            .unlocked_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(consent_token_id).is_some_and(|w| {
            now_secs < w.expires_at
                && w.session_id == session_id
                && w.mobile_device_id == mobile_device_id
        })
    }

    /// Phase 1 (Opus P0-7 / Review Board #23): Validates a single hardware P-256
    /// `PtyUnlockSession` step-up decision + nonce against the Desktop consent token,
    /// device certificate, and mandatory non-stale `RevocationCache`, activating the
    /// time-boxed session window for subsequent Noise `IK`-authenticated `PtyInput` frames.
    pub fn unlock_session(
        &self,
        req: &PtyUnlockSessionRequest,
        device_cert: &DeviceCertificate,
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> Result<PtyInputConsentToken, PtyGateDenial> {
        let challenge_sha256 = pty_unlock_challenge_sha256(&req.session_id, &req.consent_token_id);
        let result =
            self.evaluate_unlock(req, &challenge_sha256, device_cert, revocations, now_secs);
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
            payload_sha256: challenge_sha256,
            payload_bytes: 0,
            allowed,
            denial_reason,
        });
        result
    }

    fn evaluate_unlock(
        &self,
        req: &PtyUnlockSessionRequest,
        challenge_sha256: &str,
        device_cert: &DeviceCertificate,
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> Result<PtyInputConsentToken, PtyGateDenial> {
        if !self.pty_input_entitled {
            return Err(PtyGateDenial::EntitlementDisabled);
        }
        if self.enterprise_policy == RemoteApprovalPolicy::Deny {
            return Err(PtyGateDenial::EnterprisePolicyDenied);
        }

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

        let policy = revocations
            .enforced_policy(now_secs)
            .map_err(|e| PtyGateDenial::ProtocolVerificationFailed(e.to_string()))?;
        let kind = verify_approval_decision(
            &req.step_up,
            device_cert,
            revocations.identity_pub_ed25519(),
            &self.host_id,
            &req.consent_token_id,
            challenge_sha256,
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

        let active_consent_ids: HashSet<String> = {
            let guard = self
                .consents
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .iter()
                .filter(|(_, c)| now_secs < c.expires_at)
                .map(|(k, _)| k.clone())
                .collect()
        };
        let mut unlocked = self
            .unlocked_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        unlocked.retain(|k, w| now_secs < w.expires_at && active_consent_ids.contains(k));
        while unlocked.len() >= MAX_PTY_CONSENTS {
            let Some(oldest_key) = unlocked
                .iter()
                .min_by_key(|(k, v)| (v.unlocked_at, v.expires_at, (*k).clone()))
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            unlocked.remove(&oldest_key);
        }
        unlocked.insert(
            consent.token_id.clone(),
            UnlockedPtyWindow {
                session_id: consent.session_id.clone(),
                mobile_device_id: consent.mobile_device_id.clone(),
                unlocked_at: now_secs,
                expires_at: consent.expires_at,
            },
        );
        Ok(consent)
    }

    /// Phase 2 (Opus P0-7 / Review Board #23): Authorizes a subsequent Noise `IK`
    /// `PtyInput` frame within an already-unlocked session window, failing closed on
    /// consent expiry, revocation, stale revocation cache, or missing Phase 1 unlock,
    /// and auditing only payload byte length and SHA-256 digest (never raw keystrokes).
    pub fn authorize_unlocked_input(
        &self,
        req: &UnlockedPtyInputRequest,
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

        let result = self.evaluate_unlocked_input(req, revocations, now_secs);
        let (allowed, payload_bytes, denial_reason) = match &result {
            Ok(bytes) => (true, bytes.len(), None),
            Err(denial) => (false, 0, Some(denial.to_string())),
        };
        self.record_audit(PtyAuditEntry {
            timestamp_secs: now_secs,
            host_id: self.host_id.clone(),
            session_id: req.session_id.clone(),
            device_id: req.mobile_device_id.clone(),
            consent_token_id: req.consent_token_id.clone(),
            payload_sha256,
            payload_bytes,
            allowed,
            denial_reason,
        });
        result
    }

    fn evaluate_unlocked_input(
        &self,
        req: &UnlockedPtyInputRequest,
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> Result<Vec<u8>, PtyGateDenial> {
        self.validate_unlocked_window(
            &req.session_id,
            &req.consent_token_id,
            &req.mobile_device_id,
            revocations,
            now_secs,
        )?;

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

    /// Authorizes a `PtyResize` request strictly for an active, unexpired, unlocked session
    /// so read-only mobile viewers cannot shrink active Desktop terminal dimensions.
    pub fn authorize_resize(
        &self,
        session_id: &str,
        consent_token_id: &str,
        mobile_device_id: &str,
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> Result<(), PtyGateDenial> {
        self.validate_unlocked_window(
            session_id,
            consent_token_id,
            mobile_device_id,
            revocations,
            now_secs,
        )
    }

    fn validate_unlocked_window(
        &self,
        session_id: &str,
        consent_token_id: &str,
        mobile_device_id: &str,
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> Result<(), PtyGateDenial> {
        if !self.pty_input_entitled {
            return Err(PtyGateDenial::EntitlementDisabled);
        }
        if self.enterprise_policy == RemoteApprovalPolicy::Deny {
            return Err(PtyGateDenial::EnterprisePolicyDenied);
        }

        // Fail closed if revocation list is stale or this device was revoked mid-session.
        revocations
            .enforced_policy(now_secs)
            .map_err(|e| PtyGateDenial::ProtocolVerificationFailed(e.to_string()))?;
        if revocations.is_revoked(mobile_device_id) {
            return Err(PtyGateDenial::ProtocolVerificationFailed(format!(
                "device '{mobile_device_id}' is revoked"
            )));
        }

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
        if consent.mobile_device_id != mobile_device_id {
            return Err(PtyGateDenial::ConsentDeviceMismatch);
        }

        let window = {
            let guard = self
                .unlocked_sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .get(consent_token_id)
                .cloned()
                .ok_or(PtyGateDenial::SessionNotUnlocked)?
        };
        if now_secs >= window.expires_at {
            return Err(PtyGateDenial::ConsentExpired);
        }
        if window.session_id != session_id {
            return Err(PtyGateDenial::ConsentSessionMismatch);
        }
        if window.mobile_device_id != mobile_device_id {
            return Err(PtyGateDenial::ConsentDeviceMismatch);
        }
        Ok(())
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

    /// Immediately revokes all active consent tokens bound to `mobile_device_id`
    /// (called on device revocation).
    pub fn revoke_consents_for_device(&self, mobile_device_id: &str) -> usize {
        let mut guard = self
            .consents
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = guard.len();
        guard.retain(|_, token| token.mobile_device_id != mobile_device_id);
        before.saturating_sub(guard.len())
    }

    /// Returns all currently active (non-expired) in-memory consent tokens,
    /// pruning expired entries.
    pub fn list_active_consents(&self, now_secs: i64) -> Vec<PtyInputConsentToken> {
        let mut guard = self
            .consents
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|_, token| now_secs < token.expires_at);
        let mut out: Vec<PtyInputConsentToken> = guard.values().cloned().collect();
        out.sort_by(|a, b| {
            a.granted_at
                .cmp(&b.granted_at)
                .then_with(|| a.token_id.cmp(&b.token_id))
        });
        out
    }

    /// Validates a mobile `pty.input` request against all Opus P0-7 gates via
    /// `waylode-protocol`, records an audit entry regardless of outcome, and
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
        let mut log = self
            .audit_log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while log.len() >= MAX_PTY_AUDIT_ENTRIES {
            log.pop_front();
        }
        log.push_back(PtyAuditEntry {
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
