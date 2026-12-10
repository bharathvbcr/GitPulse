//! Minimal, stable FFI / UniFFI surface (Opus M4).
//!
//! Deliberately flat primitive/string/byte signatures so this module is exposed
//! directly via UniFFI to both Swift (`WaylodeProtocol.xcframework` + iOS NSE)
//! and Kotlin (`com.gitpulse.protocol` via JNA) with zero complex generics or
//! lifetimes crossing the boundary.
//!
//! Security boundaries (Opus M2, M3, #15, #20):
//! - Raw key material is passed in by the native module (from Keychain / Keystore)
//!   for the duration of the call, zeroized immediately on drop, and never returned to JS.
//! - Hardware P-256 approval keys never enter Rust in private form: native code
//!   calls [`build_approval_signing_bytes`] and signs the returned bytes inside
//!   iOS Secure Enclave or Android StrongBox.
//! - [`verify_approval_decision`] REQUIRES a non-empty, fresh [`SignedRevocationList`]
//!   JSON (`revocations_json: &str`); missing or stale lists fail closed rather than
//!   silently bypassing revocation checks.

use crate::canonical::{
    approval_signing_bytes, canonical_tool_input_bytes, input_sha256_hex, lifecycle_signing_bytes,
    parse_canonical_json_value, session_stop_signing_bytes, steering_signing_bytes,
    steering_text_sha256_hex, workspace_tx_signing_bytes,
};
use crate::crypto::{self, RelayAuthHeaders, RevocationPolicy};
use crate::error::{ProtocolError, Result};
use crate::wire::{
    AgentLifecycleAction, ApprovalDecisionKind, DeviceCertificate, SessionStopMode,
    SignedAgentLifecycle, SignedApprovalDecision, SignedRevocationList, SignedSessionStop,
    SignedSteeringConfirm, SignedWorkspaceTxCommit,
};
use std::sync::{Arc, Mutex};
use zeroize::Zeroizing;

/// Thread-safe UniFFI object wrapping a Noise `IK` handshake state.
///
/// Desktop/daemon Rust code uses [`crate::crypto::NoiseHandshake`] directly with
/// zero mutex overhead; mobile FFI callers hold this object across the 2-message
/// handshake and transition it into a [`TunnelSession`] via [`Self::into_transport`].
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct NoiseHandshake {
    inner: Mutex<Option<crypto::NoiseHandshake>>,
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl NoiseHandshake {
    /// Writes the next Noise `IK` handshake message (`payload` MUST be empty).
    pub fn write_message(&self, payload: &[u8]) -> Result<Vec<u8>> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| ProtocolError::Noise("NoiseHandshake mutex poisoned".to_string()))?;
        let state = guard.as_mut().ok_or_else(|| {
            ProtocolError::Noise("NoiseHandshake already transitioned to transport".to_string())
        })?;
        state.write_message(payload)
    }

    /// Reads an incoming Noise `IK` handshake message and verifies the pinned remote static key.
    pub fn read_message(&self, message: &[u8]) -> Result<Vec<u8>> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| ProtocolError::Noise("NoiseHandshake mutex poisoned".to_string()))?;
        let state = guard.as_mut().ok_or_else(|| {
            ProtocolError::Noise("NoiseHandshake already transitioned to transport".to_string())
        })?;
        state.read_message(message)
    }

    /// True once both Noise `IK` handshake messages have been exchanged.
    pub fn is_handshake_finished(&self) -> bool {
        self.inner
            .lock()
            .ok()
            .and_then(|guard| {
                guard
                    .as_ref()
                    .map(crypto::NoiseHandshake::is_handshake_finished)
            })
            .unwrap_or(false)
    }

    /// Transitions a completed handshake into an authenticated [`TunnelSession`].
    ///
    /// Consumes the underlying handshake state; calling this more than once fails closed.
    pub fn into_transport(&self) -> Result<Arc<TunnelSession>> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| ProtocolError::Noise("NoiseHandshake mutex poisoned".to_string()))?;
        let state = guard.take().ok_or_else(|| {
            ProtocolError::Noise("NoiseHandshake already transitioned to transport".to_string())
        })?;
        let session = state.into_transport()?;
        Ok(Arc::new(TunnelSession {
            inner: Mutex::new(session),
        }))
    }
}

