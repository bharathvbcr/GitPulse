//! Dedicated E2EE Cloud A2A protocol (`CA2A` v1) for `/v1/spaces/{id}/a2a`.
//!
//! Transports typed `TeammatePeerAgent` envelopes, `handoff_id`, hop counters,
//! and signed delivery receipts directly between `agent_bus` instances across
//! machines while keeping `gitpulse-relay` strictly zero-knowledge:
//!
//! - All cleartext message fields (`body`, `from_peer`, `to_peer`, `provider`,
//!   `branch`, `thread_key`, `kind`, `repo_hint`) are sealed inside a
//!   per-envelope ephemeral X25519 + HKDF-SHA256 + ChaCha20-Poly1305 AEAD
//!   ciphertext bound to all outer routing metadata via AAD.
//! - The outer envelope is signed with the sender device's Ed25519 key over a
//!   domain-separated SHA-256 digest (`gitpulse-cloud-a2a/v1/sig\0`).
//! - Receiving hosts return a signed [`CloudA2aReceipt`] over a domain-separated
//!   SHA-256 digest (`gitpulse-cloud-a2a/v1/receipt\0`).

use crate::error::{ProtocolError, Result};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chacha20poly1305::{AeadInOut, ChaCha20Poly1305, KeyInit};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use x25519_dalek::{x25519, X25519_BASEPOINT_BYTES};
use zeroize::Zeroizing;

/// Wire version of the Cloud A2A envelope and receipt protocol.
pub const CLOUD_A2A_VERSION: u8 = 1;

/// Maximum plaintext message body size matching `agent_bus::MAX_MESSAGE_BODY_BYTES` (16 KiB).
pub const MAX_CLOUD_A2A_BODY_BYTES: usize = 16 * 1024;

/// Default maximum hop limit for cross-machine agent envelopes.
pub const DEFAULT_CLOUD_A2A_MAX_HOPS: u32 = 6;

/// Hard upper bound on `max_hops` accepted on the wire to prevent feedback loops.
pub const MAX_CLOUD_A2A_HOPS: u32 = 16;

/// Maximum base64 ciphertext size accepted on the wire (48 KiB).
pub const MAX_CLOUD_A2A_CIPHERTEXT_B64: usize = 48 * 1024;

const DOMAIN_A2A_SALT: &[u8] = b"gitpulse-cloud-a2a/v1/salt\0";
const DOMAIN_A2A_INFO: &[u8] = b"gitpulse-cloud-a2a/v1/aead\0";
const DOMAIN_A2A_AAD: &[u8] = b"gitpulse-cloud-a2a/v1/aad\0";
const DOMAIN_A2A_SIG: &[u8] = b"gitpulse-cloud-a2a/v1/sig\0";
const DOMAIN_A2A_RECEIPT: &[u8] = b"gitpulse-cloud-a2a/v1/receipt\0";

/// Cleartext Cloud A2A payload sealed inside [`CloudA2aEnvelope::ciphertext_b64`].
/// Never visible to `gitpulse-relay`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudA2aPayload {
    /// Sender peer identifier on Host A's `agent_bus`.
    pub from_peer: String,
    /// Target peer selector on Host B's `agent_bus`.
    pub to_peer: String,
    /// Sender agent provider (`claude`, `codex`, `agy`, etc.).
    pub provider: String,
    /// Message kind (`note`, `ask`, `reply`, `handoff`, `contract_change`, `completion`).
    pub kind: String,
    /// Secret-redacted message body (`<= MAX_CLOUD_A2A_BODY_BYTES`).
    pub body: String,
    /// Optional branch hint (encrypted; never visible to relay).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub branch: String,
    /// Optional conversation thread key.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub thread_key: String,
    /// Optional `msg_id` this envelope replies to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_reply_to: Option<String>,
    /// Optional repository hint (never a raw local path; encrypted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_hint: Option<String>,
    /// Optional handoff identifier matching the outer envelope's `handoff_id`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub handoff_id: String,
}

