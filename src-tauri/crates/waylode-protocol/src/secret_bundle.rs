//! Versioned Git-native encrypted `.env` secret bundle format and recipient manifest.
//!
//! Each `.waylode/secrets/<name>.enc` bundle encrypts a secret environment map with a
//! fresh random 32-byte file key (`ChaCha20-Poly1305`), wraps that file key once per
//! recipient using ephemeral X25519 + HKDF-SHA256 + `ChaCha20-Poly1305`, binds all
//! header fields and recipient slots into the payload AEAD associated data, and signs
//! the full envelope with the sender's Ed25519 device key.
//!
//! Zero plaintext secret names or values appear anywhere outside the authenticated
//! ciphertext. Modifying any header field, recipient slot, ciphertext byte, or
//! signature causes decryption to fail closed.

use crate::canonical::{hex_encode, validate_non_empty_id};
use crate::error::{ProtocolError, Result};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use chacha20poly1305::{AeadInOut, ChaCha20Poly1305, Key, KeyInit, Nonce};
use ed25519_dalek::{
    Signature as EdSignature, Signer as EdSigner, SigningKey as EdSigningKey,
    VerifyingKey as EdVerifyingKey,
};
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use x25519_dalek::{x25519, X25519_BASEPOINT_BYTES};
use zeroize::{Zeroize, Zeroizing};

/// Canonical format identifier embedded in every encrypted secret bundle.
pub const SECRET_BUNDLE_FORMAT: &str = "waylode-secret-bundle/v1";

/// Current schema version for `.waylode/secrets/<name>.enc` bundles.
pub const SECRET_BUNDLE_VERSION: u32 = 1;

/// Current schema version for `.waylode/recipients.json` manifests.
pub const RECIPIENTS_MANIFEST_VERSION: u32 = 1;

/// Maximum number of recipients allowed in a single bundle or manifest.
pub const MAX_RECIPIENTS: usize = 256;

/// Maximum plaintext JSON payload size (256 KiB) for a secret bundle.
pub const MAX_BUNDLE_PLAINTEXT_BYTES: usize = 256 * 1024;

/// Maximum length of a bundle name (`<name>` in `.waylode/secrets/<name>.enc`).
pub const MAX_BUNDLE_NAME_LEN: usize = 64;

const INFO_WRAP_KEY: &[u8] = b"waylode-secret-bundle/v1/wrap-key";
const DOMAIN_WRAP_AAD: &[u8] = b"waylode-secret-bundle/v1/wrap-aad\0";
const DOMAIN_PAYLOAD_AAD: &[u8] = b"waylode-secret-bundle/v1/payload-aad\0";
const DOMAIN_ENVELOPE_SIG: &[u8] = b"waylode-secret-bundle/v1/sig\0";

/// Computes the lowercase hex SHA-256 fingerprint of a 32-byte public key.
pub fn key_fingerprint(public_key: &[u8; 32]) -> String {
    hex_encode(&Sha256::digest(public_key))
}

/// Validates a secret bundle name (safe filename stem, no path separators).
pub fn validate_bundle_name(name: &str) -> Result<&str> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_BUNDLE_NAME_LEN {
        return Err(ProtocolError::InvalidInput(format!(
            "bundle_name must be 1..={MAX_BUNDLE_NAME_LEN} bytes"
        )));
    }
    if trimmed == "." || trimmed == ".." || trimmed.contains("..") {
        return Err(ProtocolError::InvalidInput(
            "bundle_name must not contain path traversal segments".to_string(),
        ));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(ProtocolError::InvalidInput(
            "bundle_name may contain only ASCII letters, digits, '-', '_', and '.'".to_string(),
        ));
    }
    Ok(trimmed)
}

/// A single recipient entry stored in `.waylode/recipients.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipientEntry {
    /// Unique recipient / device identifier (e.g. `"alice-mbp"`).
    pub id: String,
    /// Optional human-readable label (e.g. `"Alice MacBook Pro"`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// Standard base64-encoded 32-byte X25519 public key for bundle key wrapping.
    pub x25519_pub_b64: String,
    /// Standard base64-encoded 32-byte Ed25519 verifying key for envelope signatures.
    pub ed25519_pub_b64: String,
    /// Lowercase SHA-256 hex fingerprint of `x25519_pub_b64`.
    pub x25519_fingerprint: String,
    /// Lowercase SHA-256 hex fingerprint of `ed25519_pub_b64`.
    pub ed25519_fingerprint: String,
    /// Unix timestamp (seconds) when the recipient was added.
    pub added_at: i64,
}