/// Thread-safe UniFFI object wrapping an authenticated Noise `IK` transport session.
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct TunnelSession {
    inner: Mutex<crypto::TunnelSession>,
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl TunnelSession {
    /// Stream identifier bound in the Noise prologue.
    pub fn stream_id(&self) -> String {
        self.inner
            .lock()
            .map(|s| s.stream_id().to_string())
            .unwrap_or_default()
    }

    /// Host epoch bound in the Noise prologue.
    pub fn host_epoch(&self) -> u64 {
        self.inner.lock().map(|s| s.host_epoch()).unwrap_or(0)
    }

    /// True if this side acted as the Noise `IK` initiator.
    pub fn is_initiator(&self) -> bool {
        self.inner.lock().map(|s| s.is_initiator()).unwrap_or(false)
    }

    /// Highest sequence number transmitted so far (`0` before first frame).
    pub fn send_seq(&self) -> u64 {
        self.inner.lock().map(|s| s.send_seq()).unwrap_or(0)
    }

    /// Highest authenticated sequence number received so far (`0` before first frame).
    pub fn recv_high_water(&self) -> u64 {
        self.inner.lock().map(|s| s.recv_high_water()).unwrap_or(0)
    }

    /// Noise handshake hash `h` (32 bytes for SHA-256), usable as a channel binding token.
    pub fn handshake_hash(&self) -> Vec<u8> {
        self.inner
            .lock()
            .map(|s| s.handshake_hash().to_vec())
            .unwrap_or_default()
    }

    /// Encrypts `plaintext` with the next monotonic sequence number.
    pub fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| ProtocolError::Noise("TunnelSession mutex poisoned".to_string()))?;
        guard.encrypt(plaintext)
    }

    /// Decrypts a framed ciphertext using the 1024-bit sliding replay window.
    pub fn decrypt(&self, framed_ciphertext: &[u8]) -> Result<Vec<u8>> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| ProtocolError::Noise("TunnelSession mutex poisoned".to_string()))?;
        let plain = guard.decrypt(framed_ciphertext)?;
        Ok(plain.to_vec())
    }
}

/// Computes lowercase hex `input_sha256` from `tool_name`, JSON-encoded `tool_input_json`,
/// and `cwd`. Fails closed with [`ProtocolError::NonCanonicalNumber`] if `tool_input_json`
/// contains a number that cannot be represented losslessly.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn hash_canonical(tool_name: &str, tool_input_json: &str, cwd: &str) -> Result<String> {
    let tool_input = parse_canonical_json_value(tool_input_json)?;
    input_sha256_hex(tool_name, &tool_input, cwd)
}

/// Returns the exact canonical UTF-8 JSON bytes rendered by the native mobile approval
/// confirmation sheet before computing [`hash_canonical`] (Opus P0-5/M1/M3).
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn render_canonical_tool_input(
    tool_name: &str,
    tool_input_json: &str,
    cwd: &str,
) -> Result<String> {
    let tool_input = parse_canonical_json_value(tool_input_json)?;
    let bytes = canonical_tool_input_bytes(tool_name, &tool_input, cwd)?;
    String::from_utf8(bytes).map_err(|e| ProtocolError::Json(e.to_string()))
}

/// Builds the exact domain-separated bytes signed by the mobile hardware P-256 key
/// (Secure Enclave / StrongBox) for a [`SignedApprovalDecision`].
#[allow(clippy::too_many_arguments)]
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn build_approval_signing_bytes(
    host_id: &str,
    ticket_id: &str,
    input_sha256: &str,
    decision: ApprovalDecisionKind,
    nonce: &str,
    issued_at: i64,
    expires_at: i64,
    step_up_confirmed: bool,
) -> Result<Vec<u8>> {
    approval_signing_bytes(
        host_id,
        ticket_id,
        input_sha256,
        decision,
        nonce,
        issued_at,
        expires_at,
        step_up_confirmed,
    )
}