/// Zero-knowledge outer wire envelope transported over `/v1/spaces/{id}/a2a`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudA2aEnvelope {
    /// Protocol version (`1`).
    pub v: u8,
    /// Team Space identifier.
    pub space_id: String,
    /// Unique message identifier (`1..=64` ASCII `[A-Za-z0-9._-]`).
    pub msg_id: String,
    /// Optional opaque handoff identifier (empty when not part of a handoff).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub handoff_id: String,
    /// Sender account identifier (`gh:<id>` / `g:<sub>`).
    pub sender_account: String,
    /// Sender device identifier.
    pub sender_device_id: String,
    /// Target recipient device identifier.
    pub recipient_device_id: String,
    /// Current hop counter (`>= 1`, strictly `< max_hops`).
    pub hop: u32,
    /// Maximum hop ceiling (`1..=MAX_CLOUD_A2A_HOPS`).
    pub max_hops: u32,
    /// RFC 3339 creation timestamp.
    pub created_at: String,
    /// Ephemeral X25519 public key (32 bytes, standard base64).
    pub ephemeral_x25519_pub_b64: String,
    /// 12-byte ChaCha20-Poly1305 nonce (standard base64).
    pub nonce_b64: String,
    /// AEAD ciphertext + 16-byte Poly1305 tag over JSON-serialized [`CloudA2aPayload`].
    pub ciphertext_b64: String,
    /// Sender Ed25519 signature (64 bytes, standard base64) over [`cloud_a2a_envelope_sig_digest`].
    pub signature_b64: String,
}

/// Delivery receipt status signed by the receiving host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloudA2aReceiptStatus {
    /// Envelope was decrypted, verified, and written to Host B's `agent_bus`.
    Delivered,
    /// Envelope exceeded hop limit (`hop >= max_hops`) and was refused.
    RejectedHopLimit,
    /// Sender exceeded per-device rate limit and was refused.
    RejectedRateLimit,
    /// Envelope was refused by local policy or capability gate.
    RejectedPolicy,
}

impl CloudA2aReceiptStatus {
    /// Canonical snake_case wire string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::RejectedHopLimit => "rejected_hop_limit",
            Self::RejectedRateLimit => "rejected_rate_limit",
            Self::RejectedPolicy => "rejected_policy",
        }
    }
}

/// Cryptographically signed delivery receipt returned by Host B for a [`CloudA2aEnvelope`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudA2aReceipt {
    /// Protocol version (`1`).
    pub v: u8,
    /// Team Space identifier.
    pub space_id: String,
    /// Acknowledged message identifier.
    pub msg_id: String,
    /// Optional handoff identifier from the acknowledged envelope.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub handoff_id: String,
    /// Original sender device identifier.
    pub sender_device_id: String,
    /// Receiving (signing) device identifier.
    pub recipient_device_id: String,
    /// RFC 3339 acceptance timestamp.
    pub accepted_at: String,
    /// Delivery outcome.
    pub status: CloudA2aReceiptStatus,
    /// `agent_bus` sequence number assigned on Host B (0 when rejected).
    #[serde(default)]
    pub bus_seq: u64,
    /// Receiver Ed25519 signature (64 bytes, standard base64) over [`cloud_a2a_receipt_sig_digest`].
    pub signature_b64: String,
}

fn check_a2a_id(id: &str, what: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(ProtocolError::InvalidInput(format!("invalid {what}")))
    }
}

