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

use zeroize::Zeroizing;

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
    let seed = slice_to_secret_array32(sender_ed25519_seed, "sender_ed25519_seed")?;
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
    let secret = slice_to_secret_array32(recipient_x25519_secret, "recipient_x25519_secret")?;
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
    let seed = slice_to_secret_array32(ed25519_seed, "ed25519_seed")?;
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
    let secret = slice_to_secret_array32(local_x25519_secret, "local_x25519_secret")?;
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
    let secret = slice_to_secret_array32(local_x25519_secret, "local_x25519_secret")?;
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

/// Copies a 32-byte secret key directly into a [`Zeroizing`] buffer so no unzeroized
/// stack copy of key material remains in memory after the call returns.
fn slice_to_secret_array32(slice: &[u8], field: &str) -> Result<Zeroizing<[u8; 32]>> {
    if slice.len() != 32 {
        return Err(ProtocolError::InvalidInput(format!(
            "{field} must be exactly 32 bytes"
        )));
    }
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(slice);
    Ok(out)
}

/// UniFFI-exported iOS/Swift FFI bindings for `waylode-protocol`.
///
/// Wraps the plain Rust functions in [`crate::uniffi_api`] with UniFFI-compatible
/// owned types, thread-safe `Arc`-managed [`NoiseHandshake`] and [`TunnelSession`]
/// objects, and `Zeroizing` secret buffers so raw key material is scrubbed on drop.
#[cfg(feature = "uniffi-bridge")]
pub mod uniffi_exports {
    use std::sync::{Arc, Mutex};

    use zeroize::Zeroizing;

    use crate::crypto::{self, RelayAuthHeaders};
    use crate::error::{ProtocolError, Result};
    use crate::uniffi_api;
    use crate::wire::ApprovalDecisionKind;

    /// Thread-safe UniFFI handle wrapping a Noise `IK` handshake state.
    #[derive(uniffi::Object)]
    pub struct NoiseHandshake {
        inner: Mutex<Option<crypto::NoiseHandshake>>,
    }

    #[uniffi::export]
    impl NoiseHandshake {
        /// Writes the next Noise `IK` handshake message (payload must be empty).
        pub fn write_message(&self, payload: Vec<u8>) -> Result<Vec<u8>> {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| ProtocolError::Noise("handshake lock poisoned".to_string()))?;
            let hs = guard.as_mut().ok_or_else(|| {
                ProtocolError::Noise("Noise handshake already transitioned or consumed".to_string())
            })?;
            hs.write_message(&payload)
        }