/// Verifies a JSON-encoded [`SignedApprovalDecision`] against a JSON-encoded
/// [`DeviceCertificate`], a Keychain-pinned 32-byte Account `IdentityKey` Ed25519
/// public key, expected ticket binding tuple, a **mandatory** JSON-encoded
/// [`SignedRevocationList`], minimum revocation list version, and `now_sec`.
///
/// Fails closed if `revocations_json` is missing, malformed, expired, forged, or
/// rolled back (Opus review #20).
#[allow(clippy::too_many_arguments)]
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn verify_approval_decision(
    decision_json: &str,
    cert_json: &str,
    identity_pub_ed25519: &[u8],
    expected_host_id: &str,
    expected_ticket_id: &str,
    expected_input_sha256: &str,
    revocations_json: &str,
    min_revocation_version: u64,
    now_sec: i64,
) -> Result<ApprovalDecisionKind> {
    let decision: SignedApprovalDecision = serde_json::from_str(decision_json)
        .map_err(|e| ProtocolError::Json(format!("decision_json: {e}")))?;
    let cert: DeviceCertificate = serde_json::from_str(cert_json)
        .map_err(|e| ProtocolError::Json(format!("cert_json: {e}")))?;
    let revocations: SignedRevocationList = serde_json::from_str(revocations_json)
        .map_err(|e| ProtocolError::Json(format!("revocations_json: {e}")))?;
    let identity_pub = slice_to_array32(identity_pub_ed25519, "identity_pub_ed25519")?;
    crypto::verify_approval_decision(
        &decision,
        &cert,
        &identity_pub,
        expected_host_id,
        expected_ticket_id,
        expected_input_sha256,
        RevocationPolicy::Enforced {
            list: &revocations,
            min_version: min_revocation_version,
        },
        now_sec,
    )
}

/// Verifies a JSON-encoded [`SignedRevocationList`] against a Keychain-pinned 32-byte
/// Account `IdentityKey` Ed25519 public key, monotonic `min_revocation_version`, and `now_sec`.
///
/// Fails closed on invalid signature, expiry, or version rollback (`list.version < min_revocation_version`).
/// Returns the verified monotonic `list.version` on success.
pub fn verify_revocation_list(
    revocations_json: &str,
    identity_pub_ed25519: &[u8],
    min_revocation_version: u64,
    now_sec: i64,
) -> Result<u64> {
    let revocations: SignedRevocationList = serde_json::from_str(revocations_json)
        .map_err(|e| ProtocolError::Json(format!("revocations_json: {e}")))?;
    let identity_pub = slice_to_array32(identity_pub_ed25519, "identity_pub_ed25519")?;
    crypto::verify_revocation_list(&revocations, &identity_pub, min_revocation_version, now_sec)?;
    Ok(revocations.version)
}

/// Computes lowercase hex `SHA-256(utf8(text))` for binding steering text in
/// [`SignedSteeringConfirm`] (Opus review #23).
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn hash_steering_text(text: &str) -> String {
    steering_text_sha256_hex(text)
}

/// Builds the exact domain-separated bytes (`gitpulse-steering/v1\n` + canonical JSON)
/// signed by the mobile hardware P-256 key inside the native steering confirmation sheet.
#[allow(clippy::too_many_arguments)]
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn build_steering_signing_bytes(
    host_id: &str,
    session_key: &str,
    request_id: &str,
    expect_route: &str,
    text_sha256: &str,
    nonce: &str,
    issued_at: i64,
    expires_at: i64,
) -> Result<Vec<u8>> {
    steering_signing_bytes(
        host_id,
        session_key,
        request_id,
        expect_route,
        text_sha256,
        nonce,
        issued_at,
        expires_at,
    )
}

/// Verifies a JSON-encoded [`SignedSteeringConfirm`] against `text`, a JSON-encoded
/// [`DeviceCertificate`], a Keychain-pinned 32-byte Account `IdentityKey` Ed25519 public key,
/// expected `(host_id, session_key, request_id, expect_route)`, and a **mandatory**
/// JSON-encoded [`SignedRevocationList`] (Opus review #23).
#[allow(clippy::too_many_arguments)]
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn verify_steering_confirm(
    signed_json: &str,
    text: &str,
    cert_json: &str,
    identity_pub_ed25519: &[u8],
    expected_host_id: &str,
    expected_session_key: &str,
    expected_request_id: &str,
    expected_route: &str,
    revocations_json: &str,
    min_revocation_version: u64,
    now_sec: i64,
) -> Result<()> {
    let signed: SignedSteeringConfirm = serde_json::from_str(signed_json)
        .map_err(|e| ProtocolError::Json(format!("signed_json: {e}")))?;
    let cert: DeviceCertificate = serde_json::from_str(cert_json)
        .map_err(|e| ProtocolError::Json(format!("cert_json: {e}")))?;
    let revocations: SignedRevocationList = serde_json::from_str(revocations_json)
        .map_err(|e| ProtocolError::Json(format!("revocations_json: {e}")))?;
    let identity_pub = slice_to_array32(identity_pub_ed25519, "identity_pub_ed25519")?;
    crypto::verify_steering_confirm(
        &signed,
        text,
        &cert,
        &identity_pub,
        expected_host_id,
        expected_session_key,
        expected_request_id,
        expected_route,
        RevocationPolicy::Enforced {
            list: &revocations,
            min_version: min_revocation_version,
        },
        now_sec,
    )
}