impl RecipientEntry {
    /// Builds a validated [`RecipientEntry`] from raw 32-byte public keys.
    pub fn from_keys(
        id: impl Into<String>,
        label: impl Into<String>,
        x25519_pub: &[u8; 32],
        ed25519_pub: &[u8; 32],
        added_at: i64,
    ) -> Result<Self> {
        let id = id.into();
        validate_non_empty_id(&id, "recipient_id", 64)?;
        // Validate that ed25519_pub is a valid curve point.
        EdVerifyingKey::from_bytes(ed25519_pub).map_err(|_| {
            ProtocolError::InvalidInput("invalid Ed25519 verifying key".to_string())
        })?;
        if x25519_pub.iter().all(|&b| b == 0) {
            return Err(ProtocolError::InvalidInput(
                "X25519 public key cannot be all zeros".to_string(),
            ));
        }
        Ok(Self {
            id,
            label: label.into(),
            x25519_pub_b64: STANDARD.encode(x25519_pub),
            ed25519_pub_b64: STANDARD.encode(ed25519_pub),
            x25519_fingerprint: key_fingerprint(x25519_pub),
            ed25519_fingerprint: key_fingerprint(ed25519_pub),
            added_at,
        })
    }

    /// Decodes and validates the recipient's 32-byte X25519 public key and fingerprint.
    pub fn x25519_pub(&self) -> Result<[u8; 32]> {
        let key = decode_b64_32(&self.x25519_pub_b64, "recipient x25519_pub_b64")?;
        if key.iter().all(|&b| b == 0) {
            return Err(ProtocolError::InvalidInput(
                "recipient X25519 public key cannot be all zeros".to_string(),
            ));
        }
        let expected = key_fingerprint(&key);
        if self.x25519_fingerprint != expected {
            return Err(ProtocolError::BindingMismatch(format!(
                "recipient '{}' x25519_fingerprint does not match x25519_pub_b64",
                self.id
            )));
        }
        Ok(key)
    }

    /// Decodes and validates the recipient's 32-byte Ed25519 verifying key and fingerprint.
    pub fn ed25519_pub(&self) -> Result<[u8; 32]> {
        let key = decode_b64_32(&self.ed25519_pub_b64, "recipient ed25519_pub_b64")?;
        EdVerifyingKey::from_bytes(&key).map_err(|_| {
            ProtocolError::InvalidInput("invalid Ed25519 verifying key".to_string())
        })?;
        let expected = key_fingerprint(&key);
        if self.ed25519_fingerprint != expected {
            return Err(ProtocolError::BindingMismatch(format!(
                "recipient '{}' ed25519_fingerprint does not match ed25519_pub_b64",
                self.id
            )));
        }
        Ok(key)
    }

    /// Validates all fields and key fingerprints of this entry.
    pub fn validate(&self) -> Result<()> {
        validate_non_empty_id(&self.id, "recipient_id", 64)?;
        let _ = self.x25519_pub()?;
        let _ = self.ed25519_pub()?;
        Ok(())
    }
}

/// Version-controlled `.waylode/recipients.json` manifest listing trusted team devices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipientsManifest {
    /// Schema version (currently [`RECIPIENTS_MANIFEST_VERSION`]).
    pub version: u32,
    /// Recipients authorized to decrypt bundles in this repository.
    pub recipients: Vec<RecipientEntry>,
}

impl Default for RecipientsManifest {
    fn default() -> Self {
        Self {
            version: RECIPIENTS_MANIFEST_VERSION,
            recipients: Vec::new(),
        }
    }
}

impl RecipientsManifest {
    /// Validates manifest schema version, recipient count, uniqueness, and key fingerprints.
    pub fn validate(&self) -> Result<()> {
        if self.version != RECIPIENTS_MANIFEST_VERSION {
            return Err(ProtocolError::Malformed(format!(
                "unsupported recipients manifest version {} (expected {RECIPIENTS_MANIFEST_VERSION})",
                self.version
            )));
        }
        if self.recipients.len() > MAX_RECIPIENTS {
            return Err(ProtocolError::TooLarge(format!(
                "recipients manifest exceeds {MAX_RECIPIENTS} recipients"
            )));
        }
        let mut seen = HashSet::with_capacity(self.recipients.len());
        for entry in &self.recipients {
            entry.validate()?;
            if !seen.insert(entry.id.as_str()) {
                return Err(ProtocolError::InvalidInput(format!(
                    "duplicate recipient id '{}'",
                    entry.id
                )));
            }
        }
        Ok(())
    }

    /// Looks up a recipient entry by `id`.
    pub fn find(&self, recipient_id: &str) -> Option<&RecipientEntry> {
        self.recipients.iter().find(|r| r.id == recipient_id)
    }

    /// Inserts or updates a recipient entry (keeping the list deterministically sorted by `id`).
    pub fn upsert(&mut self, entry: RecipientEntry) -> Result<()> {
        entry.validate()?;
        if let Some(existing) = self.recipients.iter_mut().find(|r| r.id == entry.id) {
            *existing = entry;
        } else {
            if self.recipients.len() >= MAX_RECIPIENTS {
                return Err(ProtocolError::TooLarge(format!(
                    "recipients manifest exceeds {MAX_RECIPIENTS} recipients"
                )));
            }
            self.recipients.push(entry);
        }
        self.recipients.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(())
    }

    /// Removes a recipient by `id`, returning `true` if one was removed.
    pub fn remove(&mut self, recipient_id: &str) -> bool {
        let before = self.recipients.len();
        self.recipients.retain(|r| r.id != recipient_id);
        self.recipients.len() != before
    }
}