fn push_len_str(out: &mut Vec<u8>, s: &str) -> Result<()> {
    let bytes = s.as_bytes();
    let len = u16::try_from(bytes.len())
        .map_err(|_| ProtocolError::InvalidInput("field exceeds u16 length".into()))?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn build_envelope_aad(
    space_id: &str,
    msg_id: &str,
    handoff_id: &str,
    sender_account: &str,
    sender_device_id: &str,
    recipient_device_id: &str,
    hop: u32,
    max_hops: u32,
    created_at: &str,
) -> Result<Vec<u8>> {
    let mut aad = Vec::with_capacity(256);
    aad.extend_from_slice(DOMAIN_A2A_AAD);
    aad.push(CLOUD_A2A_VERSION);
    push_len_str(&mut aad, space_id)?;
    push_len_str(&mut aad, msg_id)?;
    push_len_str(&mut aad, handoff_id)?;
    push_len_str(&mut aad, sender_account)?;
    push_len_str(&mut aad, sender_device_id)?;
    push_len_str(&mut aad, recipient_device_id)?;
    aad.extend_from_slice(&hop.to_be_bytes());
    aad.extend_from_slice(&max_hops.to_be_bytes());
    push_len_str(&mut aad, created_at)?;
    Ok(aad)
}

/// Computes the domain-separated SHA-256 signing digest for a [`CloudA2aEnvelope`].
pub fn cloud_a2a_envelope_sig_digest(env: &CloudA2aEnvelope) -> Result<[u8; 32]> {
    let aad = build_envelope_aad(
        &env.space_id,
        &env.msg_id,
        &env.handoff_id,
        &env.sender_account,
        &env.sender_device_id,
        &env.recipient_device_id,
        env.hop,
        env.max_hops,
        &env.created_at,
    )?;
    let mut hasher = Sha256::new();
    hasher.update(DOMAIN_A2A_SIG);
    hasher.update((aad.len() as u32).to_be_bytes());
    hasher.update(&aad);
    hasher.update((env.ephemeral_x25519_pub_b64.len() as u32).to_be_bytes());
    hasher.update(env.ephemeral_x25519_pub_b64.as_bytes());
    hasher.update((env.nonce_b64.len() as u32).to_be_bytes());
    hasher.update(env.nonce_b64.as_bytes());
    hasher.update((env.ciphertext_b64.len() as u32).to_be_bytes());
    hasher.update(env.ciphertext_b64.as_bytes());
    Ok(hasher.finalize().into())
}

/// Computes the domain-separated SHA-256 signing digest for a [`CloudA2aReceipt`].
pub fn cloud_a2a_receipt_sig_digest(receipt: &CloudA2aReceipt) -> Result<[u8; 32]> {
    let mut buf = Vec::with_capacity(256);
    buf.extend_from_slice(DOMAIN_A2A_RECEIPT);
    buf.push(receipt.v);
    push_len_str(&mut buf, &receipt.space_id)?;
    push_len_str(&mut buf, &receipt.msg_id)?;
    push_len_str(&mut buf, &receipt.handoff_id)?;
    push_len_str(&mut buf, &receipt.sender_device_id)?;
    push_len_str(&mut buf, &receipt.recipient_device_id)?;
    push_len_str(&mut buf, &receipt.accepted_at)?;
    push_len_str(&mut buf, receipt.status.as_str())?;
    buf.extend_from_slice(&receipt.bus_seq.to_be_bytes());
    Ok(Sha256::digest(&buf).into())
}

fn derive_aead_key(
    shared: &[u8; 32],
    eph_pub: &[u8; 32],
    recip_pub: &[u8; 32],
) -> Result<Zeroizing<[u8; 32]>> {
    let mut salt_hasher = Sha256::new();
    salt_hasher.update(DOMAIN_A2A_SALT);
    salt_hasher.update(eph_pub);
    salt_hasher.update(recip_pub);
    let salt: [u8; 32] = salt_hasher.finalize().into();
    let hk = Hkdf::<Sha256>::new(Some(&salt), shared);
    let mut key = Zeroizing::new([0u8; 32]);
    hk.expand(DOMAIN_A2A_INFO, &mut *key)
        .map_err(|_| ProtocolError::Aead("HKDF expand failed for Cloud A2A key".into()))?;
    Ok(key)
}

fn validate_hop_bounds(hop: u32, max_hops: u32) -> Result<()> {
    if max_hops == 0 || max_hops > MAX_CLOUD_A2A_HOPS {
        return Err(ProtocolError::InvalidInput(format!(
            "max_hops must be in 1..={MAX_CLOUD_A2A_HOPS}, got {max_hops}"
        )));
    }
    if hop == 0 || hop >= max_hops {
        return Err(ProtocolError::InvalidInput(format!(
            "hop limit exceeded: hop {hop} must satisfy 1 <= hop < max_hops ({max_hops})"
        )));
    }
    Ok(())
}

/// Seals and signs a [`CloudA2aEnvelope`] for transport over `/v1/spaces/{id}/a2a`.
#[allow(clippy::too_many_arguments)]
pub fn seal_cloud_a2a_envelope(
    space_id: &str,
    msg_id: &str,
    handoff_id: &str,
    sender_account: &str,
    sender_device_id: &str,
    recipient_device_id: &str,
    hop: u32,
    max_hops: u32,
    created_at: &str,
    payload: &CloudA2aPayload,
    recipient_x25519_pub: &[u8; 32],
    sender_ed25519_secret: &[u8; 32],
) -> Result<CloudA2aEnvelope> {
    check_a2a_id(space_id, "space_id")?;
    check_a2a_id(msg_id, "msg_id")?;
    if !handoff_id.is_empty() {
        check_a2a_id(handoff_id, "handoff_id")?;
    }
    if sender_account.trim().is_empty() || sender_account.len() > 128 {
        return Err(ProtocolError::InvalidInput("invalid sender_account".into()));
    }
    check_a2a_id(sender_device_id, "sender_device_id")?;
    check_a2a_id(recipient_device_id, "recipient_device_id")?;
    validate_hop_bounds(hop, max_hops)?;
    if payload.body.is_empty() || payload.body.len() > MAX_CLOUD_A2A_BODY_BYTES {
        return Err(ProtocolError::InvalidInput(format!(
            "Cloud A2A body must be 1..={MAX_CLOUD_A2A_BODY_BYTES} bytes"
        )));
    }

    let mut eph_secret = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *eph_secret).map_err(|e| ProtocolError::Rng(e.to_string()))?;
    let eph_pub = x25519(*eph_secret, X25519_BASEPOINT_BYTES);
    let shared = Zeroizing::new(x25519(*eph_secret, *recipient_x25519_pub));
    if shared.iter().all(|&b| b == 0) {
        return Err(ProtocolError::Aead(
            "degenerate X25519 shared secret for Cloud A2A recipient".into(),
        ));
    }
    let aead_key = derive_aead_key(&shared, &eph_pub, recipient_x25519_pub)?;

    let mut nonce_bytes = [0u8; 12];
    getrandom::fill(&mut nonce_bytes).map_err(|e| ProtocolError::Rng(e.to_string()))?;

    let aad = build_envelope_aad(
        space_id,
        msg_id,
        handoff_id,
        sender_account,
        sender_device_id,
        recipient_device_id,
        hop,
        max_hops,
        created_at,
    )?;
    let mut ct = serde_json::to_vec(payload)
        .map_err(|e| ProtocolError::Json(format!("Cloud A2A payload serialize: {e}")))?;
    let cipher = ChaCha20Poly1305::new((&*aead_key).into());
    let tag = cipher
        .encrypt_inout_detached((&nonce_bytes).into(), &aad, ct.as_mut_slice().into())
        .map_err(|_| ProtocolError::Aead("Cloud A2A AEAD encryption failed".into()))?;
    ct.extend_from_slice(&tag);

    let ciphertext_b64 = STANDARD.encode(&ct);
    if ciphertext_b64.len() > MAX_CLOUD_A2A_CIPHERTEXT_B64 {
        return Err(ProtocolError::InvalidInput(
            "Cloud A2A ciphertext exceeds wire cap".into(),
        ));
    }

    let mut env = CloudA2aEnvelope {
        v: CLOUD_A2A_VERSION,
        space_id: space_id.to_string(),
        msg_id: msg_id.to_string(),
        handoff_id: handoff_id.to_string(),
        sender_account: sender_account.to_string(),
        sender_device_id: sender_device_id.to_string(),
        recipient_device_id: recipient_device_id.to_string(),
        hop,
        max_hops,
        created_at: created_at.to_string(),
        ephemeral_x25519_pub_b64: STANDARD.encode(eph_pub),
        nonce_b64: STANDARD.encode(nonce_bytes),
        ciphertext_b64,
        signature_b64: String::new(),
    };

    let digest = cloud_a2a_envelope_sig_digest(&env)?;
    let signing_key = SigningKey::from_bytes(sender_ed25519_secret);
    let sig = signing_key.sign(&digest);
    env.signature_b64 = STANDARD.encode(sig.to_bytes());
    Ok(env)
}