/// Builds the exact domain-separated bytes (`gitpulse-lifecycle/v1\n` + canonical JSON)
/// signed by the mobile hardware P-256 key for a standalone [`SignedAgentLifecycle`].
#[allow(clippy::too_many_arguments)]
pub fn build_lifecycle_signing_bytes(
    host_id: &str,
    session_key: &str,
    request_id: &str,
    action: AgentLifecycleAction,
    nonce: &str,
    issued_at: i64,
    expires_at: i64,
) -> Result<Vec<u8>> {
    lifecycle_signing_bytes(
        host_id,
        session_key,
        request_id,
        action,
        nonce,
        issued_at,
        expires_at,
    )
}

/// Verifies a JSON-encoded [`SignedAgentLifecycle`] against a JSON-encoded
/// [`DeviceCertificate`], a Keychain-pinned 32-byte Account `IdentityKey` Ed25519 public key,
/// expected `(host_id, session_key, request_id, action)`, and a **mandatory**
/// JSON-encoded [`SignedRevocationList`].
#[allow(clippy::too_many_arguments)]
pub fn verify_agent_lifecycle(
    signed_json: &str,
    cert_json: &str,
    identity_pub_ed25519: &[u8],
    expected_host_id: &str,
    expected_session_key: &str,
    expected_request_id: &str,
    expected_action: AgentLifecycleAction,
    revocations_json: &str,
    min_revocation_version: u64,
    now_sec: i64,
) -> Result<AgentLifecycleAction> {
    let signed: SignedAgentLifecycle = serde_json::from_str(signed_json)
        .map_err(|e| ProtocolError::Json(format!("signed_json: {e}")))?;
    let cert: DeviceCertificate = serde_json::from_str(cert_json)
        .map_err(|e| ProtocolError::Json(format!("cert_json: {e}")))?;
    let revocations: SignedRevocationList = serde_json::from_str(revocations_json)
        .map_err(|e| ProtocolError::Json(format!("revocations_json: {e}")))?;
    let identity_pub = slice_to_array32(identity_pub_ed25519, "identity_pub_ed25519")?;
    crypto::verify_agent_lifecycle(
        &signed,
        &cert,
        &identity_pub,
        expected_host_id,
        expected_session_key,
        expected_request_id,
        expected_action,
        RevocationPolicy::Enforced {
            list: &revocations,
            min_version: min_revocation_version,
        },
        now_sec,
    )
}

/// Builds the exact domain-separated bytes (`gitpulse-workspace-tx/v1\n` + canonical JSON)
/// signed by the mobile hardware P-256 key before executing a host workspace recipe.
#[allow(clippy::too_many_arguments)]
pub fn build_workspace_tx_signing_bytes(
    host_id: &str,
    tx_id: &str,
    session_key: &str,
    plan_sha256: &str,
    nonce: &str,
    issued_at: i64,
    expires_at: i64,
) -> Result<Vec<u8>> {
    workspace_tx_signing_bytes(
        host_id,
        tx_id,
        session_key,
        plan_sha256,
        nonce,
        issued_at,
        expires_at,
    )
}