/// Per-recipient wrapped file key slot inside [`EncryptedSecretBundle`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipientSlot {
    /// Target recipient identifier.
    pub recipient_id: String,
    /// SHA-256 hex fingerprint of the recipient's X25519 public key.
    pub recipient_x25519_fingerprint: String,
    /// Standard base64-encoded 32-byte ephemeral X25519 public key.
    pub ephemeral_x25519_pub_b64: String,
    /// Standard base64-encoded 12-byte ChaCha20-Poly1305 wrap nonce.
    pub wrap_nonce_b64: String,
    /// Standard base64-encoded 48-byte wrapped file key (32-byte key + 16-byte Poly1305 tag).
    pub wrapped_file_key_b64: String,
}

/// Versioned encrypted secret bundle stored at `.waylode/secrets/<name>.enc`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptedSecretBundle {
    /// Bundle format schema version (currently [`SECRET_BUNDLE_VERSION`]).
    pub version: u32,
    /// Canonical format identifier ([`SECRET_BUNDLE_FORMAT`]).
    pub format: String,
    /// Safe bundle name (matches `<name>` in `.waylode/secrets/<name>.enc`).
    pub bundle_name: String,
    /// Unix timestamp (seconds) when the bundle was sealed.
    pub created_at: i64,
    /// Device identifier of the sender who signed this bundle.
    pub sender_device_id: String,
    /// Standard base64-encoded 32-byte Ed25519 verifying key of the sender.
    pub sender_ed25519_pub_b64: String,
    /// Standard base64-encoded 12-byte ChaCha20-Poly1305 payload nonce.
    pub payload_nonce_b64: String,
    /// Per-recipient wrapped file keys, sorted by `recipient_id`.
    pub recipients: Vec<RecipientSlot>,
    /// Standard base64-encoded ChaCha20-Poly1305 ciphertext of the encrypted `.env` map.
    pub ciphertext_b64: String,
    /// Standard base64-encoded 64-byte Ed25519 signature over the canonical envelope.
    pub sig_ed25519_b64: String,
}

/// Seals a map of environment variables into a signed, per-recipient encrypted bundle.
///
/// Generates a fresh random 32-byte file key, wraps it once per recipient using
/// ephemeral X25519 + HKDF-SHA256 + `ChaCha20-Poly1305`, encrypts the serialized
/// payload with header+recipients AAD, and signs the entire envelope with Ed25519.
pub fn seal_secret_bundle(
    bundle_name: &str,
    created_at: i64,
    sender_device_id: &str,
    sender_ed25519_seed: &[u8; 32],
    recipients: &[RecipientEntry],
    env_vars: &BTreeMap<String, String>,
) -> Result<EncryptedSecretBundle> {
    let bundle_name = validate_bundle_name(bundle_name)?;
    validate_non_empty_id(sender_device_id, "sender_device_id", 64)?;
    if recipients.is_empty() {
        return Err(ProtocolError::InvalidInput(
            "secret bundle must have at least one recipient".to_string(),
        ));
    }
    if recipients.len() > MAX_RECIPIENTS {
        return Err(ProtocolError::TooLarge(format!(
            "secret bundle exceeds {MAX_RECIPIENTS} recipients"
        )));
    }

    let mut plaintext = Zeroizing::new(
        serde_json::to_vec(env_vars)
            .map_err(|e| ProtocolError::Json(format!("serialize secret bundle payload: {e}")))?,
    );
    if plaintext.len() > MAX_BUNDLE_PLAINTEXT_BYTES {
        return Err(ProtocolError::TooLarge(format!(
            "secret bundle plaintext exceeds {MAX_BUNDLE_PLAINTEXT_BYTES} bytes"
        )));
    }

    let sender_signing = EdSigningKey::from_bytes(sender_ed25519_seed);
    let sender_pub = sender_signing.verifying_key().to_bytes();
    let sender_ed25519_pub_b64 = STANDARD.encode(sender_pub);

    let file_key = random_32()?;
    let payload_nonce = random_12()?;

    let mut sorted_recipients: Vec<&RecipientEntry> = recipients.iter().collect();
    sorted_recipients.sort_by(|a, b| a.id.cmp(&b.id));
    let mut seen_ids = HashSet::with_capacity(sorted_recipients.len());
    let mut slots = Vec::with_capacity(sorted_recipients.len());

    for recipient in sorted_recipients {
        recipient.validate()?;
        if !seen_ids.insert(recipient.id.as_str()) {
            return Err(ProtocolError::InvalidInput(format!(
                "duplicate recipient id '{}'",
                recipient.id
            )));
        }
        let recipient_x25519_pub = recipient.x25519_pub()?;
        let slot = wrap_file_key_for_recipient(
            bundle_name,
            &recipient.id,
            &recipient_x25519_pub,
            &file_key,
        )?;
        slots.push(slot);
    }

    let payload_nonce_b64 = STANDARD.encode(payload_nonce);
    let payload_aad = compute_payload_aad(
        SECRET_BUNDLE_VERSION,
        SECRET_BUNDLE_FORMAT,
        bundle_name,
        created_at,
        sender_device_id,
        &sender_ed25519_pub_b64,
        &payload_nonce_b64,
        &slots,
    );

    let cipher = ChaCha20Poly1305::new(&Key::from(*file_key));
    let mut ciphertext = Vec::with_capacity(plaintext.len() + 16);
    ciphertext.extend_from_slice(&plaintext);
    plaintext.zeroize();
    cipher
        .encrypt_in_place(&Nonce::from(payload_nonce), &payload_aad, &mut ciphertext)
        .map_err(|_| ProtocolError::Aead("secret bundle payload encryption failed".to_string()))?;
    let ciphertext_b64 = STANDARD.encode(&ciphertext);

    let mut bundle = EncryptedSecretBundle {
        version: SECRET_BUNDLE_VERSION,
        format: SECRET_BUNDLE_FORMAT.to_string(),
        bundle_name: bundle_name.to_string(),
        created_at,
        sender_device_id: sender_device_id.to_string(),
        sender_ed25519_pub_b64,
        payload_nonce_b64,
        recipients: slots,
        ciphertext_b64,
        sig_ed25519_b64: String::new(),
    };

    let sig_input = envelope_signing_bytes(&bundle);
    let sig = sender_signing.sign(&sig_input);
    bundle.sig_ed25519_b64 = STANDARD.encode(sig.to_bytes());
    Ok(bundle)
}