/// Verifies signature, hop bounds, and decrypts a [`CloudA2aEnvelope`].
pub fn open_cloud_a2a_envelope(
    env: &CloudA2aEnvelope,
    expected_recipient_device_id: &str,
    recipient_x25519_secret: &[u8; 32],
    sender_ed25519_pub: &[u8; 32],
) -> Result<CloudA2aPayload> {
    if env.v != CLOUD_A2A_VERSION {
        return Err(ProtocolError::InvalidInput(format!(
            "unsupported Cloud A2A version {}",
            env.v
        )));
    }
    check_a2a_id(&env.space_id, "space_id")?;
    check_a2a_id(&env.msg_id, "msg_id")?;
    if !env.handoff_id.is_empty() {
        check_a2a_id(&env.handoff_id, "handoff_id")?;
    }
    check_a2a_id(&env.sender_device_id, "sender_device_id")?;
    check_a2a_id(&env.recipient_device_id, "recipient_device_id")?;
    if env.recipient_device_id != expected_recipient_device_id {
        return Err(ProtocolError::InvalidInput(
            "Cloud A2A envelope recipient_device_id mismatch".into(),
        ));
    }
    validate_hop_bounds(env.hop, env.max_hops)?;
    if env.ciphertext_b64.len() > MAX_CLOUD_A2A_CIPHERTEXT_B64 {
        return Err(ProtocolError::InvalidInput(
            "Cloud A2A ciphertext exceeds wire cap".into(),
        ));
    }

    let sig_bytes = STANDARD
        .decode(env.signature_b64.trim())
        .map_err(|_| ProtocolError::BadSignature("invalid Cloud A2A signature base64".into()))?;
    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| ProtocolError::BadSignature("Cloud A2A signature must be 64 bytes".into()))?;
    let signature = Signature::from_bytes(&sig_arr);
    let verifying_key = VerifyingKey::from_bytes(sender_ed25519_pub)
        .map_err(|_| ProtocolError::BadSignature("invalid sender Ed25519 key".into()))?;
    let digest = cloud_a2a_envelope_sig_digest(env)?;
    verifying_key
        .verify_strict(&digest, &signature)
        .map_err(|_| {
            ProtocolError::BadSignature("Cloud A2A signature verification failed".into())
        })?;

    let eph_bytes = STANDARD
        .decode(env.ephemeral_x25519_pub_b64.trim())
        .map_err(|_| ProtocolError::Aead("invalid ephemeral_x25519_pub_b64".into()))?;
    let eph_pub: [u8; 32] = eph_bytes
        .try_into()
        .map_err(|_| ProtocolError::Aead("ephemeral X25519 key must be 32 bytes".into()))?;
    let nonce_bytes = STANDARD
        .decode(env.nonce_b64.trim())
        .map_err(|_| ProtocolError::Aead("invalid nonce_b64".into()))?;
    let nonce_arr: [u8; 12] = nonce_bytes
        .try_into()
        .map_err(|_| ProtocolError::Aead("Cloud A2A nonce must be 12 bytes".into()))?;
    let mut ct = STANDARD
        .decode(env.ciphertext_b64.trim())
        .map_err(|_| ProtocolError::Aead("invalid ciphertext_b64".into()))?;
    if ct.len() < 16 {
        return Err(ProtocolError::Aead("Cloud A2A ciphertext truncated".into()));
    }

    let recip_pub = x25519(*recipient_x25519_secret, X25519_BASEPOINT_BYTES);
    let shared = Zeroizing::new(x25519(*recipient_x25519_secret, eph_pub));
    if shared.iter().all(|&b| b == 0) {
        return Err(ProtocolError::Aead(
            "degenerate X25519 shared secret for Cloud A2A envelope".into(),
        ));
    }
    let aead_key = derive_aead_key(&shared, &eph_pub, &recip_pub)?;
    let aad = build_envelope_aad(
        &env.space_id,
        &env.msg_id,
        &env.handoff_id,
        &env.sender_account,
        &env.sender_device_id,
        &env.recipient_device_id,
        env.hop,
        env.max_hops,
        &env.created_at,
    )?;

    let tag_start = ct.len() - 16;
    let tag_arr: [u8; 16] = ct[tag_start..]
        .try_into()
        .map_err(|_| ProtocolError::Aead("Cloud A2A tag length mismatch".into()))?;
    ct.truncate(tag_start);
    let cipher = ChaCha20Poly1305::new((&*aead_key).into());
    cipher
        .decrypt_inout_detached(
            (&nonce_arr).into(),
            &aad,
            ct.as_mut_slice().into(),
            (&tag_arr).into(),
        )
        .map_err(|_| ProtocolError::Aead("Cloud A2A AEAD decryption failed".into()))?;

    let payload: CloudA2aPayload = serde_json::from_slice(&ct)
        .map_err(|e| ProtocolError::Json(format!("Cloud A2A payload parse: {e}")))?;
    if payload.body.is_empty() || payload.body.len() > MAX_CLOUD_A2A_BODY_BYTES {
        return Err(ProtocolError::InvalidInput(format!(
            "Cloud A2A body must be 1..={MAX_CLOUD_A2A_BODY_BYTES} bytes"
        )));
    }
    Ok(payload)
}

