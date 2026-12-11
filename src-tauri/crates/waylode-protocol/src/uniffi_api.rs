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
use std::collections::HashMap;
use std::sync::Mutex;

/// Default staleness ceiling for cached verified revocation lists (15 minutes).
pub const DEFAULT_REVOCATION_STALE_TTL_SECS: u64 = 15 * 60;

/// Verified outcome returned when [`RevocationStateMachine::ingest_revocation_update`]
/// or [`RevocationStateMachine::tunnel_initiator_new`] accepts a signed revocation list.
/// Native Keychain/Keystore wrappers persist `version` and `verified_list_json` per `account_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevocationIngestResult {
    /// Logical account identifier (e.g. `"primary"` or a Space peer account ID).
    pub account_id: String,
    /// Verified monotonic `SignedRevocationList` version floor.
    pub version: u64,
    /// Revoked device IDs contained in the verified list.
    pub revoked_device_ids: Vec<String>,
    /// Unix timestamp (seconds) when the list was issued.
    pub issued_at: i64,
    /// Unix timestamp (seconds) when the list expires.
    pub expires_at: i64,
    /// Verified raw JSON of the [`SignedRevocationList`] to persist in Keychain/Keystore.
    pub verified_list_json: String,
}

/// Snapshot of a single account's revocation state after cold-start hydration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevocationAccountSnapshot {
    /// Logical account identifier.
    pub account_id: String,
    /// Current monotonic `min_revocation_version` floor.
    pub min_version: u64,
    /// Revoked device IDs if a fresh verified list is loaded; empty otherwise.
    pub revoked_device_ids: Vec<String>,
    /// True if a verified, non-expired list within `stale_ttl_secs` is loaded.
    pub has_fresh_list: bool,
    /// Verified raw JSON if `has_fresh_list` is true.
    pub verified_list_json: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct AccountRevocationState {
    min_version: u64,
    verified_list: Option<SignedRevocationList>,
    verified_list_json: Option<String>,
    last_refreshed_at: Option<i64>,
}

impl AccountRevocationState {
    fn is_fresh(&self, now_sec: i64, stale_ttl_secs: u64) -> bool {
        let (Some(refreshed), Some(list)) = (self.last_refreshed_at, &self.verified_list) else {
            return false;
        };
        if now_sec >= list.expires_at {
            return false;
        }
        let age = now_sec.saturating_sub(refreshed);
        age <= i64::try_from(stale_ttl_secs).unwrap_or(i64::MAX)
    }
}

/// Native per-account revocation verification and monotonic floor state machine.
///
/// Owns all `min_revocation_version` floors and verified [`SignedRevocationList`]
/// state in Rust so JS callers can never supply or downgrade `min_revocation_version`.
#[derive(Debug)]
pub struct RevocationStateMachine {
    stale_ttl_secs: u64,
    accounts: Mutex<HashMap<String, AccountRevocationState>>,
}

impl Default for RevocationStateMachine {
    fn default() -> Self {
        Self::new(DEFAULT_REVOCATION_STALE_TTL_SECS)
    }
}

impl RevocationStateMachine {
    /// Creates a new [`RevocationStateMachine`] with the specified staleness TTL in seconds.
    pub fn new(stale_ttl_secs: u64) -> Self {
        Self {
            stale_ttl_secs,
            accounts: Mutex::new(HashMap::new()),
        }
    }