/// Verifies the sender's Ed25519 signature, unwraps the file key with the local
/// recipient's X25519 private key, and decrypts the secret environment map.
///
/// The caller MUST supply `trusted_sender_ed25519_pub` from a locally verified
/// `.waylode/recipients.json` trust entry; the embedded sender key is checked for
/// exact equality before signature verification.
pub fn open_secret_bundle(
    bundle: &EncryptedSecretBundle,
    recipient_id: &str,
    recipient_x25519_secret: &[u8; 32],
    trusted_sender_ed25519_pub: &[u8; 32],
) -> Result<BTreeMap<String, Zeroizing<String>>> {
    if bundle.version != SECRET_BUNDLE_VERSION {
        return Err(ProtocolError::Malformed(format!(
            "unsupported secret bundle version {} (expected {SECRET_BUNDLE_VERSION})",
            bundle.version
        )));
    }
    if bundle.format != SECRET_BUNDLE_FORMAT {
        return Err(ProtocolError::Malformed(format!(
            "unexpected secret bundle format '{}'",
            bundle.format
        )));
    }
    let _ = validate_bundle_name(&bundle.bundle_name)?;
    validate_non_empty_id(&bundle.sender_device_id, "sender_device_id", 64)?;
    validate_non_empty_id(recipient_id, "recipient_id", 64)?;
    if bundle.recipients.is_empty() || bundle.recipients.len() > MAX_RECIPIENTS {
        return Err(ProtocolError::Malformed(
            "secret bundle recipients list is empty or exceeds limit".to_string(),
        ));
    }

    // Bind embedded sender key to the caller's locally verified sender key.
    let embedded_sender_pub = decode_b64_32(&bundle.sender_ed25519_pub_b64, "sender_ed25519_pub")?;
    if embedded_sender_pub != *trusted_sender_ed25519_pub {
        return Err(ProtocolError::BindingMismatch(
            "bundle sender_ed25519_pub does not match trusted sender verifying key".to_string(),
        ));
    }

    // Verify Ed25519 signature over every header field, recipient slot, and ciphertext.
    let sig_raw = STANDARD
        .decode(bundle.sig_ed25519_b64.trim())
        .map_err(|_| ProtocolError::Malformed("bundle signature base64".to_string()))?;
    let sig_bytes: [u8; 64] = sig_raw
        .try_into()
        .map_err(|_| ProtocolError::Malformed("bundle signature length".to_string()))?;
    let sender_vk = EdVerifyingKey::from_bytes(trusted_sender_ed25519_pub)
        .map_err(|_| ProtocolError::InvalidInput("invalid sender Ed25519 key".to_string()))?;
    let sig_input = envelope_signing_bytes(bundle);
    sender_vk
        .verify_strict(&sig_input, &EdSignature::from_bytes(&sig_bytes))
        .map_err(|_| ProtocolError::BadSignature("secret bundle envelope".to_string()))?;

    // Locate this device's recipient slot and verify X25519 key fingerprint.
    let recipient_pub = x25519(*recipient_x25519_secret, X25519_BASEPOINT_BYTES);
    let my_fingerprint = key_fingerprint(&recipient_pub);
    let slot = bundle
        .recipients
        .iter()
        .find(|s| {
            s.recipient_id == recipient_id && s.recipient_x25519_fingerprint == my_fingerprint
        })
        .ok_or_else(|| {
            ProtocolError::Aead(format!(
                "no matching recipient slot for '{recipient_id}' in bundle '{}'",
                bundle.bundle_name
            ))
        })?;

    let file_key = unwrap_file_key_for_recipient(
        &bundle.bundle_name,
        slot,
        recipient_x25519_secret,
        &recipient_pub,
    )?;

    let payload_nonce = decode_b64_12(&bundle.payload_nonce_b64, "payload_nonce_b64")?;
    let ciphertext = STANDARD
        .decode(bundle.ciphertext_b64.trim())
        .map_err(|_| ProtocolError::Malformed("bundle ciphertext base64".to_string()))?;
    if ciphertext.len() < 16 || ciphertext.len() > MAX_BUNDLE_PLAINTEXT_BYTES + 16 {
        return Err(ProtocolError::Malformed(
            "bundle ciphertext length out of bounds".to_string(),
        ));
    }

    let payload_aad = compute_payload_aad(
        bundle.version,
        &bundle.format,
        &bundle.bundle_name,
        bundle.created_at,
        &bundle.sender_device_id,
        &bundle.sender_ed25519_pub_b64,
        &bundle.payload_nonce_b64,
        &bundle.recipients,
    );

    let mut plaintext = Zeroizing::new(ciphertext);
    let cipher = ChaCha20Poly1305::new(&Key::from(*file_key));
    cipher
        .decrypt_in_place(&Nonce::from(payload_nonce), &payload_aad, &mut *plaintext)
        .map_err(|_| ProtocolError::Aead("secret bundle payload decryption failed".to_string()))?;

    let raw_map: BTreeMap<String, String> = serde_json::from_slice(&plaintext)
        .map_err(|e| ProtocolError::Json(format!("parse decrypted secret bundle payload: {e}")))?;
    let mut out = BTreeMap::new();
    for (k, v) in raw_map {
        out.insert(k, Zeroizing::new(v));
    }
    Ok(out)
}