/// Creates and signs a [`CloudA2aReceipt`] with the receiving device's Ed25519 key.
#[allow(clippy::too_many_arguments)]
pub fn sign_cloud_a2a_receipt(
    space_id: &str,
    msg_id: &str,
    handoff_id: &str,
    sender_device_id: &str,
    recipient_device_id: &str,
    accepted_at: &str,
    status: CloudA2aReceiptStatus,
    bus_seq: u64,
    recipient_ed25519_secret: &[u8; 32],
) -> Result<CloudA2aReceipt> {
    check_a2a_id(space_id, "space_id")?;
    check_a2a_id(msg_id, "msg_id")?;
    if !handoff_id.is_empty() {
        check_a2a_id(handoff_id, "handoff_id")?;
    }
    check_a2a_id(sender_device_id, "sender_device_id")?;
    check_a2a_id(recipient_device_id, "recipient_device_id")?;

    let mut receipt = CloudA2aReceipt {
        v: CLOUD_A2A_VERSION,
        space_id: space_id.to_string(),
        msg_id: msg_id.to_string(),
        handoff_id: handoff_id.to_string(),
        sender_device_id: sender_device_id.to_string(),
        recipient_device_id: recipient_device_id.to_string(),
        accepted_at: accepted_at.to_string(),
        status,
        bus_seq,
        signature_b64: String::new(),
    };
    let digest = cloud_a2a_receipt_sig_digest(&receipt)?;
    let signing_key = SigningKey::from_bytes(recipient_ed25519_secret);
    let sig = signing_key.sign(&digest);
    receipt.signature_b64 = STANDARD.encode(sig.to_bytes());
    Ok(receipt)
}