        /// Reads an incoming Noise `IK` handshake message and verifies the pinned static key.
        pub fn read_message(&self, message: Vec<u8>) -> Result<Vec<u8>> {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| ProtocolError::Noise("handshake lock poisoned".to_string()))?;
            let hs = guard.as_mut().ok_or_else(|| {
                ProtocolError::Noise("Noise handshake already transitioned or consumed".to_string())
            })?;
            hs.read_message(&message)
        }

        /// Returns `true` once both Noise `IK` handshake messages have been exchanged.
        pub fn is_handshake_finished(&self) -> bool {
            self.inner
                .lock()
                .ok()
                .and_then(|g| {
                    g.as_ref()
                        .map(crypto::NoiseHandshake::is_handshake_finished)
                })
                .unwrap_or(false)
        }

        /// Consumes the completed handshake and returns an authenticated [`TunnelSession`].
        pub fn into_transport(&self) -> Result<Arc<TunnelSession>> {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| ProtocolError::Noise("handshake lock poisoned".to_string()))?;
            let hs = guard.take().ok_or_else(|| {
                ProtocolError::Noise("Noise handshake already transitioned or consumed".to_string())
            })?;
            let session = hs.into_transport()?;
            Ok(Arc::new(TunnelSession {
                inner: Mutex::new(session),
            }))
        }
    }

    /// Thread-safe UniFFI handle wrapping an established Noise `IK` transport session.
    #[derive(uniffi::Object)]
    pub struct TunnelSession {
        inner: Mutex<crypto::TunnelSession>,
    }

    #[uniffi::export]
    impl TunnelSession {
        /// Returns the 32-byte Noise handshake hash `h` for channel binding.
        pub fn handshake_hash(&self) -> Vec<u8> {
            self.inner
                .lock()
                .map(|s| s.handshake_hash().to_vec())
                .unwrap_or_default()
        }

        /// Encrypts `plaintext` with the next monotonic sequence number.
        pub fn encrypt(&self, plaintext: Vec<u8>) -> Result<Vec<u8>> {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| ProtocolError::Noise("tunnel session lock poisoned".to_string()))?;
            guard.encrypt(&plaintext)
        }

        /// Decrypts a framed ciphertext enforcing the 1024-bit sliding replay window.
        pub fn decrypt(&self, ciphertext: Vec<u8>) -> Result<Vec<u8>> {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| ProtocolError::Noise("tunnel session lock poisoned".to_string()))?;
            let plain = guard.decrypt(&ciphertext)?;
            Ok(plain.to_vec())
        }
    }

    /// Computes lowercase hex `input_sha256` from `tool_name`, `tool_input_json`, and `cwd`.
    #[uniffi::export]
    pub fn hash_canonical(
        tool_name: String,
        tool_input_json: String,
        cwd: String,
    ) -> Result<String> {
        uniffi_api::hash_canonical(&tool_name, &tool_input_json, &cwd)
    }

    /// Returns the exact canonical UTF-8 JSON rendered by the native approval sheet.
    #[uniffi::export]
    pub fn render_canonical_tool_input(
        tool_name: String,
        tool_input_json: String,
        cwd: String,
    ) -> Result<String> {
        uniffi_api::render_canonical_tool_input(&tool_name, &tool_input_json, &cwd)
    }

    /// Builds domain-separated bytes signed by the mobile hardware P-256 approval key.
    #[allow(clippy::too_many_arguments)]
    #[uniffi::export]
    pub fn build_approval_signing_bytes(
        host_id: String,
        ticket_id: String,
        input_sha256: String,
        decision: ApprovalDecisionKind,
        nonce: String,
        issued_at: i64,
        expires_at: i64,
    ) -> Result<Vec<u8>> {
        uniffi_api::build_approval_signing_bytes(
            &host_id,
            &ticket_id,
            &input_sha256,
            decision,
            &nonce,
            issued_at,
            expires_at,
        )
    }

    /// Verifies a JSON-encoded `SignedApprovalDecision` with mandatory revocation checking.
    #[allow(clippy::too_many_arguments)]
    #[uniffi::export]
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
    ) -> Result<ApprovalDecisionKind> {
        uniffi_api::verify_approval_decision(
            &decision_json,
            &cert_json,
            &identity_pub_ed25519,
            &expected_host_id,
            &expected_ticket_id,
            &expected_input_sha256,
            &revocations_json,
            min_revocation_version,
            now_sec,
        )
    }

    /// Computes lowercase hex `SHA-256(utf8(text))` for steering confirmation binding.
    #[uniffi::export]
    pub fn hash_steering_text(text: String) -> String {
        uniffi_api::hash_steering_text(&text)
    }

    /// Builds domain-separated bytes signed by the mobile hardware P-256 key for steering.
    #[allow(clippy::too_many_arguments)]
    #[uniffi::export]
    pub fn build_steering_signing_bytes(
        host_id: String,
        session_key: String,
        request_id: String,
        expect_route: String,
        text_sha256: String,
        nonce: String,
        issued_at: i64,
        expires_at: i64,
    ) -> Result<Vec<u8>> {
        uniffi_api::build_steering_signing_bytes(
            &host_id,
            &session_key,
            &request_id,
            &expect_route,
            &text_sha256,
            &nonce,
            issued_at,
            expires_at,
        )
    }

    /// Verifies a JSON-encoded `SignedSteeringConfirm` with mandatory revocation checking.
    #[allow(clippy::too_many_arguments)]
    #[uniffi::export]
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
    ) -> Result<()> {
        uniffi_api::verify_steering_confirm(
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
    }

    /// Seals a `<= 2 KiB` wake push `preview_ct` blob.
    #[uniffi::export]
    pub fn seal_preview(
        sender_device_id: String,
        sender_ed25519_seed: Vec<u8>,
        recipient_x25519_pub: Vec<u8>,
        plaintext: Vec<u8>,
    ) -> Result<Vec<u8>> {
        let seed = Zeroizing::new(sender_ed25519_seed);
        uniffi_api::seal_preview(&sender_device_id, &seed, &recipient_x25519_pub, &plaintext)
    }

    /// Opens and authenticates a `<= 2 KiB` wake push `preview_ct` blob.
    #[uniffi::export]
    pub fn open_preview(
        sealed_bytes: Vec<u8>,
        recipient_x25519_secret: Vec<u8>,
        sender_ed25519_pub: Vec<u8>,
        expected_sender_device_id: String,
    ) -> Result<Vec<u8>> {
        let secret = Zeroizing::new(recipient_x25519_secret);
        uniffi_api::open_preview(
            &sealed_bytes,
            &secret,
            &sender_ed25519_pub,
            &expected_sender_device_id,
        )
    }

    /// Signs an HTTP or WebSocket upgrade request for `gitpulse-relay`.
    #[uniffi::export]
    pub fn sign_relay_request(
        device_id: String,
        ed25519_seed: Vec<u8>,
        method: String,
        request_uri: String,
        timestamp_ms: i64,
        body: Vec<u8>,
    ) -> Result<RelayAuthHeaders> {
        let seed = Zeroizing::new(ed25519_seed);
        uniffi_api::sign_relay_request(
            &device_id,
            &seed,
            &method,
            &request_uri,
            timestamp_ms,
            &body,
        )
    }

    /// Starts a Noise `IK` initiator handshake pinned to the verified responder certificate.
    #[allow(clippy::too_many_arguments)]
    #[uniffi::export]
    pub fn tunnel_initiator_new(
        local_x25519_secret: Vec<u8>,
        remote_cert_json: String,
        identity_pub_ed25519: Vec<u8>,
        revocations_json: Option<String>,
        min_revocation_version: u64,
        now_sec: i64,
        stream_id: String,
        host_epoch: u64,
    ) -> Result<Arc<NoiseHandshake>> {
        let secret = Zeroizing::new(local_x25519_secret);
        let hs = uniffi_api::tunnel_initiator_new(
            &secret,
            &remote_cert_json,
            &identity_pub_ed25519,
            revocations_json.as_deref(),
            min_revocation_version,
            now_sec,
            &stream_id,
            host_epoch,
        )?;
        Ok(Arc::new(NoiseHandshake {
            inner: Mutex::new(Some(hs)),
        }))
    }

    /// Starts a Noise `IK` responder handshake pinned to the verified initiator certificate.
    #[allow(clippy::too_many_arguments)]
    #[uniffi::export]
    pub fn tunnel_responder_new(
        local_x25519_secret: Vec<u8>,
        expected_initiator_cert_json: String,
        identity_pub_ed25519: Vec<u8>,
        revocations_json: Option<String>,
        min_revocation_version: u64,
        now_sec: i64,
        stream_id: String,
        host_epoch: u64,
    ) -> Result<Arc<NoiseHandshake>> {
        let secret = Zeroizing::new(local_x25519_secret);
        let hs = uniffi_api::tunnel_responder_new(
            &secret,
            &expected_initiator_cert_json,
            &identity_pub_ed25519,
            revocations_json.as_deref(),
            min_revocation_version,
            now_sec,
            &stream_id,
            host_epoch,
        )?;
        Ok(Arc::new(NoiseHandshake {
            inner: Mutex::new(Some(hs)),
        }))
    }

    /// Encrypts `plaintext` on an established Noise `IK` [`TunnelSession`].
    #[uniffi::export]
    pub fn tunnel_encrypt(session: Arc<TunnelSession>, plaintext: Vec<u8>) -> Result<Vec<u8>> {
        session.encrypt(plaintext)
    }

    /// Decrypts a framed ciphertext on an established Noise `IK` [`TunnelSession`].
    #[uniffi::export]
    pub fn tunnel_decrypt(session: Arc<TunnelSession>, ciphertext: Vec<u8>) -> Result<Vec<u8>> {
        session.decrypt(ciphertext)
    }
}