/// Re-keys an existing [`EncryptedSecretBundle`] with a brand-new random 32-byte
/// file key for `new_recipients`, after authenticating and decrypting with the
/// caller's current device key.
#[allow(clippy::too_many_arguments)]
pub fn rekey_secret_bundle(
    existing: &EncryptedSecretBundle,
    current_recipient_id: &str,
    current_recipient_x25519_secret: &[u8; 32],
    trusted_existing_sender_ed25519_pub: &[u8; 32],
    new_created_at: i64,
    new_sender_device_id: &str,
    new_sender_ed25519_seed: &[u8; 32],
    new_recipients: &[RecipientEntry],
) -> Result<EncryptedSecretBundle> {
    let decrypted = open_secret_bundle(
        existing,
        current_recipient_id,
        current_recipient_x25519_secret,
        trusted_existing_sender_ed25519_pub,
    )?;
    let mut plain_map = BTreeMap::new();
    for (k, v) in &decrypted {
        plain_map.insert(k.clone(), (**v).clone());
    }
    let result = seal_secret_bundle(
        &existing.bundle_name,
        new_created_at,
        new_sender_device_id,
        new_sender_ed25519_seed,
        new_recipients,
        &plain_map,
    );
    for mut v in plain_map.into_values() {
        v.zeroize();
    }
    result
}

fn wrap_file_key_for_recipient(
    bundle_name: &str,
    recipient_id: &str,
    recipient_x25519_pub: &[u8; 32],
    file_key: &[u8; 32],
) -> Result<RecipientSlot> {
    let eph_secret = random_32()?;
    let eph_pub = x25519(*eph_secret, X25519_BASEPOINT_BYTES);
    let shared = Zeroizing::new(x25519(*eph_secret, *recipient_x25519_pub));
    if shared.iter().all(|&b| b == 0) {
        return Err(ProtocolError::Aead(
            "degenerate X25519 shared secret".to_string(),
        ));
    }
    let wrap_key = derive_wrap_key(&shared, &eph_pub, recipient_x25519_pub)?;
    let wrap_nonce = random_12()?;
    let wrap_aad = compute_wrap_aad(
        SECRET_BUNDLE_VERSION,
        bundle_name,
        recipient_id,
        &eph_pub,
        recipient_x25519_pub,
    );
    let cipher = ChaCha20Poly1305::new(&Key::from(*wrap_key));
    let mut wrapped = Vec::with_capacity(32 + 16);
    wrapped.extend_from_slice(file_key);
    cipher
        .encrypt_in_place(&Nonce::from(wrap_nonce), &wrap_aad, &mut wrapped)
        .map_err(|_| ProtocolError::Aead("file key wrap failed".to_string()))?;

    Ok(RecipientSlot {
        recipient_id: recipient_id.to_string(),
        recipient_x25519_fingerprint: key_fingerprint(recipient_x25519_pub),
        ephemeral_x25519_pub_b64: STANDARD.encode(eph_pub),
        wrap_nonce_b64: STANDARD.encode(wrap_nonce),
        wrapped_file_key_b64: STANDARD.encode(&wrapped),
    })
}

