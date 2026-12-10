//! Minimal, stable FFI / UniFFI-ready surface (Opus M4).
//!
//! Deliberately flat primitive/string/byte signatures so this module can be
//! exposed directly via `uniffi-bindgen-react-native`, a Swift `XCFramework`
//! (for the iOS Notification Service Extension), Kotlin/JNI, or a hand-written
//! C ABI with zero complex generics or lifetimes crossing the boundary.
//!
//! Security boundaries (Opus M2, M3, #15, #20):
//! - Raw key material is passed in by the native module (from Keychain / Keystore)
//!   for the duration of the call and never returned to JS.
//! - Hardware P-256 approval keys never enter Rust in private form: native code
//!   calls [`build_approval_signing_bytes`] and signs the returned bytes inside
//!   iOS Secure Enclave or Android StrongBox.
//! - [`verify_approval_decision`] REQUIRES a non-empty, fresh [`SignedRevocationList`]
//!   JSON (`revocations_json: &str`); missing or stale lists fail closed rather than
//!   silently bypassing revocation checks.

use crate::canonical::{
    approval_signing_bytes, canonical_tool_input_bytes, input_sha256_hex,
    parse_canonical_json_value, steering_signing_bytes, steering_text_sha256_hex,
};
use crate::crypto::{self, NoiseHandshake, RelayAuthHeaders, RevocationPolicy, TunnelSession};
use crate::error::{ProtocolError, Result};
use crate::wire::{
    ApprovalDecisionKind, DeviceCertificate, SignedApprovalDecision, SignedRevocationList,
    SignedSteeringConfirm,
};

/// Computes lowercase hex `input_sha256` from `tool_name`, JSON-encoded `tool_input_json`,
/// and `cwd`. Fails closed with [`ProtocolError::NonCanonicalNumber`] if `tool_input_json`
/// contains a number that cannot be represented losslessly.
pub fn hash_canonical(tool_name: &str, tool_input_json: &str, cwd: &str) -> Result<String> {
    let tool_input = parse_canonical_json_value(tool_input_json)?;
    input_sha256_hex(tool_name, &tool_input, cwd)
}