/// Verifies a JSON-encoded [`SignedWorkspaceTxCommit`] against a JSON-encoded
/// [`DeviceCertificate`], a Keychain-pinned 32-byte Account `IdentityKey` Ed25519
/// public key, expected `(host_id, tx_id, session_key, plan_sha256)`, and a mandatory
/// JSON-encoded [`SignedRevocationList`].
#[allow(clippy::too_many_arguments)]
pub fn verify_workspace_tx_commit(
    commit_json: &str,
    cert_json: &str,
    identity_pub_ed25519: &[u8],
    expected_host_id: &str,
    expected_tx_id: &str,
    expected_session_key: &str,
    expected_plan_sha256: &str,
    revocations_json: &str,
    min_revocation_version: u64,
    now_sec: i64,
) -> Result<()> {
    let commit: SignedWorkspaceTxCommit = serde_json::from_str(commit_json)
        .map_err(|e| ProtocolError::Json(format!("commit_json: {e}")))?;
    let cert: DeviceCertificate = serde_json::from_str(cert_json)
        .map_err(|e| ProtocolError::Json(format!("cert_json: {e}")))?;
    let revocations: SignedRevocationList = serde_json::from_str(revocations_json)
        .map_err(|e| ProtocolError::Json(format!("revocations_json: {e}")))?;
    let identity_pub = slice_to_array32(identity_pub_ed25519, "identity_pub_ed25519")?;
    crypto::verify_workspace_tx_commit(
        &commit,
        &cert,
        &identity_pub,
        expected_host_id,
        expected_tx_id,
        expected_session_key,
        expected_plan_sha256,
        RevocationPolicy::Enforced {
            list: &revocations,
            min_version: min_revocation_version,
        },
        now_sec,
    )
}

/// Builds the exact domain-separated bytes (`gitpulse-session-stop/v1\n` + canonical JSON)
/// signed by the mobile hardware P-256 key for a [`SignedSessionStop`].
#[allow(clippy::too_many_arguments)]
pub fn build_session_stop_signing_bytes(
    host_id: &str,
    session_key: &str,
    request_id: &str,
    mode: SessionStopMode,
    nonce: &str,
    issued_at: i64,
    expires_at: i64,
) -> Result<Vec<u8>> {
    session_stop_signing_bytes(
        host_id,
        session_key,
        request_id,
        mode,
        nonce,
        issued_at,
        expires_at,
    )
}

/// Verifies a JSON-encoded [`SignedSessionStop`] against a JSON-encoded [`DeviceCertificate`],
/// a Keychain-pinned 32-byte Account `IdentityKey` Ed25519 public key, expected
/// `(host_id, session_key, request_id, mode)`, and a **mandatory** JSON-encoded
/// [`SignedRevocationList`].
#[allow(clippy::too_many_arguments)]
pub fn verify_session_stop(
    signed_json: &str,
    cert_json: &str,
    identity_pub_ed25519: &[u8],
    expected_host_id: &str,
    expected_session_key: &str,
    expected_request_id: &str,
    expected_mode: SessionStopMode,
    revocations_json: &str,
    min_revocation_version: u64,
    now_sec: i64,
) -> Result<SessionStopMode> {
    let signed: SignedSessionStop = serde_json::from_str(signed_json)
        .map_err(|e| ProtocolError::Json(format!("signed_json: {e}")))?;
    let cert: DeviceCertificate = serde_json::from_str(cert_json)
        .map_err(|e| ProtocolError::Json(format!("cert_json: {e}")))?;
    let revocations: SignedRevocationList = serde_json::from_str(revocations_json)
        .map_err(|e| ProtocolError::Json(format!("revocations_json: {e}")))?;
    let identity_pub = slice_to_array32(identity_pub_ed25519, "identity_pub_ed25519")?;
    crypto::verify_session_stop(
        &signed,
        &cert,
        &identity_pub,
        expected_host_id,
        expected_session_key,
        expected_request_id,
        expected_mode,
        RevocationPolicy::Enforced {
            list: &revocations,
            min_version: min_revocation_version,
        },
        now_sec,
    )
}

/// Seals a `<= 2 KiB` NSE/FCM wake push `preview_ct` blob.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn seal_preview(
    sender_device_id: &str,
    sender_ed25519_seed: &[u8],
    recipient_x25519_pub: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>> {
    let seed = Zeroizing::new(slice_to_array32(
        sender_ed25519_seed,
        "sender_ed25519_seed",
    )?);
    let pubkey = slice_to_array32(recipient_x25519_pub, "recipient_x25519_pub")?;
    crypto::seal_preview(sender_device_id, &seed, &pubkey, plaintext)
}