fn unwrap_file_key_for_recipient(
    bundle_name: &str,
    slot: &RecipientSlot,
    recipient_x25519_secret: &[u8; 32],
    recipient_x25519_pub: &[u8; 32],
) -> Result<Zeroizing<[u8; 32]>> {
    let eph_pub = decode_b64_32(&slot.ephemeral_x25519_pub_b64, "ephemeral_x25519_pub_b64")?;
    let wrap_nonce = decode_b64_12(&slot.wrap_nonce_b64, "wrap_nonce_b64")?;
    let wrapped = STANDARD
        .decode(slot.wrapped_file_key_b64.trim())
        .map_err(|_| ProtocolError::Malformed("wrapped_file_key_b64".to_string()))?;
    if wrapped.len() != 32 + 16 {
        return Err(ProtocolError::Malformed(
            "wrapped_file_key length must be 48 bytes".to_string(),
        ));
    }

    let shared = Zeroizing::new(x25519(*recipient_x25519_secret, eph_pub));
    if shared.iter().all(|&b| b == 0) {
        return Err(ProtocolError::Aead(
            "degenerate X25519 shared secret".to_string(),
        ));
    }
    let wrap_key = derive_wrap_key(&shared, &eph_pub, recipient_x25519_pub)?;
    let wrap_aad = compute_wrap_aad(
        SECRET_BUNDLE_VERSION,
        bundle_name,
        &slot.recipient_id,
        &eph_pub,
        recipient_x25519_pub,
    );
    let mut unwrapped = Zeroizing::new(wrapped);
    let cipher = ChaCha20Poly1305::new(&Key::from(*wrap_key));
    cipher
        .decrypt_in_place(&Nonce::from(wrap_nonce), &wrap_aad, &mut *unwrapped)
        .map_err(|_| ProtocolError::Aead("file key unwrap failed".to_string()))?;
    if unwrapped.len() != 32 {
        return Err(ProtocolError::Malformed(
            "unwrapped file key length must be 32 bytes".to_string(),
        ));
    }
    let mut key = Zeroizing::new([0u8; 32]);
    key.copy_from_slice(&unwrapped);
    Ok(key)
}

fn derive_wrap_key(
    shared: &[u8; 32],
    eph_pub: &[u8; 32],
    recipient_pub: &[u8; 32],
) -> Result<Zeroizing<[u8; 32]>> {
    let mut salt = [0u8; 64];
    salt[..32].copy_from_slice(eph_pub);
    salt[32..].copy_from_slice(recipient_pub);
    let hk = Hkdf::<Sha256>::new(Some(&salt), shared);
    let mut okm = Zeroizing::new([0u8; 32]);
    hk.expand(INFO_WRAP_KEY, &mut okm[..])
        .map_err(|_| ProtocolError::InvalidInput("hkdf expand length".to_string()))?;
    Ok(okm)
}

fn compute_wrap_aad(
    version: u32,
    bundle_name: &str,
    recipient_id: &str,
    eph_pub: &[u8; 32],
    recipient_pub: &[u8; 32],
) -> Vec<u8> {
    let mut aad = Vec::with_capacity(
        DOMAIN_WRAP_AAD.len() + 4 + 4 + bundle_name.len() + 4 + recipient_id.len() + 64,
    );
    aad.extend_from_slice(DOMAIN_WRAP_AAD);
    aad.extend_from_slice(&version.to_be_bytes());
    push_len_prefixed(&mut aad, bundle_name.as_bytes());
    push_len_prefixed(&mut aad, recipient_id.as_bytes());
    aad.extend_from_slice(eph_pub);
    aad.extend_from_slice(recipient_pub);
    aad
}

#[allow(clippy::too_many_arguments)]
fn compute_payload_aad(
    version: u32,
    format: &str,
    bundle_name: &str,
    created_at: i64,
    sender_device_id: &str,
    sender_ed25519_pub_b64: &str,
    payload_nonce_b64: &str,
    recipients: &[RecipientSlot],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(DOMAIN_PAYLOAD_AAD);
    hasher.update(version.to_be_bytes());
    hash_len_prefixed(&mut hasher, format.as_bytes());
    hash_len_prefixed(&mut hasher, bundle_name.as_bytes());
    hasher.update(created_at.to_be_bytes());
    hash_len_prefixed(&mut hasher, sender_device_id.as_bytes());
    hash_len_prefixed(&mut hasher, sender_ed25519_pub_b64.as_bytes());
    hash_len_prefixed(&mut hasher, payload_nonce_b64.as_bytes());
    hasher.update((recipients.len() as u32).to_be_bytes());
    for slot in recipients {
        hash_len_prefixed(&mut hasher, slot.recipient_id.as_bytes());
        hash_len_prefixed(&mut hasher, slot.recipient_x25519_fingerprint.as_bytes());
        hash_len_prefixed(&mut hasher, slot.ephemeral_x25519_pub_b64.as_bytes());
        hash_len_prefixed(&mut hasher, slot.wrap_nonce_b64.as_bytes());
        hash_len_prefixed(&mut hasher, slot.wrapped_file_key_b64.as_bytes());
    }
    hasher.finalize().into()
}

fn envelope_signing_bytes(bundle: &EncryptedSecretBundle) -> Vec<u8> {
    let payload_aad = compute_payload_aad(
        bundle.version,
        &bundle.format,
        &bundle.bundle_name,
        bundle.created_at,
        &bundle.sender_device_id,
        &bundle.sender_ed25519_pub_b64,
        &bundle.payload_nonce_b64,
        &bundle.recipients,
    );
    let mut hasher = Sha256::new();
    hasher.update(DOMAIN_ENVELOPE_SIG);
    hasher.update(payload_aad);
    hash_len_prefixed(&mut hasher, bundle.ciphertext_b64.as_bytes());
    let digest: [u8; 32] = hasher.finalize().into();

    let mut out = Vec::with_capacity(DOMAIN_ENVELOPE_SIG.len() + 32);
    out.extend_from_slice(DOMAIN_ENVELOPE_SIG);
    out.extend_from_slice(&digest);
    out
}