/// Returns the exact canonical UTF-8 JSON bytes rendered by the native mobile approval
/// confirmation sheet before computing [`hash_canonical`] (Opus P0-5/M1/M3).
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
pub fn build_approval_signing_bytes(
    host_id: &str,
    ticket_id: &str,
    input_sha256: &str,
    decision: ApprovalDecisionKind,
    nonce: &str,
    issued_at: i64,
    expires_at: i64,
) -> Result<Vec<u8>> {
    approval_signing_bytes(
        host_id,
        ticket_id,
        input_sha256,
        decision,
        nonce,
        issued_at,
        expires_at,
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

/// Computes lowercase hex `SHA-256(utf8(text))` for binding steering text in
/// [`SignedSteeringConfirm`] (Opus review #23).
pub fn hash_steering_text(text: &str) -> String {
    steering_text_sha256_hex(text)
}

/// Builds the exact domain-separated bytes (`gitpulse-steering/v1\n` + canonical JSON)
/// signed by the mobile hardware P-256 key inside the native steering confirmation sheet.
#[allow(clippy::too_many_arguments)]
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

/// Seals a `<= 2 KiB` NSE/FCM wake push `preview_ct` blob.
pub fn seal_preview(
    sender_device_id: &str,
    sender_ed25519_seed: &[u8],
    recipient_x25519_pub: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>> {
    let seed = slice_to_array32(sender_ed25519_seed, "sender_ed25519_seed")?;
    let pubkey = slice_to_array32(recipient_x25519_pub, "recipient_x25519_pub")?;
    crypto::seal_preview(sender_device_id, &seed, &pubkey, plaintext)
}

/// Opens and authenticates a `<= 2 KiB` NSE/FCM wake push `preview_ct` blob.
pub fn open_preview(
    sealed_bytes: &[u8],
    recipient_x25519_secret: &[u8],
    sender_ed25519_pub: &[u8],
    expected_sender_device_id: &str,
) -> Result<Vec<u8>> {
    let secret = slice_to_array32(recipient_x25519_secret, "recipient_x25519_secret")?;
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
pub fn sign_relay_request(
    device_id: &str,
    ed25519_seed: &[u8],
    method: &str,
    request_uri: &str,
    timestamp_ms: i64,
    body: &[u8],
) -> Result<RelayAuthHeaders> {
    let seed = slice_to_array32(ed25519_seed, "ed25519_seed")?;
    crypto::sign_relay_request(device_id, &seed, method, request_uri, timestamp_ms, body)
}

/// Starts a Noise `IK` initiator handshake pinned to the verified responder `DeviceCertificate`
/// and a mandatory [`SignedRevocationList`] (pass `revocations_json = None` only when
/// `min_revocation_version == 0` during initial account bootstrap).
#[allow(clippy::too_many_arguments)]
pub fn tunnel_initiator_new(
    local_x25519_secret: &[u8],
    remote_cert_json: &str,
    identity_pub_ed25519: &[u8],
    revocations_json: Option<&str>,
    min_revocation_version: u64,
    now_sec: i64,
    stream_id: &str,
    host_epoch: u64,
) -> Result<NoiseHandshake> {
    let secret = slice_to_array32(local_x25519_secret, "local_x25519_secret")?;
    let identity_pub = slice_to_array32(identity_pub_ed25519, "identity_pub_ed25519")?;
    let cert: DeviceCertificate = serde_json::from_str(remote_cert_json)
        .map_err(|e| ProtocolError::Json(format!("remote_cert_json: {e}")))?;
    let revocations: Option<SignedRevocationList> = match revocations_json {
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
    NoiseHandshake::new_initiator(
        &secret,
        &cert,
        &identity_pub,
        policy,
        now_sec,
        stream_id,
        host_epoch,
    )
}

/// Starts a Noise `IK` responder handshake pinned to the verified initiator `DeviceCertificate`.
#[allow(clippy::too_many_arguments)]
pub fn tunnel_responder_new(
    local_x25519_secret: &[u8],
    expected_initiator_cert_json: &str,
    identity_pub_ed25519: &[u8],
    revocations_json: Option<&str>,
    min_revocation_version: u64,
    now_sec: i64,
    stream_id: &str,
    host_epoch: u64,
) -> Result<NoiseHandshake> {
    let secret = slice_to_array32(local_x25519_secret, "local_x25519_secret")?;
    let identity_pub = slice_to_array32(identity_pub_ed25519, "identity_pub_ed25519")?;
    let cert: DeviceCertificate = serde_json::from_str(expected_initiator_cert_json)
        .map_err(|e| ProtocolError::Json(format!("expected_initiator_cert_json: {e}")))?;
    let revocations: Option<SignedRevocationList> = match revocations_json {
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
    NoiseHandshake::new_responder(
        &secret,
        &cert,
        &identity_pub,
        policy,
        now_sec,
        stream_id,
        host_epoch,
    )
}

/// Derives the 32-byte Ed25519 public key from a 32-byte Ed25519 seed.
pub fn derive_ed25519_public(secret: &[u8]) -> Result<Vec<u8>> {
    let seed = slice_to_array32(secret, "ed25519_seed")?;
    Ok(crypto::ed25519_public_from_secret(&seed).to_vec())
}

/// Derives the 32-byte X25519 public key from a 32-byte X25519 secret scalar.
pub fn derive_x25519_public(secret: &[u8]) -> Result<Vec<u8>> {
    let scalar = slice_to_array32(secret, "x25519_secret")?;
    Ok(crypto::x25519_public_from_secret(&scalar).to_vec())
}

/// Encrypts a plaintext payload on an established Noise `IK` [`TunnelSession`].
pub fn tunnel_encrypt(session: &mut TunnelSession, plaintext: &[u8]) -> Result<Vec<u8>> {
    session.encrypt(plaintext)
}

/// Decrypts a framed ciphertext payload on an established Noise `IK` [`TunnelSession`],
/// enforcing the 1024-bit sliding replay window.
pub fn tunnel_decrypt(session: &mut TunnelSession, ciphertext: &[u8]) -> Result<Vec<u8>> {
    let plain = session.decrypt(ciphertext)?;
    Ok(plain.to_vec())
}

fn slice_to_array32(slice: &[u8], field: &str) -> Result<[u8; 32]> {
    slice
        .try_into()
        .map_err(|_| ProtocolError::InvalidInput(format!("{field} must be exactly 32 bytes")))
}

// ---------------------------------------------------------------------------
// UniFFI Proc-Macro Scaffolding & Shared Opaque Tunnel Handle Registry
// ---------------------------------------------------------------------------

use std::collections::HashMap;
#[cfg(feature = "native-ffi")]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

/// Process-global registry of in-flight Noise `IK` handshakes created by native
/// Swift/Kotlin (`native::tunnel_initiator_new` / `native::tunnel_responder_new`).
static HANDSHAKE_REGISTRY: LazyLock<Mutex<HashMap<String, NoiseHandshake>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Process-global registry of established Noise `IK` transport sessions keyed by
/// opaque `session_id` handles shared between native Swift/Kotlin and the JSI
/// TurboModule layer (`jsi::tunnel_encrypt`, `jsi::tunnel_decrypt`, `jsi::tunnel_close`).
static TUNNEL_REGISTRY: LazyLock<Mutex<HashMap<String, TunnelSession>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(feature = "native-ffi")]
static HANDLE_SEQ: AtomicU64 = AtomicU64::new(1);

#[cfg(feature = "native-ffi")]
fn next_opaque_session_id() -> Result<String> {
    let seq = HANDLE_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut rand_bytes = [0u8; 16];
    getrandom::fill(&mut rand_bytes).map_err(|e| ProtocolError::Rng(e.to_string()))?;
    let mut hex = String::with_capacity(32);
    for b in rand_bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(format!("wl-tun-{seq}-{hex}"))
}

#[cfg(feature = "native-ffi")]
fn parse_decision_kind(decision: &str) -> Result<ApprovalDecisionKind> {
    match decision {
        "allow_once" => Ok(ApprovalDecisionKind::AllowOnce),
        "deny" => Ok(ApprovalDecisionKind::Deny),
        "deny_and_interrupt" => Ok(ApprovalDecisionKind::DenyAndInterrupt),
        other => Err(ProtocolError::InvalidInput(format!(
            "invalid approval decision '{other}' (expected allow_once, deny, or deny_and_interrupt)"
        ))),
    }
}

#[cfg(feature = "native-ffi")]
fn decision_kind_as_str(kind: ApprovalDecisionKind) -> &'static str {
    match kind {
        ApprovalDecisionKind::AllowOnce => "allow_once",
        ApprovalDecisionKind::Deny => "deny",
        ApprovalDecisionKind::DenyAndInterrupt => "deny_and_interrupt",
    }
}

/// UniFFI-compatible error type mapped from [`ProtocolError`].
#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum FfiProtocolError {
    /// Cryptographic, canonicalization, certificate, or tunnel protocol failure.
    #[error("{message}")]
    Protocol {
        /// Human-readable error detail.
        message: String,
    },
}

impl From<ProtocolError> for FfiProtocolError {
    fn from(err: ProtocolError) -> Self {
        Self::Protocol {
            message: err.to_string(),
        }
    }
}

/// UniFFI-compatible relay authentication header bundle returned by [`native::sign_relay_request`].
#[cfg(feature = "native-ffi")]
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiRelayAuthHeaders {
    /// Device identifier (`X-GitPulse-Device`).
    pub device: String,
    /// Unix milliseconds as decimal string (`X-GitPulse-Timestamp`).
    pub timestamp: String,
    /// Standard base64-encoded 64-byte Ed25519 signature (`X-GitPulse-Signature`).
    pub signature: String,
}

/// UniFFI-compatible result returned by [`native::tunnel_initiator_new`].
#[cfg(feature = "native-ffi")]
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiTunnelInitResult {
    /// Opaque handle registered in the shared in-process registry for JSI/native use.
    pub session_id: String,
    /// Noise `IK` message 1 bytes (`-> e, es, s, ss`) to transmit to the host responder.
    pub handshake_init: Vec<u8>,
}

/// JSI-safe UniFFI surface (Opus M2/M4).
///
/// Exported to React Native's C++/JSI TurboModule via `uniffi-bindgen-react-native`
/// when built with `--no-default-features --features jsi-ffi`.
///
/// Security invariant: ZERO functions in this module accept or return raw private
/// keys, seeds, or Keychain/Keystore secrets. Tunnel encryption/decryption operates
/// strictly on opaque `session_id` handles created and authenticated by native code.
#[cfg(feature = "jsi-ffi")]
pub mod jsi {
    use super::*;

    /// UniFFI/JSI export of [`super::hash_canonical`].
    #[uniffi::export(name = "hash_canonical")]
    pub fn hash_canonical(
        tool_name: String,
        tool_input_json: String,
        cwd: String,
    ) -> std::result::Result<String, FfiProtocolError> {
        super::hash_canonical(&tool_name, &tool_input_json, &cwd).map_err(Into::into)
    }

    /// UniFFI/JSI export of [`super::render_canonical_tool_input`].
    #[uniffi::export(name = "render_canonical_tool_input")]
    pub fn render_canonical_tool_input(
        tool_name: String,
        tool_input_json: String,
        cwd: String,
    ) -> std::result::Result<String, FfiProtocolError> {
        super::render_canonical_tool_input(&tool_name, &tool_input_json, &cwd).map_err(Into::into)
    }

    /// UniFFI/JSI export of [`super::hash_steering_text`].
    #[uniffi::export(name = "hash_steering_text")]
    pub fn hash_steering_text(text: String) -> String {
        super::hash_steering_text(&text)
    }

    /// Encrypts `plaintext` on the established Noise `IK` tunnel identified by opaque `session_id`.
    #[uniffi::export(name = "tunnel_encrypt")]
    pub fn tunnel_encrypt(
        session_id: String,
        plaintext: Vec<u8>,
    ) -> std::result::Result<Vec<u8>, FfiProtocolError> {
        let mut sessions = TUNNEL_REGISTRY
            .lock()
            .map_err(|_| FfiProtocolError::Protocol {
                message: "tunnel registry mutex poisoned".to_string(),
            })?;
        let session = sessions
            .get_mut(&session_id)
            .ok_or_else(|| FfiProtocolError::Protocol {
                message: format!("Noise IK tunnel session not found: {session_id}"),
            })?;
        session.encrypt(&plaintext).map_err(Into::into)
    }

    /// Decrypts `ciphertext` on the established Noise `IK` tunnel identified by opaque `session_id`.
    #[uniffi::export(name = "tunnel_decrypt")]
    pub fn tunnel_decrypt(
        session_id: String,
        ciphertext: Vec<u8>,
    ) -> std::result::Result<Vec<u8>, FfiProtocolError> {
        let mut sessions = TUNNEL_REGISTRY
            .lock()
            .map_err(|_| FfiProtocolError::Protocol {
                message: "tunnel registry mutex poisoned".to_string(),
            })?;
        let session = sessions
            .get_mut(&session_id)
            .ok_or_else(|| FfiProtocolError::Protocol {
                message: format!("Noise IK tunnel session not found: {session_id}"),
            })?;
        let plain = session.decrypt(&ciphertext)?;
        Ok(plain.to_vec())
    }

    /// Closes and zeroizes any pending handshake or active tunnel session for `session_id`.
    #[uniffi::export(name = "tunnel_close")]
    pub fn tunnel_close(session_id: String) {
        if let Ok(mut pending) = HANDSHAKE_REGISTRY.lock() {
            pending.remove(&session_id);
        }
        if let Ok(mut sessions) = TUNNEL_REGISTRY.lock() {
            sessions.remove(&session_id);
        }
    }
}

/// Native-only UniFFI surface bound strictly in Swift (`WaylodeProtocol.xcframework`)
/// and Kotlin (`libwaylode_protocol.so`) — NEVER generated for JSI/JS.
#[cfg(feature = "native-ffi")]
pub mod native {
    use super::*;

    /// UniFFI/native export of [`super::build_approval_signing_bytes`].
    #[allow(clippy::too_many_arguments)]
    #[uniffi::export(name = "build_approval_signing_bytes")]
    pub fn build_approval_signing_bytes(
        host_id: String,
        ticket_id: String,
        input_sha256: String,
        decision: String,
        nonce: String,
        issued_at: i64,
        expires_at: i64,
    ) -> std::result::Result<Vec<u8>, FfiProtocolError> {
        let kind = parse_decision_kind(&decision)?;
        super::build_approval_signing_bytes(
            &host_id,
            &ticket_id,
            &input_sha256,
            kind,
            &nonce,
            issued_at,
            expires_at,
        )
        .map_err(Into::into)
    }

    /// UniFFI/native export of [`super::build_steering_signing_bytes`].
    #[allow(clippy::too_many_arguments)]
    #[uniffi::export(name = "build_steering_signing_bytes")]
    pub fn build_steering_signing_bytes(
        host_id: String,
        session_key: String,
        request_id: String,
        expect_route: String,
        text_sha256: String,
        nonce: String,
        issued_at: i64,
        expires_at: i64,
    ) -> std::result::Result<Vec<u8>, FfiProtocolError> {
        super::build_steering_signing_bytes(
            &host_id,
            &session_key,
            &request_id,
            &expect_route,
            &text_sha256,
            &nonce,
            issued_at,
            expires_at,
        )
        .map_err(Into::into)
    }

    /// UniFFI/native export of [`super::verify_approval_decision`].
    #[allow(clippy::too_many_arguments)]
    #[uniffi::export(name = "verify_approval_decision")]
    pub fn verify_approval_decision(
        decision_json: String,
        cert_json: String,
        identity_pub_ed25519: Vec<u8>,
        expected_host_id: String,
        expected_ticket_id: String,
        expected_input_sha256: String,
        revocations_json: String,
        min_revocation_version: u64,
        now_sec: i64,
    ) -> std::result::Result<String, FfiProtocolError> {
        let kind = super::verify_approval_decision(
            &decision_json,
            &cert_json,
            &identity_pub_ed25519,
            &expected_host_id,
            &expected_ticket_id,
            &expected_input_sha256,
            &revocations_json,
            min_revocation_version,
            now_sec,
        )?;
        Ok(decision_kind_as_str(kind).to_string())
    }

    /// UniFFI/native export of [`super::verify_steering_confirm`].
    #[allow(clippy::too_many_arguments)]
    #[uniffi::export(name = "verify_steering_confirm")]
    pub fn verify_steering_confirm(
        signed_json: String,
        text: String,
        cert_json: String,
        identity_pub_ed25519: Vec<u8>,
        expected_host_id: String,
        expected_session_key: String,
        expected_request_id: String,
        expected_route: String,
        revocations_json: String,
        min_revocation_version: u64,
        now_sec: i64,
    ) -> std::result::Result<(), FfiProtocolError> {
        super::verify_steering_confirm(
            &signed_json,
            &text,
            &cert_json,
            &identity_pub_ed25519,
            &expected_host_id,
            &expected_session_key,
            &expected_request_id,
            &expected_route,
            &revocations_json,
            min_revocation_version,
            now_sec,
        )
        .map_err(Into::into)
    }

    /// UniFFI/native export of [`super::seal_preview`].
    #[uniffi::export(name = "seal_preview")]
    pub fn seal_preview(
        sender_device_id: String,
        sender_ed25519_seed: Vec<u8>,
        recipient_x25519_pub: Vec<u8>,
        plaintext: Vec<u8>,
    ) -> std::result::Result<Vec<u8>, FfiProtocolError> {
        super::seal_preview(
            &sender_device_id,
            &sender_ed25519_seed,
            &recipient_x25519_pub,
            &plaintext,
        )
        .map_err(Into::into)
    }

    /// UniFFI/native export of [`super::open_preview`].
    #[uniffi::export(name = "open_preview")]
    pub fn open_preview(
        sealed_bytes: Vec<u8>,
        recipient_x25519_secret: Vec<u8>,
        sender_ed25519_pub: Vec<u8>,
        expected_sender_device_id: String,
    ) -> std::result::Result<Vec<u8>, FfiProtocolError> {
        super::open_preview(
            &sealed_bytes,
            &recipient_x25519_secret,
            &sender_ed25519_pub,
            &expected_sender_device_id,
        )
        .map_err(Into::into)
    }

    /// UniFFI/native export of [`super::sign_relay_request`].
    #[uniffi::export(name = "sign_relay_request")]
    pub fn sign_relay_request(
        device_id: String,
        ed25519_seed: Vec<u8>,
        method: String,
        request_uri: String,
        timestamp_ms: i64,
        body: Vec<u8>,
    ) -> std::result::Result<FfiRelayAuthHeaders, FfiProtocolError> {
        let headers = super::sign_relay_request(
            &device_id,
            &ed25519_seed,
            &method,
            &request_uri,
            timestamp_ms,
            &body,
        )?;
        Ok(FfiRelayAuthHeaders {
            device: headers.device_id,
            timestamp: headers.timestamp_ms.to_string(),
            signature: headers.signature_b64,
        })
    }

    /// UniFFI/native export of [`super::derive_ed25519_public`].
    #[uniffi::export(name = "derive_ed25519_public")]
    pub fn derive_ed25519_public(
        secret: Vec<u8>,
    ) -> std::result::Result<Vec<u8>, FfiProtocolError> {
        super::derive_ed25519_public(&secret).map_err(Into::into)
    }

    /// UniFFI/native export of [`super::derive_x25519_public`].
    #[uniffi::export(name = "derive_x25519_public")]
    pub fn derive_x25519_public(secret: Vec<u8>) -> std::result::Result<Vec<u8>, FfiProtocolError> {
        super::derive_x25519_public(&secret).map_err(Into::into)
    }

    /// Starts a Noise `IK` initiator handshake, writes msg1, and stores the pending
    /// handshake in the shared handle registry under an opaque `session_id`.
    #[allow(clippy::too_many_arguments)]
    #[uniffi::export(name = "tunnel_initiator_new")]
    pub fn tunnel_initiator_new(
        local_x25519_secret: Vec<u8>,
        remote_cert_json: String,
        identity_pub_ed25519: Vec<u8>,
        revocations_json: Option<String>,
        min_revocation_version: u64,
        now_sec: i64,
        stream_id: String,
        host_epoch: u64,
    ) -> std::result::Result<FfiTunnelInitResult, FfiProtocolError> {
        let rev_opt = revocations_json
            .as_deref()
            .filter(|raw| !raw.trim().is_empty());
        let mut handshake = super::tunnel_initiator_new(
            &local_x25519_secret,
            &remote_cert_json,
            &identity_pub_ed25519,
            rev_opt,
            min_revocation_version,
            now_sec,
            &stream_id,
            host_epoch,
        )?;
        let handshake_init = handshake.write_message(&[])?;
        let session_id = next_opaque_session_id()?;
        let mut pending = HANDSHAKE_REGISTRY
            .lock()
            .map_err(|_| FfiProtocolError::Protocol {
                message: "handshake registry mutex poisoned".to_string(),
            })?;
        pending.insert(session_id.clone(), handshake);
        Ok(FfiTunnelInitResult {
            session_id,
            handshake_init,
        })
    }

    /// Completes a pending Noise `IK` initiator handshake with responder `msg2`,
    /// promotes it to an active [`TunnelSession`] in the shared handle registry
    /// (accessible to both native code and JSI `tunnel_encrypt`/`tunnel_decrypt`),
    /// and returns the 32-byte handshake hash.
    #[uniffi::export(name = "tunnel_handshake_complete")]
    pub fn tunnel_handshake_complete(
        session_id: String,
        msg2: Vec<u8>,
    ) -> std::result::Result<Vec<u8>, FfiProtocolError> {
        let mut handshake = {
            let mut pending =
                HANDSHAKE_REGISTRY
                    .lock()
                    .map_err(|_| FfiProtocolError::Protocol {
                        message: "handshake registry mutex poisoned".to_string(),
                    })?;
            pending
                .remove(&session_id)
                .ok_or_else(|| FfiProtocolError::Protocol {
                    message: format!("Noise IK pending handshake not found: {session_id}"),
                })?
        };
        let _ = handshake.read_message(&msg2)?;
        let session = handshake.into_transport()?;
        let handshake_hash = session.handshake_hash().to_vec();
        let mut sessions = TUNNEL_REGISTRY
            .lock()
            .map_err(|_| FfiProtocolError::Protocol {
                message: "tunnel registry mutex poisoned".to_string(),
            })?;
        sessions.insert(session_id, session);
        Ok(handshake_hash)
    }

    /// Starts a Noise `IK` responder handshake, reads `msg1`, writes `msg2`, and
    /// registers the established [`TunnelSession`] in the shared handle registry.
    #[allow(clippy::too_many_arguments)]
    #[uniffi::export(name = "tunnel_responder_accept")]
    pub fn tunnel_responder_accept(
        local_x25519_secret: Vec<u8>,
        expected_initiator_cert_json: String,
        identity_pub_ed25519: Vec<u8>,
        revocations_json: Option<String>,
        min_revocation_version: u64,
        now_sec: i64,
        stream_id: String,
        host_epoch: u64,
        msg1: Vec<u8>,
    ) -> std::result::Result<FfiTunnelInitResult, FfiProtocolError> {
        let rev_opt = revocations_json
            .as_deref()
            .filter(|raw| !raw.trim().is_empty());
        let mut handshake = super::tunnel_responder_new(
            &local_x25519_secret,
            &expected_initiator_cert_json,
            &identity_pub_ed25519,
            rev_opt,
            min_revocation_version,
            now_sec,
            &stream_id,
            host_epoch,
        )?;
        let _ = handshake.read_message(&msg1)?;
        let msg2 = handshake.write_message(&[])?;
        let session = handshake.into_transport()?;
        let session_id = next_opaque_session_id()?;
        let mut sessions = TUNNEL_REGISTRY
            .lock()
            .map_err(|_| FfiProtocolError::Protocol {
                message: "tunnel registry mutex poisoned".to_string(),
            })?;
        sessions.insert(session_id.clone(), session);
        Ok(FfiTunnelInitResult {
            session_id,
            handshake_init: msg2,
        })
    }
}