/// Opens and authenticates a `<= 2 KiB` NSE/FCM wake push `preview_ct` blob.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn open_preview(
    sealed_bytes: &[u8],
    recipient_x25519_secret: &[u8],
    sender_ed25519_pub: &[u8],
    expected_sender_device_id: &str,
) -> Result<Vec<u8>> {
    let secret = Zeroizing::new(slice_to_array32(
        recipient_x25519_secret,
        "recipient_x25519_secret",
    )?);
    let sender_pub = slice_to_array32(sender_ed25519_pub, "sender_ed25519_pub")?;
    let opened = crypto::open_preview(
        sealed_bytes,
        &secret,
        &sender_pub,
        expected_sender_device_id,
    )?;
    Ok(opened.to_vec())
}

/// Signs an HTTP or WebSocket upgrade request for `gitpulse-relay`.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn sign_relay_request(
    device_id: &str,
    ed25519_seed: &[u8],
    method: &str,
    request_uri: &str,
    timestamp_ms: i64,
    body: &[u8],
) -> Result<RelayAuthHeaders> {
    let seed = Zeroizing::new(slice_to_array32(ed25519_seed, "ed25519_seed")?);
    crypto::sign_relay_request(device_id, &seed, method, request_uri, timestamp_ms, body)
}

/// Derives the 32-byte Ed25519 public key from a 32-byte Ed25519 secret seed.
///
/// Used by native Android device key setup (`WaylodeCryptoModule.kt`) so raw seeds
/// remain strictly in native memory and are zeroized immediately after derivation.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn derive_ed25519_public(secret: &[u8]) -> Result<Vec<u8>> {
    let seed = Zeroizing::new(slice_to_array32(secret, "ed25519_secret")?);
    Ok(crypto::ed25519_public_from_secret(&seed).to_vec())
}

/// Derives the 32-byte X25519 public key from a 32-byte X25519 secret key.
///
/// Used by native Android device key setup (`WaylodeCryptoModule.kt`) so raw secrets
/// remain strictly in native memory and are zeroized immediately after derivation.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn derive_x25519_public(secret: &[u8]) -> Result<Vec<u8>> {
    let key = Zeroizing::new(slice_to_array32(secret, "x25519_secret")?);
    Ok(crypto::x25519_public_from_secret(&key).to_vec())
}

/// Starts a Noise `IK` initiator handshake pinned to the verified responder `DeviceCertificate`
/// and a mandatory [`SignedRevocationList`] (pass `revocations_json = None` only when
/// `min_revocation_version == 0` during initial account bootstrap).
#[allow(clippy::too_many_arguments)]
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn tunnel_initiator_new(
    local_x25519_secret: &[u8],
    remote_cert_json: &str,
    identity_pub_ed25519: &[u8],
    revocations_json: Option<String>,
    min_revocation_version: u64,
    now_sec: i64,
    stream_id: &str,
    host_epoch: u64,
) -> Result<Arc<NoiseHandshake>> {
    let secret = Zeroizing::new(slice_to_array32(
        local_x25519_secret,
        "local_x25519_secret",
    )?);
    let identity_pub = slice_to_array32(identity_pub_ed25519, "identity_pub_ed25519")?;
    let cert: DeviceCertificate = serde_json::from_str(remote_cert_json)
        .map_err(|e| ProtocolError::Json(format!("remote_cert_json: {e}")))?;
    let revocations: Option<SignedRevocationList> = match revocations_json.as_deref() {
        Some(raw) => Some(
            serde_json::from_str(raw)
                .map_err(|e| ProtocolError::Json(format!("revocations_json: {e}")))?,
        ),
        None => None,
    };
    let policy = match revocations.as_ref() {
        Some(list) => RevocationPolicy::Enforced {
            list,
            min_version: min_revocation_version,
        },
        None => RevocationPolicy::NeverIssued {
            min_version: min_revocation_version,
        },
    };
    let handshake = crypto::NoiseHandshake::new_initiator(
        &secret,
        &cert,
        &identity_pub,
        policy,
        now_sec,
        stream_id,
        host_epoch,
    )?;
    Ok(Arc::new(NoiseHandshake {
        inner: Mutex::new(Some(handshake)),
    }))
}