fn push_len_prefixed(buf: &mut Vec<u8>, bytes: &[u8]) {
    buf.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    buf.extend_from_slice(bytes);
}

fn hash_len_prefixed(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u32).to_be_bytes());
    hasher.update(bytes);
}

fn random_32() -> Result<Zeroizing<[u8; 32]>> {
    let mut out = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut out[..]).map_err(|e| ProtocolError::Rng(e.to_string()))?;
    Ok(out)
}

fn random_12() -> Result<[u8; 12]> {
    let mut out = [0u8; 12];
    getrandom::fill(&mut out).map_err(|e| ProtocolError::Rng(e.to_string()))?;
    Ok(out)
}

fn decode_b64_32(raw: &str, field: &str) -> Result<[u8; 32]> {
    let decoded = STANDARD
        .decode(raw.trim())
        .map_err(|_| ProtocolError::Malformed(format!("{field} base64")))?;
    decoded
        .try_into()
        .map_err(|_| ProtocolError::Malformed(format!("{field} must be 32 bytes")))
}

fn decode_b64_12(raw: &str, field: &str) -> Result<[u8; 12]> {
    let decoded = STANDARD
        .decode(raw.trim())
        .map_err(|_| ProtocolError::Malformed(format!("{field} base64")))?;
    decoded
        .try_into()
        .map_err(|_| ProtocolError::Malformed(format!("{field} must be 12 bytes")))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDevice {
        id: String,
        x25519_secret: [u8; 32],
        x25519_pub: [u8; 32],
        ed25519_seed: [u8; 32],
        ed25519_pub: [u8; 32],
    }

    impl TestDevice {
        fn new(id: &str, seed_byte: u8) -> Self {
            let x25519_secret = [seed_byte; 32];
            let x25519_pub = x25519(x25519_secret, X25519_BASEPOINT_BYTES);
            let ed25519_seed = [seed_byte.wrapping_add(100); 32];
            let ed25519_pub = EdSigningKey::from_bytes(&ed25519_seed)
                .verifying_key()
                .to_bytes();
            Self {
                id: id.to_string(),
                x25519_secret,
                x25519_pub,
                ed25519_seed,
                ed25519_pub,
            }
        }

        fn entry(&self) -> RecipientEntry {
            RecipientEntry::from_keys(
                &self.id,
                format!("Device {}", self.id),
                &self.x25519_pub,
                &self.ed25519_pub,
                1_700_000_000,
            )
            .unwrap()
        }
    }

    fn flip_b64_byte(encoded: &str) -> String {
        let mut bytes = STANDARD.decode(encoded).unwrap();
        bytes[0] ^= 0x01;
        STANDARD.encode(bytes)
    }

    #[test]
    fn seal_open_roundtrip_contains_zero_plaintext_and_supports_multiple_recipients() {
        let alice = TestDevice::new("alice-mac", 1);
        let bob = TestDevice::new("bob-linux", 2);
        let carol = TestDevice::new("carol-win", 3);

        let mut env = BTreeMap::new();
        env.insert(
            "DATABASE_URL".to_string(),
            "postgres://prod:supersecret@db.internal/app".to_string(),
        );
        env.insert(
            "STRIPE_LIVE_KEY".to_string(),
            "sk_live_waylode_test_secret_987654321".to_string(),
        );

        let bundle = seal_secret_bundle(
            "env.local",
            1_700_000_123,
            &alice.id,
            &alice.ed25519_seed,
            &[alice.entry(), bob.entry(), carol.entry()],
            &env,
        )
        .unwrap();

        let serialized = serde_json::to_string_pretty(&bundle).unwrap();
        assert!(!serialized.contains("DATABASE_URL"));
        assert!(!serialized.contains("supersecret"));
        assert!(!serialized.contains("STRIPE_LIVE_KEY"));
        assert!(!serialized.contains("sk_live_waylode_test_secret_987654321"));

        for dev in [&alice, &bob, &carol] {
            let opened =
                open_secret_bundle(&bundle, &dev.id, &dev.x25519_secret, &alice.ed25519_pub)
                    .unwrap();
            assert_eq!(
                opened.get("DATABASE_URL").map(|v| v.as_str()),
                Some("postgres://prod:supersecret@db.internal/app")
            );
            assert_eq!(
                opened.get("STRIPE_LIVE_KEY").map(|v| v.as_str()),
                Some("sk_live_waylode_test_secret_987654321")
            );
        }
    }

    #[test]
    fn tampering_with_any_header_recipient_slot_or_ciphertext_fails_decryption() {
        let alice = TestDevice::new("alice-mac", 11);
        let bob = TestDevice::new("bob-linux", 12);

        let mut env = BTreeMap::new();
        env.insert("API_TOKEN".to_string(), "tok_secret_value".to_string());

        let bundle = seal_secret_bundle(
            "staging",
            1_700_000_500,
            &alice.id,
            &alice.ed25519_seed,
            &[alice.entry(), bob.entry()],
            &env,
        )
        .unwrap();

        // 1. Header timestamp modified
        let mut tampered = bundle.clone();
        tampered.created_at += 1;
        assert!(
            open_secret_bundle(&tampered, &bob.id, &bob.x25519_secret, &alice.ed25519_pub).is_err()
        );

        // 2. Header bundle_name modified
        let mut tampered = bundle.clone();
        tampered.bundle_name = "production".to_string();
        assert!(
            open_secret_bundle(&tampered, &bob.id, &bob.x25519_secret, &alice.ed25519_pub).is_err()
        );

        // 3. Header payload_nonce modified
        let mut tampered = bundle.clone();
        tampered.payload_nonce_b64 = flip_b64_byte(&tampered.payload_nonce_b64);
        assert!(
            open_secret_bundle(&tampered, &bob.id, &bob.x25519_secret, &alice.ed25519_pub).is_err()
        );

        // 4. Recipient slot wrapped_file_key modified (even for another recipient!)
        let mut tampered = bundle.clone();
        tampered.recipients[0].wrapped_file_key_b64 =
            flip_b64_byte(&tampered.recipients[0].wrapped_file_key_b64);
        assert!(
            open_secret_bundle(&tampered, &bob.id, &bob.x25519_secret, &alice.ed25519_pub).is_err()
        );

        // 5. Recipient slot ephemeral pubkey modified
        let mut tampered = bundle.clone();
        tampered.recipients[1].ephemeral_x25519_pub_b64 =
            flip_b64_byte(&tampered.recipients[1].ephemeral_x25519_pub_b64);
        assert!(
            open_secret_bundle(&tampered, &bob.id, &bob.x25519_secret, &alice.ed25519_pub).is_err()
        );

        // 6. Ciphertext byte flipped
        let mut tampered = bundle.clone();
        tampered.ciphertext_b64 = flip_b64_byte(&tampered.ciphertext_b64);
        assert!(
            open_secret_bundle(&tampered, &bob.id, &bob.x25519_secret, &alice.ed25519_pub).is_err()
        );

        // 7. Signature byte flipped
        let mut tampered = bundle.clone();
        tampered.sig_ed25519_b64 = flip_b64_byte(&tampered.sig_ed25519_b64);
        assert!(
            open_secret_bundle(&tampered, &bob.id, &bob.x25519_secret, &alice.ed25519_pub).is_err()
        );

        // 8. Wrong trusted sender key
        assert!(
            open_secret_bundle(&bundle, &bob.id, &bob.x25519_secret, &bob.ed25519_pub).is_err()
        );
    }

    #[test]
    fn rekey_after_removing_recipient_revokes_access_and_rotates_file_key() {
        let alice = TestDevice::new("alice", 21);
        let bob = TestDevice::new("bob", 22);
        let carol = TestDevice::new("carol", 23);

        let mut env = BTreeMap::new();
        env.insert("SECRET_KEY".to_string(), "rotated-secret-value".to_string());

        let original = seal_secret_bundle(
            "prod",
            1_700_000_000,
            &alice.id,
            &alice.ed25519_seed,
            &[alice.entry(), bob.entry(), carol.entry()],
            &env,
        )
        .unwrap();

        // Carol can decrypt original.
        assert!(open_secret_bundle(
            &original,
            &carol.id,
            &carol.x25519_secret,
            &alice.ed25519_pub
        )
        .is_ok());

        // Remove Carol and re-key for Alice + Bob only.
        let rekeyed = rekey_secret_bundle(
            &original,
            &alice.id,
            &alice.x25519_secret,
            &alice.ed25519_pub,
            1_700_000_999,
            &alice.id,
            &alice.ed25519_seed,
            &[alice.entry(), bob.entry()],
        )
        .unwrap();

        assert_ne!(original.ciphertext_b64, rekeyed.ciphertext_b64);
        assert_ne!(original.payload_nonce_b64, rekeyed.payload_nonce_b64);
        assert!(
            open_secret_bundle(
                &rekeyed,
                &carol.id,
                &carol.x25519_secret,
                &alice.ed25519_pub
            )
            .is_err(),
            "removed recipient must not be able to decrypt re-keyed bundle"
        );
        let bob_opened =
            open_secret_bundle(&rekeyed, &bob.id, &bob.x25519_secret, &alice.ed25519_pub).unwrap();
        assert_eq!(
            bob_opened.get("SECRET_KEY").map(|v| v.as_str()),
            Some("rotated-secret-value")
        );
    }

    #[test]
    fn recipients_manifest_rejects_mismatched_fingerprints_and_duplicates() {
        let alice = TestDevice::new("alice", 31);
        let mut manifest = RecipientsManifest::default();
        manifest.upsert(alice.entry()).unwrap();
        assert!(manifest.validate().is_ok());

        // Corrupt fingerprint -> rejected.
        let mut bad = manifest.clone();
        bad.recipients[0].x25519_fingerprint = "0".repeat(64);
        assert!(bad.validate().is_err());

        // Duplicate recipient ID -> rejected.
        let mut dup = manifest.clone();
        dup.recipients.push(alice.entry());
        assert!(dup.validate().is_err());
    }
}