    /// Hydrates an account from persisted Keychain/Keystore state on cold start.
    ///
    /// Always preserves `persisted_min_version` as a monotonic floor. If
    /// `persisted_list_json` is present, it MUST pass `verify_revocation_list`
    /// against `identity_pub_ed25519` and be within `stale_ttl_secs` before
    /// being trusted; otherwise the cached list remains empty (fail-closed)
    /// while the monotonic floor stays enforced.
    pub fn hydrate_account(
        &self,
        account_id: &str,
        identity_pub_ed25519: &[u8],
        persisted_min_version: u64,
        persisted_list_json: Option<&str>,
        now_sec: i64,
    ) -> Result<RevocationAccountSnapshot> {
        let identity_pub = slice_to_array32(identity_pub_ed25519, "identity_pub_ed25519")?;
        let mut guard = self
            .accounts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = guard.entry(account_id.to_string()).or_default();
        entry.min_version = entry.min_version.max(persisted_min_version);

        if let Some(raw) = persisted_list_json.filter(|s| !s.trim().is_empty()) {
            if let Ok(list) = serde_json::from_str::<SignedRevocationList>(raw) {
                let age = now_sec.saturating_sub(list.issued_at);
                let within_ttl = age <= i64::try_from(self.stale_ttl_secs).unwrap_or(i64::MAX);
                if within_ttl
                    && crypto::verify_revocation_list(
                        &list,
                        &identity_pub,
                        entry.min_version,
                        now_sec,
                    )
                    .is_ok()
                {
                    entry.min_version = entry.min_version.max(list.version);
                    entry.last_refreshed_at = Some(list.issued_at);
                    entry.verified_list = Some(list);
                    entry.verified_list_json = Some(raw.to_string());
                }
            }
        }

        let has_fresh_list = entry.is_fresh(now_sec, self.stale_ttl_secs);
        Ok(RevocationAccountSnapshot {
            account_id: account_id.to_string(),
            min_version: entry.min_version,
            revoked_device_ids: if has_fresh_list {
                entry
                    .verified_list
                    .as_ref()
                    .map(|l| l.revoked_device_ids.clone())
                    .unwrap_or_default()
            } else {
                Vec::new()
            },
            has_fresh_list,
            verified_list_json: if has_fresh_list {
                entry.verified_list_json.clone()
            } else {
                None
            },
        })
    }

    /// Returns the current monotonic `min_version` floor for `account_id`.
    pub fn min_version(&self, account_id: &str) -> u64 {
        let guard = self
            .accounts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(account_id).map(|e| e.min_version).unwrap_or(0)
    }

    /// Returns the cached verified revocation list JSON if present and fresh at `now_sec`.
    pub fn verified_list_json(&self, account_id: &str, now_sec: i64) -> Option<String> {
        let guard = self
            .accounts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = guard.get(account_id)?;
        if entry.is_fresh(now_sec, self.stale_ttl_secs) {
            entry.verified_list_json.clone()
        } else {
            None
        }
    }

    /// Verifies and ingests a live or fetched [`SignedRevocationList`] JSON for `account_id`.
    ///
    /// Rejects forged signatures, expired timestamps, future `issued_at`, or rolled-back
    /// versions (`list.version < min_version`) without altering state.
    pub fn ingest_revocation_update(
        &self,
        account_id: &str,
        identity_pub_ed25519: &[u8],
        revocations_json: &str,
        now_sec: i64,
    ) -> Result<RevocationIngestResult> {
        let identity_pub = slice_to_array32(identity_pub_ed25519, "identity_pub_ed25519")?;
        let list: SignedRevocationList = serde_json::from_str(revocations_json)
            .map_err(|e| ProtocolError::Json(format!("revocations_json: {e}")))?;

        let mut guard = self
            .accounts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let current_min = guard.get(account_id).map(|e| e.min_version).unwrap_or(0);
        crypto::verify_revocation_list(&list, &identity_pub, current_min, now_sec)?;

        let result = RevocationIngestResult {
            account_id: account_id.to_string(),
            version: list.version,
            revoked_device_ids: list.revoked_device_ids.clone(),
            issued_at: list.issued_at,
            expires_at: list.expires_at,
            verified_list_json: revocations_json.to_string(),
        };

        let entry = guard.entry(account_id.to_string()).or_default();
        entry.min_version = list.version;
        entry.verified_list = Some(list);
        entry.verified_list_json = Some(revocations_json.to_string());
        entry.last_refreshed_at = Some(now_sec);

        Ok(result)
    }