/// Starts a Noise `IK` responder handshake pinned to the verified initiator `DeviceCertificate`.
#[allow(clippy::too_many_arguments)]
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn tunnel_responder_new(
    local_x25519_secret: &[u8],
    expected_initiator_cert_json: &str,
    identity_pub_ed25519: &[u8],
    revocations_json: Option<String>,
    min_revocation_version: u64,
    now_sec: i64,
    stream_id: &str,
    host_epoch: u64,
) -> Result<Arc<NoiseHandshake>> {
    let secret = Zeroizing::new(slice_to_array32(
        local_x25519_secret,
        "local_x25519_secret",
    )?);
    let identity_pub = slice_to_array32(identity_pub_ed25519, "identity_pub_ed25519")?;
    let cert: DeviceCertificate = serde_json::from_str(expected_initiator_cert_json)
        .map_err(|e| ProtocolError::Json(format!("expected_initiator_cert_json: {e}")))?;
    let revocations: Option<SignedRevocationList> = match revocations_json.as_deref() {
        Some(raw) => Some(
            serde_json::from_str(raw)
                .map_err(|e| ProtocolError::Json(format!("revocations_json: {e}")))?,
        ),
        None => None,
    };
    let policy = match revocations.as_ref() {
        Some(list) => RevocationPolicy::Enforced {
            list,
            min_version: min_revocation_version,
        },
        None => RevocationPolicy::NeverIssued {
            min_version: min_revocation_version,
        },
    };
    let handshake = crypto::NoiseHandshake::new_responder(
        &secret,
        &cert,
        &identity_pub,
        policy,
        now_sec,
        stream_id,
        host_epoch,
    )?;
    Ok(Arc::new(NoiseHandshake {
        inner: Mutex::new(Some(handshake)),
    }))
}

/// Encrypts a plaintext payload on an established Noise `IK` [`TunnelSession`].
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn tunnel_encrypt(session: &TunnelSession, plaintext: &[u8]) -> Result<Vec<u8>> {
    session.encrypt(plaintext)
}

/// Decrypts a framed ciphertext payload on an established Noise `IK` [`TunnelSession`],
/// enforcing the 1024-bit sliding replay window.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn tunnel_decrypt(session: &TunnelSession, ciphertext: &[u8]) -> Result<Vec<u8>> {
    session.decrypt(ciphertext)
}

fn slice_to_array32(slice: &[u8], field: &str) -> Result<[u8; 32]> {
    slice
        .try_into()
        .map_err(|_| ProtocolError::InvalidInput(format!("{field} must be exactly 32 bytes")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{ed25519_public_from_secret, issue_revocation_list};

    #[test]
    fn uniffi_verify_revocation_list_enforces_signature_expiry_and_rollback() {
        let identity_seed = [0x42u8; 32];
        let identity_pub = ed25519_public_from_secret(&identity_seed);
        let now = 1_700_000_000;

        let list = issue_revocation_list(
            &identity_seed,
            5,
            now - 60,
            now + 3600,
            vec!["mob-revoked-1".to_string()],
        )
        .unwrap();
        let json = serde_json::to_string(&list).unwrap();

        // Valid signature, unexpired, monotonic version >= 5.
        assert_eq!(
            verify_revocation_list(&json, &identity_pub, 5, now).unwrap(),
            5
        );
        assert_eq!(
            verify_revocation_list(&json, &identity_pub, 0, now).unwrap(),
            5
        );

        // Rollback rejected: version 5 < min_revocation_version 6.
        assert!(matches!(
            verify_revocation_list(&json, &identity_pub, 6, now),
            Err(ProtocolError::RevocationRollback { got: 5, min: 6 })
        ));

        // Expired list rejected.
        assert!(matches!(
            verify_revocation_list(&json, &identity_pub, 0, now + 3601),
            Err(ProtocolError::Expired(_))
        ));

        // Wrong identity key / forged signature rejected.
        let wrong_pub = ed25519_public_from_secret(&[0x99u8; 32]);
        assert!(verify_revocation_list(&json, &wrong_pub, 0, now).is_err());

        // Invalid identity key length rejected.
        assert!(verify_revocation_list(&json, &[0u8; 16], 0, now).is_err());
    }
}