/// Strictly verifies a [`CloudA2aReceipt`]'s Ed25519 signature against the recipient's key.
pub fn verify_cloud_a2a_receipt(
    receipt: &CloudA2aReceipt,
    recipient_ed25519_pub: &[u8; 32],
) -> Result<()> {
    if receipt.v != CLOUD_A2A_VERSION {
        return Err(ProtocolError::InvalidInput(format!(
            "unsupported Cloud A2A receipt version {}",
            receipt.v
        )));
    }
    let sig_bytes = STANDARD
        .decode(receipt.signature_b64.trim())
        .map_err(|_| ProtocolError::BadSignature("invalid receipt signature base64".into()))?;
    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| ProtocolError::BadSignature("receipt signature must be 64 bytes".into()))?;
    let signature = Signature::from_bytes(&sig_arr);
    let verifying_key = VerifyingKey::from_bytes(recipient_ed25519_pub)
        .map_err(|_| ProtocolError::BadSignature("invalid recipient Ed25519 key".into()))?;
    let digest = cloud_a2a_receipt_sig_digest(receipt)?;
    verifying_key
        .verify_strict(&digest, &signature)
        .map_err(|_| {
            ProtocolError::BadSignature("Cloud A2A receipt signature verification failed".into())
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{ed25519_public_from_secret, x25519_public_from_secret};

    fn sample_payload() -> CloudA2aPayload {
        CloudA2aPayload {
            from_peer: "claude-host-a".into(),
            to_peer: "codex-host-b".into(),
            provider: "claude".into(),
            kind: "handoff".into(),
            body: "Contract updated for auth::verify_token; please update callers.".into(),
            branch: "feat/auth-v2".into(),
            thread_key: "handoff-ho_42".into(),
            in_reply_to: None,
            repo_hint: Some("acme/service".into()),
            handoff_id: "ho_42".into(),
        }
    }

    #[test]
    fn seal_open_and_signed_receipt_roundtrip() {
        let mut sender_ed = [0u8; 32];
        let mut recip_ed = [0u8; 32];
        let mut recip_x = [0u8; 32];
        getrandom::fill(&mut sender_ed).unwrap();
        getrandom::fill(&mut recip_ed).unwrap();
        getrandom::fill(&mut recip_x).unwrap();
        let sender_ed_pub = ed25519_public_from_secret(&sender_ed);
        let recip_ed_pub = ed25519_public_from_secret(&recip_ed);
        let recip_x_pub = x25519_public_from_secret(&recip_x);

        let payload = sample_payload();
        let env = seal_cloud_a2a_envelope(
            "sp_team",
            "msg_1",
            "ho_42",
            "gh:100",
            "dev_host_a",
            "dev_host_b",
            1,
            6,
            "2026-12-11T12:00:00Z",
            &payload,
            &recip_x_pub,
            &sender_ed,
        )
        .unwrap();

        // Zero-knowledge guarantee: cleartext body/branch/peer names never appear on outer wire JSON.
        let wire_json = serde_json::to_string(&env).unwrap();
        assert!(!wire_json.contains("verify_token"));
        assert!(!wire_json.contains("feat/auth-v2"));
        assert!(!wire_json.contains("claude-host-a"));

        let opened = open_cloud_a2a_envelope(&env, "dev_host_b", &recip_x, &sender_ed_pub).unwrap();
        assert_eq!(opened, payload);

        // Receipt round-trip.
        let receipt = sign_cloud_a2a_receipt(
            "sp_team",
            "msg_1",
            "ho_42",
            "dev_host_a",
            "dev_host_b",
            "2026-12-11T12:00:01Z",
            CloudA2aReceiptStatus::Delivered,
            19,
            &recip_ed,
        )
        .unwrap();
        verify_cloud_a2a_receipt(&receipt, &recip_ed_pub).unwrap();

        let mut tampered_receipt = receipt.clone();
        tampered_receipt.bus_seq = 99;
        assert!(verify_cloud_a2a_receipt(&tampered_receipt, &recip_ed_pub).is_err());
    }

    #[test]
    fn rejects_tampered_over_hop_and_oversized_envelopes() {
        let mut sender_ed = [0u8; 32];
        let mut recip_x = [0u8; 32];
        getrandom::fill(&mut sender_ed).unwrap();
        getrandom::fill(&mut recip_x).unwrap();
        let sender_ed_pub = ed25519_public_from_secret(&sender_ed);
        let recip_x_pub = x25519_public_from_secret(&recip_x);

        // Over-hop rejected on seal.
        assert!(seal_cloud_a2a_envelope(
            "sp_team",
            "msg_overhop",
            "",
            "gh:100",
            "dev_a",
            "dev_b",
            6,
            6,
            "2026-12-11T12:00:00Z",
            &sample_payload(),
            &recip_x_pub,
            &sender_ed,
        )
        .is_err());

        // Oversized body rejected on seal.
        let mut big = sample_payload();
        big.body = "x".repeat(MAX_CLOUD_A2A_BODY_BYTES + 1);
        assert!(seal_cloud_a2a_envelope(
            "sp_team",
            "msg_big",
            "",
            "gh:100",
            "dev_a",
            "dev_b",
            1,
            6,
            "2026-12-11T12:00:00Z",
            &big,
            &recip_x_pub,
            &sender_ed,
        )
        .is_err());

        // Valid envelope, then tamper hop and ciphertext.
        let env = seal_cloud_a2a_envelope(
            "sp_team",
            "msg_2",
            "ho_42",
            "gh:100",
            "dev_a",
            "dev_b",
            2,
            6,
            "2026-12-11T12:00:00Z",
            &sample_payload(),
            &recip_x_pub,
            &sender_ed,
        )
        .unwrap();

        let mut tampered_hop = env.clone();
        tampered_hop.hop = 1;
        assert!(open_cloud_a2a_envelope(&tampered_hop, "dev_b", &recip_x, &sender_ed_pub).is_err());

        let mut tampered_ct = env.clone();
        let mut raw = STANDARD.decode(&tampered_ct.ciphertext_b64).unwrap();
        raw[0] ^= 0xff;
        tampered_ct.ciphertext_b64 = STANDARD.encode(raw);
        assert!(open_cloud_a2a_envelope(&tampered_ct, "dev_b", &recip_x, &sender_ed_pub).is_err());

        // Wrong recipient rejected.
        assert!(open_cloud_a2a_envelope(&env, "dev_c", &recip_x, &sender_ed_pub).is_err());
    }
}