    /// Starts a Noise `IK` initiator handshake, verifying `revocations_json` against
    /// this state machine's monotonic floor for `account_id` and advancing the floor
    /// atomically. When `revocations_json` is `None`, reuses the last verified list
    /// if fresh within `stale_ttl_secs` (or permits `NeverIssued` only during initial
    /// bootstrap when `min_version == 0` and no list has ever been installed).
    #[allow(clippy::too_many_arguments)]
    pub fn tunnel_initiator_new(
        &self,
        account_id: &str,
        local_x25519_secret: &[u8],
        remote_cert_json: &str,
        identity_pub_ed25519: &[u8],
        revocations_json: Option<&str>,
        now_sec: i64,
        stream_id: &str,
        host_epoch: u64,
    ) -> Result<(NoiseHandshake, Option<RevocationIngestResult>)> {
        let secret = slice_to_array32(local_x25519_secret, "local_x25519_secret")?;
        let identity_pub = slice_to_array32(identity_pub_ed25519, "identity_pub_ed25519")?;
        let cert: DeviceCertificate = serde_json::from_str(remote_cert_json)
            .map_err(|e| ProtocolError::Json(format!("remote_cert_json: {e}")))?;

        let mut guard = self
            .accounts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let current_min = guard.get(account_id).map(|e| e.min_version).unwrap_or(0);

        if let Some(raw) = revocations_json.filter(|s| !s.trim().is_empty()) {
            let list: SignedRevocationList = serde_json::from_str(raw)
                .map_err(|e| ProtocolError::Json(format!("revocations_json: {e}")))?;
            crypto::verify_revocation_list(&list, &identity_pub, current_min, now_sec)?;

            let ingest = RevocationIngestResult {
                account_id: account_id.to_string(),
                version: list.version,
                revoked_device_ids: list.revoked_device_ids.clone(),
                issued_at: list.issued_at,
                expires_at: list.expires_at,
                verified_list_json: raw.to_string(),
            };

            let entry = guard.entry(account_id.to_string()).or_default();
            entry.min_version = list.version;
            entry.verified_list = Some(list.clone());
            entry.verified_list_json = Some(raw.to_string());
            entry.last_refreshed_at = Some(now_sec);

            let policy = RevocationPolicy::Enforced {
                list: &list,
                min_version: entry.min_version,
            };
            let handshake = NoiseHandshake::new_initiator(
                &secret,
                &cert,
                &identity_pub,
                policy,
                now_sec,
                stream_id,
                host_epoch,
            )?;
            return Ok((handshake, Some(ingest)));
        }

        if let Some(entry) = guard.get(account_id) {
            if entry.is_fresh(now_sec, self.stale_ttl_secs) {
                if let Some(list) = entry.verified_list.as_ref() {
                    let policy = RevocationPolicy::Enforced {
                        list,
                        min_version: entry.min_version,
                    };
                    let handshake = NoiseHandshake::new_initiator(
                        &secret,
                        &cert,
                        &identity_pub,
                        policy,
                        now_sec,
                        stream_id,
                        host_epoch,
                    )?;
                    return Ok((handshake, None));
                }
            }
            if entry.min_version > 0 || entry.verified_list.is_some() {
                return Err(ProtocolError::Expired(
                    "revocation list missing or stale past TTL; failing closed".into(),
                ));
            }
        }

        let handshake = NoiseHandshake::new_initiator(
            &secret,
            &cert,
            &identity_pub,
            RevocationPolicy::NeverIssued { min_version: 0 },
            now_sec,
            stream_id,
            host_epoch,
        )?;
        Ok((handshake, None))
    }
}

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

/// Starts a Noise `IK` initiator handshake pinned to the verified responder `DeviceCertificate`,
/// verifying `revocations_json` against `state_machine` for `account_id` and advancing the
/// monotonic floor atomically. Callers cannot supply `min_revocation_version`.
#[allow(clippy::too_many_arguments)]
pub fn tunnel_initiator_new(
    state_machine: &RevocationStateMachine,
    account_id: &str,
    local_x25519_secret: &[u8],
    remote_cert_json: &str,
    identity_pub_ed25519: &[u8],
    revocations_json: Option<&str>,
    now_sec: i64,
    stream_id: &str,
    host_epoch: u64,
) -> Result<(NoiseHandshake, Option<RevocationIngestResult>)> {
    state_machine.tunnel_initiator_new(
        account_id,
        local_x25519_secret,
        remote_cert_json,
        identity_pub_ed25519,
        revocations_json,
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
