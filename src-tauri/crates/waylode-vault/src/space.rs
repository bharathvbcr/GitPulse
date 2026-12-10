//! Pure Space E2EE cryptographic primitives and wire formats:
//!
//! - `SPEW` v1: Space Epoch Key distribution (`secrets` and `msg` domains)
//! - `SPSE` v1: Space Secrets encrypted records
//! - `SMSE` v1: Space Messaging envelopes
//! - `GPPV` v1: Sealed wake previews
//! - Generic Space E2EE JSON envelopes (`SealedE2EEEnvelope`) and killswitch reason envelopes
//!
//! Zero network, filesystem, keychain, or UI dependencies.

use crate::error::{Result, VaultCryptoError};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chacha20poly1305::{AeadInOut, ChaCha20Poly1305, Key, KeyInit, Nonce};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use x25519_dalek::{x25519, X25519_BASEPOINT_BYTES};
use zeroize::Zeroizing;

pub const EPOCH_DOMAIN_SECRETS: &str = "secrets";
pub const EPOCH_DOMAIN_MSG: &str = "msg";

pub const MAX_PREVIEW_CT_BYTES: usize = 2048;
pub const MAX_SPSE_CIPHERTEXT_B64: usize = 360_000;
pub const MAX_SMSE_CIPHERTEXT_B64: usize = 92_000;
pub const MAX_EPOCH_WRAPS: usize = 500;

const DOMAIN_EPOCH_SALT: &[u8] = b"gitpulse-space-epoch/v1/salt\0";
const DOMAIN_EPOCH_WRAP: &[u8] = b"gitpulse-space-epoch/v1/wrap\0";
const DOMAIN_EPOCH_AAD: &[u8] = b"gitpulse-space-epoch/v1/aad\0";
const DOMAIN_EPOCH_BUNDLE_SIG: &[u8] = b"gitpulse-space-epoch/v1/bundle-sig\0";

const INFO_PRESENCE_HMAC: &[u8] = b"gitpulse-space/v1/presence-hmac\0";
const INFO_SPSE_FILE: &[u8] = b"gitpulse-space-secrets/v1/file\0";
const DOMAIN_SPSE_AAD: &[u8] = b"gitpulse-space-secrets/v1/aad\0";
const DOMAIN_SPSE_SIG: &[u8] = b"gitpulse-space-secrets/v1/sig\0";

const INFO_SMSE_MSG: &[u8] = b"gitpulse-space-msg/v1/msg\0";
const DOMAIN_SMSE_AAD: &[u8] = b"gitpulse-space-msg/v1/aad\0";
const DOMAIN_SMSE_SIG: &[u8] = b"gitpulse-space-msg/v1/sig\0";
const INFO_CHANNEL_META: &[u8] = b"gitpulse-space-msg/v1/channel-meta\0";
const DOMAIN_CHANNEL_META_AAD: &[u8] = b"gitpulse-space-msg/v1/channel-meta-aad\0";

const PREVIEW_MAGIC: &[u8; 4] = b"GPPV";
const PREVIEW_VERSION: u8 = 1;
const INFO_PREVIEW: &[u8] = b"gitpulse-space-msg/v1/preview\0";
const DOMAIN_PREVIEW_AAD: &[u8] = b"gitpulse-space-msg/v1/preview-aad\0";

pub const E2EE_ENVELOPE_VERSION: u32 = 1;
pub const E2EE_ENVELOPE_ALG: &str = "chacha20poly1305";

const KILLSWITCH_REASON_INFO: &[u8] = b"gitpulse-space/v1/killswitch-reason\0";
const KILLSWITCH_REASON_AAD: &[u8] = b"gitpulse-space/v1/killswitch-aad\0";

/// One recipient's X25519-wrapped epoch key inside a `SPEW` v1 [`SpaceEpochBundle`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpaceEpochWrap {
    pub device_id: String,
    pub account_id: String,
    pub ephemeral_x25519_pub_b64: String,
    pub wrapped_key_b64: String,
}

/// Signed `SPEW` v1 bundle distributing a Space epoch key to verified recipient devices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpaceEpochBundle {
    pub space_id: String,
    pub domain: String,
    pub epoch: u64,
    pub parent_epoch: u64,
    pub reason: String,
    pub created_by_account: String,
    pub created_by_device: String,
    pub created_at: String,
    pub wrapped_keys: Vec<SpaceEpochWrap>,
    pub signature_b64: String,
}

/// Signed and AEAD-encrypted `SPSE` v1 Space Secret record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpaceSecretRecord {
    pub space_id: String,
    pub secret_id: String,
    pub repo_hash: String,
    pub epoch: u64,
    pub version: u64,
    pub expected_version: u64,
    pub kind: String,
    pub deleted: bool,
    pub salt_b64: String,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
    pub aad_digest_b64: String,
    pub sender_account: String,
    pub sender_device_id: String,
    pub updated_at: String,
    pub signature_b64: String,
}

/// Signed and AEAD-encrypted `SMSE` v1 Space Message envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpaceMessageEnvelope {
    pub space_id: String,
    pub channel_id: String,
    pub seq: u64,
    pub client_msg_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_msg_id: Option<String>,
    pub epoch: u64,
    pub sender_account: String,
    pub sender_device_id: String,
    pub created_at: String,
    pub salt_b64: String,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_blob_key: Option<String>,
    pub signature_b64: String,
}

/// Recipient device identity and X25519 agreement public key for `SPEW` v1 wrapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpochRecipient {
    pub device_id: String,
    pub account_id: String,
    pub x25519_pub: [u8; 32],
}

/// Generic versioned ChaCha20-Poly1305 Space E2EE envelope (policy / audit / killswitch).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SealedE2EEEnvelope {
    pub e2ee_v: u32,
    pub alg: String,
    pub epoch: u64,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
}

fn fill_random(buf: &mut [u8]) -> Result<()> {
    getrandom::fill(buf).map_err(|_| VaultCryptoError::RandomUnavailable)
}

/// Validates a canonical wire identifier (1..=64 ASCII alphanumeric, `.`, `_`, or `-`).
pub fn check_id(id: &str, what: &'static str) -> Result<()> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(VaultCryptoError::InvalidInput(what))
    }
}

fn push_len_bytes(out: &mut Vec<u8>, text: &str) -> Result<()> {
    let bytes = text.as_bytes();
    let len = u8::try_from(bytes.len())
        .map_err(|_| VaultCryptoError::TooLarge("length-prefixed field"))?;
    out.push(len);
    out.extend_from_slice(bytes);
    Ok(())
}

fn push_opt_len_bytes(out: &mut Vec<u8>, opt: Option<&str>) -> Result<()> {
    match opt.filter(|s| !s.is_empty()) {
        None => {
            out.push(0);
            Ok(())
        }
        Some(text) => {
            out.push(1);
            push_len_bytes(out, text)
        }
    }
}

/// Validates that `domain` is one of the recognized Space epoch domains (`secrets` or `msg`).
pub fn check_epoch_domain(domain: &str) -> Result<()> {
    if domain == EPOCH_DOMAIN_SECRETS || domain == EPOCH_DOMAIN_MSG {
        Ok(())
    } else {
        Err(VaultCryptoError::InvalidInput("space epoch domain"))
    }
}

/// Performs X25519 Diffie-Hellman and rejects all-zero low-order shared secrets.
pub fn x25519_dh(secret: &[u8; 32], peer_public: &[u8; 32]) -> Result<Zeroizing<[u8; 32]>> {
    if peer_public.iter().all(|b| *b == 0) {
        return Err(VaultCryptoError::CryptoFailed("all-zero peer x25519 key"));
    }
    let shared = Zeroizing::new(x25519(*secret, *peer_public));
    if shared.iter().all(|b| *b == 0) {
        return Err(VaultCryptoError::CryptoFailed(
            "key agreement (low-order point)",
        ));
    }
    Ok(shared)
}

fn spew_salt(
    space_id: &str,
    domain: &str,
    epoch: u64,
    epk: &[u8; 32],
    recipient_x25519_pub: &[u8; 32],
) -> Result<[u8; 32]> {
    let mut h = Sha256::new();
    let mut buf =
        Vec::with_capacity(DOMAIN_EPOCH_SALT.len() + space_id.len() + domain.len() + 8 + 64 + 4);
    buf.extend_from_slice(DOMAIN_EPOCH_SALT);
    push_len_bytes(&mut buf, space_id)?;
    push_len_bytes(&mut buf, domain)?;
    buf.extend_from_slice(&epoch.to_be_bytes());
    buf.extend_from_slice(epk);
    buf.extend_from_slice(recipient_x25519_pub);
    h.update(&buf);
    Ok(h.finalize().into())
}

fn spew_wrap_material(
    salt: &[u8; 32],
    shared: &[u8; 32],
    recipient_device_id: &str,
) -> Result<(Zeroizing<[u8; 32]>, [u8; 12])> {
    let mut info = Vec::with_capacity(DOMAIN_EPOCH_WRAP.len() + 1 + recipient_device_id.len());
    info.extend_from_slice(DOMAIN_EPOCH_WRAP);
    push_len_bytes(&mut info, recipient_device_id)?;
    let hk = Hkdf::<Sha256>::new(Some(salt), shared);
    let mut okm = Zeroizing::new([0u8; 44]);
    hk.expand(&info, &mut okm[..])
        .map_err(|_| VaultCryptoError::InvalidInput("spew wrap okm length"))?;
    let mut key = Zeroizing::new([0u8; 32]);
    key.copy_from_slice(&okm[..32]);
    let mut nonce = [0u8; 12];
    nonce.copy_from_slice(&okm[32..]);
    Ok((key, nonce))
}

fn spew_aad(
    space_id: &str,
    domain: &str,
    epoch: u64,
    parent_epoch: u64,
    recipient_device_id: &str,
    recipient_account: &str,
) -> Result<Vec<u8>> {
    let mut aad = Vec::with_capacity(
        DOMAIN_EPOCH_AAD.len()
            + space_id.len()
            + domain.len()
            + 16
            + recipient_device_id.len()
            + recipient_account.len()
            + 8,
    );
    aad.extend_from_slice(DOMAIN_EPOCH_AAD);
    push_len_bytes(&mut aad, space_id)?;
    push_len_bytes(&mut aad, domain)?;
    aad.extend_from_slice(&epoch.to_be_bytes());
    aad.extend_from_slice(&parent_epoch.to_be_bytes());
    push_len_bytes(&mut aad, recipient_device_id)?;
    push_len_bytes(&mut aad, recipient_account)?;
    Ok(aad)
}

#[allow(clippy::too_many_arguments)]
fn spew_bundle_sig_digest(
    space_id: &str,
    domain: &str,
    epoch: u64,
    parent_epoch: u64,
    reason: &str,
    created_at: &str,
    sorted_wraps: &[SpaceEpochWrap],
) -> Result<[u8; 32]> {
    let mut msg = Vec::with_capacity(512);
    msg.extend_from_slice(DOMAIN_EPOCH_BUNDLE_SIG);
    push_len_bytes(&mut msg, space_id)?;
    push_len_bytes(&mut msg, domain)?;
    msg.extend_from_slice(&epoch.to_be_bytes());
    msg.extend_from_slice(&parent_epoch.to_be_bytes());
    push_len_bytes(&mut msg, reason)?;
    push_len_bytes(&mut msg, created_at)?;
    let count = u32::try_from(sorted_wraps.len())
        .map_err(|_| VaultCryptoError::TooLarge("wrapped_keys"))?;
    msg.extend_from_slice(&count.to_be_bytes());
    for w in sorted_wraps {
        push_len_bytes(&mut msg, &w.device_id)?;
        push_len_bytes(&mut msg, &w.account_id)?;
        let epk = STANDARD
            .decode(&w.ephemeral_x25519_pub_b64)
            .map_err(|_| VaultCryptoError::Malformed("ephemeral_x25519_pub_b64"))?;
        if epk.len() != 32 {
            return Err(VaultCryptoError::Malformed(
                "ephemeral_x25519_pub_b64 length",
            ));
        }
        let wrapped = STANDARD
            .decode(&w.wrapped_key_b64)
            .map_err(|_| VaultCryptoError::Malformed("wrapped_key_b64"))?;
        if wrapped.len() != 48 {
            return Err(VaultCryptoError::Malformed("wrapped_key_b64 length"));
        }
        msg.extend_from_slice(&epk);
        msg.extend_from_slice(&wrapped);
    }
    Ok(Sha256::digest(&msg).into())
}

/// Seals a `SPEW` v1 epoch bundle for `recipients` using fresh ephemeral X25519 keys.
#[allow(clippy::too_many_arguments)]
pub fn seal_epoch_bundle(
    space_id: &str,
    domain: &str,
    epoch: u64,
    parent_epoch: u64,
    reason: &str,
    created_by_account: &str,
    created_by_device: &str,
    created_at: &str,
    sender_signing_key: &SigningKey,
    epoch_key: &[u8; 32],
    recipients: &[EpochRecipient],
) -> Result<SpaceEpochBundle> {
    let mut secrets = Vec::with_capacity(recipients.len());
    for _ in recipients {
        let mut s = Zeroizing::new([0u8; 32]);
        fill_random(&mut s[..])?;
        secrets.push(s);
    }
    seal_epoch_bundle_with_ephemeral(
        space_id,
        domain,
        epoch,
        parent_epoch,
        reason,
        created_by_account,
        created_by_device,
        created_at,
        sender_signing_key,
        epoch_key,
        recipients,
        &secrets,
    )
}

/// Deterministic `SPEW` v1 sealing with explicit per-recipient ephemeral secrets (for KATs).
#[allow(clippy::too_many_arguments)]
pub fn seal_epoch_bundle_with_ephemeral(
    space_id: &str,
    domain: &str,
    epoch: u64,
    parent_epoch: u64,
    reason: &str,
    created_by_account: &str,
    created_by_device: &str,
    created_at: &str,
    sender_signing_key: &SigningKey,
    epoch_key: &[u8; 32],
    recipients: &[EpochRecipient],
    ephemeral_secrets_sorted: &[Zeroizing<[u8; 32]>],
) -> Result<SpaceEpochBundle> {
    check_id(space_id, "space id")?;
    check_epoch_domain(domain)?;
    if epoch < 1 {
        return Err(VaultCryptoError::InvalidInput("epoch must be >= 1"));
    }
    if recipients.is_empty() || recipients.len() > MAX_EPOCH_WRAPS {
        return Err(VaultCryptoError::InvalidInput("recipient count"));
    }
    if recipients.len() != ephemeral_secrets_sorted.len() {
        return Err(VaultCryptoError::InvalidInput(
            "ephemeral secret count mismatch",
        ));
    }
    let mut sorted: Vec<&EpochRecipient> = recipients.iter().collect();
    sorted.sort_by(|a, b| a.device_id.cmp(&b.device_id));
    for w in sorted.windows(2) {
        if w[0].device_id == w[1].device_id {
            return Err(VaultCryptoError::InvalidInput(
                "duplicate recipient device_id",
            ));
        }
    }

    let mut wrapped_keys = Vec::with_capacity(sorted.len());
    for (rec, esk) in sorted.iter().zip(ephemeral_secrets_sorted.iter()) {
        check_id(&rec.device_id, "recipient device id")?;
        if rec.x25519_pub.iter().all(|b| *b == 0) {
            return Err(VaultCryptoError::InvalidInput(
                "all-zero recipient x25519 key",
            ));
        }
        let epk = x25519(**esk, X25519_BASEPOINT_BYTES);
        let shared = x25519_dh(esk, &rec.x25519_pub)?;
        let salt = spew_salt(space_id, domain, epoch, &epk, &rec.x25519_pub)?;
        let (wrap_key, wrap_nonce) = spew_wrap_material(&salt, &shared, &rec.device_id)?;
        let aad = spew_aad(
            space_id,
            domain,
            epoch,
            parent_epoch,
            &rec.device_id,
            &rec.account_id,
        )?;
        let mut ct = Zeroizing::new(Vec::with_capacity(48));
        ct.extend_from_slice(epoch_key);
        ChaCha20Poly1305::new(&Key::from(*wrap_key))
            .encrypt_in_place(&Nonce::from(wrap_nonce), &aad, &mut *ct)
            .map_err(|_| VaultCryptoError::CryptoFailed("spew key wrap"))?;
        wrapped_keys.push(SpaceEpochWrap {
            device_id: rec.device_id.clone(),
            account_id: rec.account_id.clone(),
            ephemeral_x25519_pub_b64: STANDARD.encode(epk),
            wrapped_key_b64: STANDARD.encode(&*ct),
        });
    }

    let digest = spew_bundle_sig_digest(
        space_id,
        domain,
        epoch,
        parent_epoch,
        reason,
        created_at,
        &wrapped_keys,
    )?;
    let sig = sender_signing_key.sign(&digest).to_bytes();

    Ok(SpaceEpochBundle {
        space_id: space_id.to_string(),
        domain: domain.to_string(),
        epoch,
        parent_epoch,
        reason: reason.to_string(),
        created_by_account: created_by_account.to_string(),
        created_by_device: created_by_device.to_string(),
        created_at: created_at.to_string(),
        wrapped_keys,
        signature_b64: STANDARD.encode(sig),
    })
}

/// Verifies a `SPEW` v1 bundle's Ed25519 signature and unwraps the epoch key for `my_device_id`.
pub fn verify_and_unwrap_epoch_bundle(
    bundle: &SpaceEpochBundle,
    my_device_id: &str,
    my_account_id: &str,
    my_x25519_secret: &[u8; 32],
    my_x25519_public: &[u8; 32],
    sender_vk: &VerifyingKey,
) -> Result<Zeroizing<[u8; 32]>> {
    check_id(&bundle.space_id, "space id")?;
    check_epoch_domain(&bundle.domain)?;
    if bundle.epoch < 1
        || bundle.wrapped_keys.is_empty()
        || bundle.wrapped_keys.len() > MAX_EPOCH_WRAPS
    {
        return Err(VaultCryptoError::Malformed("space epoch bundle"));
    }
    let mut seen = HashSet::with_capacity(bundle.wrapped_keys.len());
    for w in &bundle.wrapped_keys {
        if !seen.insert(w.device_id.as_str()) {
            return Err(VaultCryptoError::Malformed(
                "duplicate device_id in wrapped_keys",
            ));
        }
    }
    let mut sorted = bundle.wrapped_keys.clone();
    sorted.sort_by(|a, b| a.device_id.cmp(&b.device_id));
    let digest = spew_bundle_sig_digest(
        &bundle.space_id,
        &bundle.domain,
        bundle.epoch,
        bundle.parent_epoch,
        &bundle.reason,
        &bundle.created_at,
        &sorted,
    )?;
    let sig_raw = STANDARD
        .decode(&bundle.signature_b64)
        .map_err(|_| VaultCryptoError::BadSignature("spew bundle signature"))?;
    let sig: [u8; 64] = sig_raw
        .as_slice()
        .try_into()
        .map_err(|_| VaultCryptoError::BadSignature("spew bundle signature length"))?;
    sender_vk
        .verify_strict(&digest, &Signature::from_bytes(&sig))
        .map_err(|_| VaultCryptoError::BadSignature("spew bundle"))?;

    let wrap = bundle
        .wrapped_keys
        .iter()
        .find(|w| w.device_id == my_device_id)
        .ok_or(VaultCryptoError::NotARecipient)?;
    if wrap.account_id != my_account_id {
        return Err(VaultCryptoError::BadSignature("spew wrap account mismatch"));
    }
    let epk_raw = STANDARD
        .decode(&wrap.ephemeral_x25519_pub_b64)
        .map_err(|_| VaultCryptoError::Malformed("ephemeral_x25519_pub_b64"))?;
    let epk: [u8; 32] = epk_raw
        .as_slice()
        .try_into()
        .map_err(|_| VaultCryptoError::Malformed("ephemeral_x25519_pub_b64 length"))?;
    if epk.iter().all(|b| *b == 0) {
        return Err(VaultCryptoError::CryptoFailed(
            "all-zero ephemeral x25519 key",
        ));
    }
    let wrapped_raw = STANDARD
        .decode(&wrap.wrapped_key_b64)
        .map_err(|_| VaultCryptoError::Malformed("wrapped_key_b64"))?;
    if wrapped_raw.len() != 48 {
        return Err(VaultCryptoError::Malformed("wrapped_key_b64 length"));
    }
    let shared = x25519_dh(my_x25519_secret, &epk)?;
    let salt = spew_salt(
        &bundle.space_id,
        &bundle.domain,
        bundle.epoch,
        &epk,
        my_x25519_public,
    )?;
    let (wrap_key, wrap_nonce) = spew_wrap_material(&salt, &shared, my_device_id)?;
    let aad = spew_aad(
        &bundle.space_id,
        &bundle.domain,
        bundle.epoch,
        bundle.parent_epoch,
        my_device_id,
        my_account_id,
    )?;
    let mut pt = Zeroizing::new(wrapped_raw);
    ChaCha20Poly1305::new(&Key::from(*wrap_key))
        .decrypt_in_place(&Nonce::from(wrap_nonce), &aad, &mut *pt)
        .map_err(|_| VaultCryptoError::CryptoFailed("spew key unwrap"))?;
    if pt.len() != 32 {
        return Err(VaultCryptoError::Malformed("unwrapped epoch key length"));
    }
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&pt);
    Ok(out)
}

// ---- Subkeys ----

pub fn derive_presence_hmac_key(epoch_key: &[u8; 32]) -> Result<Zeroizing<[u8; 32]>> {
    let hk = Hkdf::<Sha256>::new(None, epoch_key);
    let mut out = Zeroizing::new([0u8; 32]);
    hk.expand(INFO_PRESENCE_HMAC, &mut out[..])
        .map_err(|_| VaultCryptoError::InvalidInput("presence hmac key length"))?;
    Ok(out)
}

pub fn derive_secret_file_key(
    ssk: &[u8; 32],
    salt: &[u8; 32],
    space_id: &str,
    secret_id: &str,
    epoch: u64,
    version: u64,
) -> Result<Zeroizing<[u8; 32]>> {
    let mut info = Vec::with_capacity(INFO_SPSE_FILE.len() + space_id.len() + secret_id.len() + 18);
    info.extend_from_slice(INFO_SPSE_FILE);
    push_len_bytes(&mut info, space_id)?;
    push_len_bytes(&mut info, secret_id)?;
    info.extend_from_slice(&epoch.to_be_bytes());
    info.extend_from_slice(&version.to_be_bytes());
    let hk = Hkdf::<Sha256>::new(Some(salt), ssk);
    let mut out = Zeroizing::new([0u8; 32]);
    hk.expand(&info, &mut out[..])
        .map_err(|_| VaultCryptoError::InvalidInput("spse file key length"))?;
    Ok(out)
}

pub fn derive_msg_key(
    smk: &[u8; 32],
    salt: &[u8; 32],
    space_id: &str,
    channel_id: &str,
    epoch: u64,
    client_msg_id: &str,
) -> Result<Zeroizing<[u8; 32]>> {
    let mut info = Vec::with_capacity(
        INFO_SMSE_MSG.len() + space_id.len() + channel_id.len() + 8 + client_msg_id.len() + 3,
    );
    info.extend_from_slice(INFO_SMSE_MSG);
    push_len_bytes(&mut info, space_id)?;
    push_len_bytes(&mut info, channel_id)?;
    info.extend_from_slice(&epoch.to_be_bytes());
    push_len_bytes(&mut info, client_msg_id)?;
    let hk = Hkdf::<Sha256>::new(Some(salt), smk);
    let mut out = Zeroizing::new([0u8; 32]);
    hk.expand(&info, &mut out[..])
        .map_err(|_| VaultCryptoError::InvalidInput("smse msg key length"))?;
    Ok(out)
}

pub fn derive_channel_meta_key(
    smk: &[u8; 32],
    space_id: &str,
    channel_id: &str,
) -> Result<Zeroizing<[u8; 32]>> {
    let mut salt = Vec::with_capacity(space_id.len() + channel_id.len());
    salt.extend_from_slice(space_id.as_bytes());
    salt.extend_from_slice(channel_id.as_bytes());
    let hk = Hkdf::<Sha256>::new(Some(&salt), smk);
    let mut out = Zeroizing::new([0u8; 32]);
    hk.expand(INFO_CHANNEL_META, &mut out[..])
        .map_err(|_| VaultCryptoError::InvalidInput("channel meta key length"))?;
    Ok(out)
}

fn channel_meta_aad(space_id: &str, channel_id: &str, field: &str) -> Result<Vec<u8>> {
    let mut aad = Vec::with_capacity(
        DOMAIN_CHANNEL_META_AAD.len() + space_id.len() + channel_id.len() + field.len() + 3,
    );
    aad.extend_from_slice(DOMAIN_CHANNEL_META_AAD);
    push_len_bytes(&mut aad, space_id)?;
    push_len_bytes(&mut aad, channel_id)?;
    push_len_bytes(&mut aad, field)?;
    Ok(aad)
}

pub fn encrypt_channel_meta(
    smk: &[u8; 32],
    space_id: &str,
    channel_id: &str,
    field: &str,
    plaintext: &str,
    nonce: [u8; 12],
) -> Result<(String, String)> {
    let key = derive_channel_meta_key(smk, space_id, channel_id)?;
    let aad = channel_meta_aad(space_id, channel_id, field)?;
    let mut buf = Zeroizing::new(Vec::with_capacity(plaintext.len() + 16));
    buf.extend_from_slice(plaintext.as_bytes());
    ChaCha20Poly1305::new(&Key::from(*key))
        .encrypt_in_place(&Nonce::from(nonce), &aad, &mut *buf)
        .map_err(|_| VaultCryptoError::CryptoFailed("channel meta encrypt"))?;
    Ok((STANDARD.encode(&*buf), STANDARD.encode(nonce)))
}

pub fn decrypt_channel_meta(
    smk: &[u8; 32],
    space_id: &str,
    channel_id: &str,
    field: &str,
    ct_b64: &str,
    nonce_b64: &str,
) -> Result<String> {
    let key = derive_channel_meta_key(smk, space_id, channel_id)?;
    let aad = channel_meta_aad(space_id, channel_id, field)?;
    let nonce_raw = STANDARD
        .decode(nonce_b64)
        .map_err(|_| VaultCryptoError::Malformed("channel meta nonce"))?;
    let nonce: [u8; 12] = nonce_raw
        .as_slice()
        .try_into()
        .map_err(|_| VaultCryptoError::Malformed("channel meta nonce length"))?;
    let mut buf = Zeroizing::new(
        STANDARD
            .decode(ct_b64)
            .map_err(|_| VaultCryptoError::Malformed("channel meta ciphertext"))?,
    );
    ChaCha20Poly1305::new(&Key::from(*key))
        .decrypt_in_place(&Nonce::from(nonce), &aad, &mut *buf)
        .map_err(|_| VaultCryptoError::CryptoFailed("channel meta decrypt"))?;
    String::from_utf8(buf.to_vec()).map_err(|_| VaultCryptoError::Malformed("channel meta utf8"))
}

// ---- SPSE v1 ----

#[allow(clippy::too_many_arguments)]
pub fn spse_aad(
    space_id: &str,
    secret_id: &str,
    repo_hash: &str,
    epoch: u64,
    version: u64,
    kind: &str,
    deleted: bool,
    sender_account: &str,
    sender_device_id: &str,
) -> Result<Vec<u8>> {
    let mut aad = Vec::with_capacity(256);
    aad.extend_from_slice(DOMAIN_SPSE_AAD);
    push_len_bytes(&mut aad, space_id)?;
    push_len_bytes(&mut aad, secret_id)?;
    push_len_bytes(&mut aad, repo_hash)?;
    aad.extend_from_slice(&epoch.to_be_bytes());
    aad.extend_from_slice(&version.to_be_bytes());
    push_len_bytes(&mut aad, kind)?;
    aad.push(u8::from(deleted));
    push_len_bytes(&mut aad, sender_account)?;
    push_len_bytes(&mut aad, sender_device_id)?;
    Ok(aad)
}

fn spse_sig_digest(aad: &[u8], nonce: &[u8; 12], ciphertext: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(DOMAIN_SPSE_SIG);
    h.update(aad);
    h.update(nonce);
    h.update(ciphertext);
    h.finalize().into()
}

#[allow(clippy::too_many_arguments)]
pub fn seal_space_secret(
    ssk: &[u8; 32],
    sender_signing_key: &SigningKey,
    space_id: &str,
    secret_id: &str,
    repo_hash: &str,
    epoch: u64,
    version: u64,
    expected_version: u64,
    kind: &str,
    deleted: bool,
    sender_account: &str,
    sender_device_id: &str,
    updated_at: &str,
    plaintext: &[u8],
) -> Result<SpaceSecretRecord> {
    let mut salt = [0u8; 32];
    let mut nonce = [0u8; 12];
    fill_random(&mut salt)?;
    fill_random(&mut nonce)?;
    seal_space_secret_with_rng(
        ssk,
        sender_signing_key,
        space_id,
        secret_id,
        repo_hash,
        epoch,
        version,
        expected_version,
        kind,
        deleted,
        sender_account,
        sender_device_id,
        updated_at,
        plaintext,
        salt,
        nonce,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn seal_space_secret_with_rng(
    ssk: &[u8; 32],
    sender_signing_key: &SigningKey,
    space_id: &str,
    secret_id: &str,
    repo_hash: &str,
    epoch: u64,
    version: u64,
    expected_version: u64,
    kind: &str,
    deleted: bool,
    sender_account: &str,
    sender_device_id: &str,
    updated_at: &str,
    plaintext: &[u8],
    salt: [u8; 32],
    nonce: [u8; 12],
) -> Result<SpaceSecretRecord> {
    check_id(space_id, "space id")?;
    check_id(secret_id, "secret id")?;
    if !matches!(kind, "dotenv" | "file" | "reference") {
        return Err(VaultCryptoError::InvalidInput("secret kind"));
    }
    let key = derive_secret_file_key(ssk, &salt, space_id, secret_id, epoch, version)?;
    let aad = spse_aad(
        space_id,
        secret_id,
        repo_hash,
        epoch,
        version,
        kind,
        deleted,
        sender_account,
        sender_device_id,
    )?;
    let aad_digest: [u8; 32] = Sha256::digest(&aad).into();
    let mut buf = Zeroizing::new(Vec::with_capacity(plaintext.len() + 16));
    buf.extend_from_slice(plaintext);
    ChaCha20Poly1305::new(&Key::from(*key))
        .encrypt_in_place(&Nonce::from(nonce), &aad, &mut *buf)
        .map_err(|_| VaultCryptoError::CryptoFailed("spse encrypt"))?;
    let ct_b64 = STANDARD.encode(&*buf);
    if ct_b64.len() > MAX_SPSE_CIPHERTEXT_B64 {
        return Err(VaultCryptoError::TooLarge("spse ciphertext"));
    }
    let sig_digest = spse_sig_digest(&aad, &nonce, &buf);
    let sig = sender_signing_key.sign(&sig_digest).to_bytes();
    Ok(SpaceSecretRecord {
        space_id: space_id.to_string(),
        secret_id: secret_id.to_string(),
        repo_hash: repo_hash.to_string(),
        epoch,
        version,
        expected_version,
        kind: kind.to_string(),
        deleted,
        salt_b64: STANDARD.encode(salt),
        nonce_b64: STANDARD.encode(nonce),
        ciphertext_b64: ct_b64,
        aad_digest_b64: STANDARD.encode(aad_digest),
        sender_account: sender_account.to_string(),
        sender_device_id: sender_device_id.to_string(),
        updated_at: updated_at.to_string(),
        signature_b64: STANDARD.encode(sig),
    })
}

pub fn open_space_secret(
    ssk: &[u8; 32],
    record: &SpaceSecretRecord,
    sender_vk: &VerifyingKey,
) -> Result<Zeroizing<Vec<u8>>> {
    if record.ciphertext_b64.len() > MAX_SPSE_CIPHERTEXT_B64 {
        return Err(VaultCryptoError::TooLarge("spse ciphertext"));
    }
    let salt_raw = STANDARD
        .decode(&record.salt_b64)
        .map_err(|_| VaultCryptoError::Malformed("spse salt"))?;
    let salt: [u8; 32] = salt_raw
        .as_slice()
        .try_into()
        .map_err(|_| VaultCryptoError::Malformed("spse salt length"))?;
    let nonce_raw = STANDARD
        .decode(&record.nonce_b64)
        .map_err(|_| VaultCryptoError::Malformed("spse nonce"))?;
    let nonce: [u8; 12] = nonce_raw
        .as_slice()
        .try_into()
        .map_err(|_| VaultCryptoError::Malformed("spse nonce length"))?;
    let ct = STANDARD
        .decode(&record.ciphertext_b64)
        .map_err(|_| VaultCryptoError::Malformed("spse ciphertext"))?;
    let aad_digest_raw = STANDARD
        .decode(&record.aad_digest_b64)
        .map_err(|_| VaultCryptoError::Malformed("spse aad_digest"))?;
    let aad = spse_aad(
        &record.space_id,
        &record.secret_id,
        &record.repo_hash,
        record.epoch,
        record.version,
        &record.kind,
        record.deleted,
        &record.sender_account,
        &record.sender_device_id,
    )?;
    if Sha256::digest(&aad).as_slice() != aad_digest_raw.as_slice() {
        return Err(VaultCryptoError::CryptoFailed("spse aad_digest mismatch"));
    }
    let sig_raw = STANDARD
        .decode(&record.signature_b64)
        .map_err(|_| VaultCryptoError::BadSignature("spse signature"))?;
    let sig: [u8; 64] = sig_raw
        .as_slice()
        .try_into()
        .map_err(|_| VaultCryptoError::BadSignature("spse signature length"))?;
    let sig_digest = spse_sig_digest(&aad, &nonce, &ct);
    sender_vk
        .verify_strict(&sig_digest, &Signature::from_bytes(&sig))
        .map_err(|_| VaultCryptoError::BadSignature("spse record"))?;

    let key = derive_secret_file_key(
        ssk,
        &salt,
        &record.space_id,
        &record.secret_id,
        record.epoch,
        record.version,
    )?;
    let mut buf = Zeroizing::new(ct);
    ChaCha20Poly1305::new(&Key::from(*key))
        .decrypt_in_place(&Nonce::from(nonce), &aad, &mut *buf)
        .map_err(|_| VaultCryptoError::CryptoFailed("spse decrypt"))?;
    Ok(buf)
}

// ---- SMSE v1 ----

#[allow(clippy::too_many_arguments)]
pub fn smse_aad(
    space_id: &str,
    channel_id: &str,
    epoch: u64,
    client_msg_id: &str,
    parent_msg_id: Option<&str>,
    attachment_blob_key: Option<&str>,
    sender_account: &str,
    sender_device_id: &str,
) -> Result<Vec<u8>> {
    let mut aad = Vec::with_capacity(256);
    aad.extend_from_slice(DOMAIN_SMSE_AAD);
    push_len_bytes(&mut aad, space_id)?;
    push_len_bytes(&mut aad, channel_id)?;
    aad.extend_from_slice(&epoch.to_be_bytes());
    push_len_bytes(&mut aad, client_msg_id)?;
    push_opt_len_bytes(&mut aad, parent_msg_id)?;
    push_opt_len_bytes(&mut aad, attachment_blob_key)?;
    push_len_bytes(&mut aad, sender_account)?;
    push_len_bytes(&mut aad, sender_device_id)?;
    Ok(aad)
}

fn smse_sig_digest(aad: &[u8], nonce: &[u8; 12], ciphertext: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(DOMAIN_SMSE_SIG);
    h.update(aad);
    h.update(nonce);
    h.update(ciphertext);
    h.finalize().into()
}

#[allow(clippy::too_many_arguments)]
pub fn seal_space_message(
    smk: &[u8; 32],
    sender_signing_key: &SigningKey,
    space_id: &str,
    channel_id: &str,
    client_msg_id: &str,
    parent_msg_id: Option<&str>,
    attachment_blob_key: Option<&str>,
    epoch: u64,
    sender_account: &str,
    sender_device_id: &str,
    created_at: &str,
    plaintext: &[u8],
) -> Result<SpaceMessageEnvelope> {
    let mut salt = [0u8; 32];
    let mut nonce = [0u8; 12];
    fill_random(&mut salt)?;
    fill_random(&mut nonce)?;
    seal_space_message_with_rng(
        smk,
        sender_signing_key,
        space_id,
        channel_id,
        client_msg_id,
        parent_msg_id,
        attachment_blob_key,
        epoch,
        sender_account,
        sender_device_id,
        created_at,
        plaintext,
        salt,
        nonce,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn seal_space_message_with_rng(
    smk: &[u8; 32],
    sender_signing_key: &SigningKey,
    space_id: &str,
    channel_id: &str,
    client_msg_id: &str,
    parent_msg_id: Option<&str>,
    attachment_blob_key: Option<&str>,
    epoch: u64,
    sender_account: &str,
    sender_device_id: &str,
    created_at: &str,
    plaintext: &[u8],
    salt: [u8; 32],
    nonce: [u8; 12],
) -> Result<SpaceMessageEnvelope> {
    check_id(space_id, "space id")?;
    check_id(channel_id, "channel id")?;
    check_id(client_msg_id, "client_msg_id")?;
    if plaintext.len() > 64 * 1024 {
        return Err(VaultCryptoError::TooLarge("smse plaintext"));
    }
    let key = derive_msg_key(smk, &salt, space_id, channel_id, epoch, client_msg_id)?;
    let aad = smse_aad(
        space_id,
        channel_id,
        epoch,
        client_msg_id,
        parent_msg_id,
        attachment_blob_key,
        sender_account,
        sender_device_id,
    )?;
    let mut buf = Zeroizing::new(Vec::with_capacity(plaintext.len() + 16));
    buf.extend_from_slice(plaintext);
    ChaCha20Poly1305::new(&Key::from(*key))
        .encrypt_in_place(&Nonce::from(nonce), &aad, &mut *buf)
        .map_err(|_| VaultCryptoError::CryptoFailed("smse encrypt"))?;
    let ct_b64 = STANDARD.encode(&*buf);
    if ct_b64.len() > MAX_SMSE_CIPHERTEXT_B64 {
        return Err(VaultCryptoError::TooLarge("smse ciphertext"));
    }
    let sig_digest = smse_sig_digest(&aad, &nonce, &buf);
    let sig = sender_signing_key.sign(&sig_digest).to_bytes();
    Ok(SpaceMessageEnvelope {
        space_id: space_id.to_string(),
        channel_id: channel_id.to_string(),
        seq: 0,
        client_msg_id: client_msg_id.to_string(),
        parent_msg_id: parent_msg_id.filter(|s| !s.is_empty()).map(str::to_string),
        epoch,
        sender_account: sender_account.to_string(),
        sender_device_id: sender_device_id.to_string(),
        created_at: created_at.to_string(),
        salt_b64: STANDARD.encode(salt),
        nonce_b64: STANDARD.encode(nonce),
        ciphertext_b64: ct_b64,
        attachment_blob_key: attachment_blob_key
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        signature_b64: STANDARD.encode(sig),
    })
}

pub fn open_space_message(
    smk: &[u8; 32],
    env: &SpaceMessageEnvelope,
    sender_vk: &VerifyingKey,
) -> Result<Zeroizing<Vec<u8>>> {
    if env.ciphertext_b64.len() > MAX_SMSE_CIPHERTEXT_B64 {
        return Err(VaultCryptoError::TooLarge("smse ciphertext"));
    }
    let salt_raw = STANDARD
        .decode(&env.salt_b64)
        .map_err(|_| VaultCryptoError::Malformed("smse salt"))?;
    let salt: [u8; 32] = salt_raw
        .as_slice()
        .try_into()
        .map_err(|_| VaultCryptoError::Malformed("smse salt length"))?;
    let nonce_raw = STANDARD
        .decode(&env.nonce_b64)
        .map_err(|_| VaultCryptoError::Malformed("smse nonce"))?;
    let nonce: [u8; 12] = nonce_raw
        .as_slice()
        .try_into()
        .map_err(|_| VaultCryptoError::Malformed("smse nonce length"))?;
    let ct = STANDARD
        .decode(&env.ciphertext_b64)
        .map_err(|_| VaultCryptoError::Malformed("smse ciphertext"))?;
    let aad = smse_aad(
        &env.space_id,
        &env.channel_id,
        env.epoch,
        &env.client_msg_id,
        env.parent_msg_id.as_deref(),
        env.attachment_blob_key.as_deref(),
        &env.sender_account,
        &env.sender_device_id,
    )?;
    let sig_raw = STANDARD
        .decode(&env.signature_b64)
        .map_err(|_| VaultCryptoError::BadSignature("smse signature"))?;
    let sig: [u8; 64] = sig_raw
        .as_slice()
        .try_into()
        .map_err(|_| VaultCryptoError::BadSignature("smse signature length"))?;
    let sig_digest = smse_sig_digest(&aad, &nonce, &ct);
    sender_vk
        .verify_strict(&sig_digest, &Signature::from_bytes(&sig))
        .map_err(|_| VaultCryptoError::BadSignature("smse envelope"))?;

    let key = derive_msg_key(
        smk,
        &salt,
        &env.space_id,
        &env.channel_id,
        env.epoch,
        &env.client_msg_id,
    )?;
    let mut buf = Zeroizing::new(ct);
    ChaCha20Poly1305::new(&Key::from(*key))
        .decrypt_in_place(&Nonce::from(nonce), &aad, &mut *buf)
        .map_err(|_| VaultCryptoError::CryptoFailed("smse decrypt"))?;
    Ok(buf)
}

// ---- GPPV v1 Sealed Wake Preview ----

fn gppv_key(
    smk: &[u8; 32],
    salt: &[u8; 32],
    space_id: &str,
    channel_id: &str,
    epoch: u64,
) -> Result<Zeroizing<[u8; 32]>> {
    let mut info = Vec::with_capacity(INFO_PREVIEW.len() + space_id.len() + channel_id.len() + 10);
    info.extend_from_slice(INFO_PREVIEW);
    push_len_bytes(&mut info, space_id)?;
    push_len_bytes(&mut info, channel_id)?;
    info.extend_from_slice(&epoch.to_be_bytes());
    let hk = Hkdf::<Sha256>::new(Some(salt), smk);
    let mut out = Zeroizing::new([0u8; 32]);
    hk.expand(&info, &mut out[..])
        .map_err(|_| VaultCryptoError::InvalidInput("gppv key length"))?;
    Ok(out)
}

fn gppv_aad(space_id: &str, channel_id: &str, epoch: u64) -> Result<Vec<u8>> {
    let mut aad =
        Vec::with_capacity(DOMAIN_PREVIEW_AAD.len() + space_id.len() + channel_id.len() + 10);
    aad.extend_from_slice(DOMAIN_PREVIEW_AAD);
    push_len_bytes(&mut aad, space_id)?;
    push_len_bytes(&mut aad, channel_id)?;
    aad.extend_from_slice(&epoch.to_be_bytes());
    Ok(aad)
}

pub fn seal_wake_preview(
    smk: &[u8; 32],
    space_id: &str,
    channel_id: &str,
    epoch: u64,
    preview_json: &[u8],
) -> Result<String> {
    let mut salt = [0u8; 32];
    let mut nonce = [0u8; 12];
    fill_random(&mut salt)?;
    fill_random(&mut nonce)?;
    seal_wake_preview_with_rng(smk, space_id, channel_id, epoch, preview_json, salt, nonce)
}

pub fn seal_wake_preview_with_rng(
    smk: &[u8; 32],
    space_id: &str,
    channel_id: &str,
    epoch: u64,
    preview_json: &[u8],
    salt: [u8; 32],
    nonce: [u8; 12],
) -> Result<String> {
    let header_len = 4 + 1 + 32 + 12;
    let max_pt = MAX_PREVIEW_CT_BYTES - header_len - 16;
    if preview_json.len() > max_pt {
        return Err(VaultCryptoError::TooLarge("gppv preview"));
    }
    let key = gppv_key(smk, &salt, space_id, channel_id, epoch)?;
    let aad = gppv_aad(space_id, channel_id, epoch)?;
    let mut buf = Zeroizing::new(Vec::with_capacity(preview_json.len() + 16));
    buf.extend_from_slice(preview_json);
    ChaCha20Poly1305::new(&Key::from(*key))
        .encrypt_in_place(&Nonce::from(nonce), &aad, &mut *buf)
        .map_err(|_| VaultCryptoError::CryptoFailed("gppv encrypt"))?;
    let mut raw = Vec::with_capacity(header_len + buf.len());
    raw.extend_from_slice(PREVIEW_MAGIC);
    raw.push(PREVIEW_VERSION);
    raw.extend_from_slice(&salt);
    raw.extend_from_slice(&nonce);
    raw.extend_from_slice(&buf);
    if raw.len() > MAX_PREVIEW_CT_BYTES {
        return Err(VaultCryptoError::TooLarge("gppv sealed preview"));
    }
    Ok(STANDARD.encode(raw))
}

pub fn open_wake_preview(
    smk: &[u8; 32],
    space_id: &str,
    channel_id: &str,
    epoch: u64,
    preview_ct_b64: &str,
) -> Result<Zeroizing<Vec<u8>>> {
    let raw = STANDARD
        .decode(preview_ct_b64)
        .map_err(|_| VaultCryptoError::Malformed("gppv base64"))?;
    if raw.len() < 4 + 1 + 32 + 12 + 16 || raw.len() > MAX_PREVIEW_CT_BYTES {
        return Err(VaultCryptoError::Malformed("gppv length"));
    }
    if &raw[0..4] != PREVIEW_MAGIC || raw[4] != PREVIEW_VERSION {
        return Err(VaultCryptoError::Malformed("gppv magic/version"));
    }
    let salt: [u8; 32] = raw[5..37]
        .try_into()
        .map_err(|_| VaultCryptoError::Malformed("gppv salt"))?;
    let nonce: [u8; 12] = raw[37..49]
        .try_into()
        .map_err(|_| VaultCryptoError::Malformed("gppv nonce"))?;
    let key = gppv_key(smk, &salt, space_id, channel_id, epoch)?;
    let aad = gppv_aad(space_id, channel_id, epoch)?;
    let mut buf = Zeroizing::new(raw[49..].to_vec());
    ChaCha20Poly1305::new(&Key::from(*key))
        .decrypt_in_place(&Nonce::from(nonce), &aad, &mut *buf)
        .map_err(|_| VaultCryptoError::CryptoFailed("gppv decrypt"))?;
    Ok(buf)
}

// ---- Generic Space E2EE JSON Envelope ----

fn derive_space_e2ee_subkey(
    space_key: &[u8; 32],
    domain: &str,
    space_id: &str,
    epoch: u64,
) -> Result<Zeroizing<[u8; 32]>> {
    check_id(space_id, "space_id")?;
    if domain.is_empty() || domain.contains('\0') {
        return Err(VaultCryptoError::InvalidInput("e2ee domain"));
    }
    if epoch == 0 {
        return Err(VaultCryptoError::InvalidInput("e2ee epoch"));
    }
    let info = format!("waylode-e2ee/v1/{domain}/{space_id}/epoch/{epoch}");
    let hk = Hkdf::<Sha256>::new(None, space_key);
    let mut out = Zeroizing::new([0u8; 32]);
    hk.expand(info.as_bytes(), &mut *out)
        .map_err(|_| VaultCryptoError::InvalidInput("hkdf space e2ee"))?;
    Ok(out)
}

fn space_e2ee_aad(domain: &str, space_id: &str, epoch: u64) -> Vec<u8> {
    format!(
        "e2ee_v={E2EE_ENVELOPE_VERSION}\0alg={E2EE_ENVELOPE_ALG}\0domain={domain}\0space_id={space_id}\0epoch={epoch}"
    )
    .into_bytes()
}

pub fn seal_space_e2ee_envelope(
    space_key: &[u8; 32],
    domain: &str,
    space_id: &str,
    epoch: u64,
    plaintext: &[u8],
) -> Result<SealedE2EEEnvelope> {
    let subkey = derive_space_e2ee_subkey(space_key, domain, space_id, epoch)?;
    let aad = space_e2ee_aad(domain, space_id, epoch);
    let mut nonce = [0u8; 12];
    fill_random(&mut nonce)?;
    let mut buf = Zeroizing::new(Vec::with_capacity(plaintext.len() + 16));
    buf.extend_from_slice(plaintext);
    ChaCha20Poly1305::new(&Key::from(*subkey))
        .encrypt_in_place(&Nonce::from(nonce), &aad, &mut *buf)
        .map_err(|_| VaultCryptoError::CryptoFailed("e2ee envelope encrypt"))?;
    Ok(SealedE2EEEnvelope {
        e2ee_v: E2EE_ENVELOPE_VERSION,
        alg: E2EE_ENVELOPE_ALG.to_string(),
        epoch,
        nonce_b64: STANDARD.encode(nonce),
        ciphertext_b64: STANDARD.encode(&*buf),
    })
}

pub fn open_space_e2ee_envelope(
    space_key: &[u8; 32],
    domain: &str,
    space_id: &str,
    env: &SealedE2EEEnvelope,
) -> Result<Zeroizing<Vec<u8>>> {
    if env.e2ee_v != E2EE_ENVELOPE_VERSION {
        return Err(VaultCryptoError::Malformed("unsupported e2ee_v"));
    }
    if env.alg != E2EE_ENVELOPE_ALG {
        return Err(VaultCryptoError::Malformed("unsupported e2ee alg"));
    }
    let subkey = derive_space_e2ee_subkey(space_key, domain, space_id, env.epoch)?;
    let aad = space_e2ee_aad(domain, space_id, env.epoch);
    let nonce_raw = STANDARD
        .decode(&env.nonce_b64)
        .map_err(|_| VaultCryptoError::Malformed("e2ee nonce_b64"))?;
    let nonce: [u8; 12] = nonce_raw
        .as_slice()
        .try_into()
        .map_err(|_| VaultCryptoError::Malformed("e2ee nonce length"))?;
    let ct = STANDARD
        .decode(&env.ciphertext_b64)
        .map_err(|_| VaultCryptoError::Malformed("e2ee ciphertext_b64"))?;
    let mut buf = Zeroizing::new(ct);
    ChaCha20Poly1305::new(&Key::from(*subkey))
        .decrypt_in_place(&Nonce::from(nonce), &aad, &mut *buf)
        .map_err(|_| VaultCryptoError::CryptoFailed("e2ee envelope decrypt"))?;
    Ok(buf)
}

// ---- Killswitch Reason Envelope ----

fn push_u8_prefixed(out: &mut Vec<u8>, s: &str) -> Result<()> {
    let bytes = s.as_bytes();
    let len = u8::try_from(bytes.len())
        .map_err(|_| VaultCryptoError::InvalidInput("u8 field too long"))?;
    out.push(len);
    out.extend_from_slice(bytes);
    Ok(())
}

fn killswitch_reason_info(space_id: &str, epoch: u64) -> Result<Vec<u8>> {
    check_id(space_id, "space_id")?;
    if epoch == 0 {
        return Err(VaultCryptoError::InvalidInput("killswitch epoch"));
    }
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(KILLSWITCH_REASON_INFO);
    push_u8_prefixed(&mut out, space_id)?;
    out.extend_from_slice(&epoch.to_be_bytes());
    Ok(out)
}

fn killswitch_reason_aad(space_id: &str, state: &str, seq: u64, epoch: u64) -> Result<Vec<u8>> {
    check_id(space_id, "space_id")?;
    if state != "paused" && state != "running" {
        return Err(VaultCryptoError::InvalidInput("killswitch state"));
    }
    if seq == 0 || epoch == 0 {
        return Err(VaultCryptoError::InvalidInput("killswitch seq/epoch"));
    }
    let mut out = Vec::with_capacity(80);
    out.extend_from_slice(KILLSWITCH_REASON_AAD);
    push_u8_prefixed(&mut out, space_id)?;
    push_u8_prefixed(&mut out, state)?;
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&epoch.to_be_bytes());
    Ok(out)
}

/// Seals a killswitch reason into `reason_ct_b64` (standard base64 of canonical
/// `SealedE2EEEnvelope` JSON).
pub fn seal_killswitch_reason(
    space_key: &[u8; 32],
    space_id: &str,
    state: &str,
    seq: u64,
    epoch: u64,
    reason: &str,
) -> Result<String> {
    let info = killswitch_reason_info(space_id, epoch)?;
    let aad = killswitch_reason_aad(space_id, state, seq, epoch)?;
    let hk = Hkdf::<Sha256>::new(None, space_key);
    let mut subkey = Zeroizing::new([0u8; 32]);
    hk.expand(&info, &mut *subkey)
        .map_err(|_| VaultCryptoError::InvalidInput("hkdf killswitch reason"))?;
    let mut nonce = [0u8; 12];
    fill_random(&mut nonce)?;
    let mut buf = Zeroizing::new(Vec::with_capacity(reason.len() + 16));
    buf.extend_from_slice(reason.as_bytes());
    ChaCha20Poly1305::new(&Key::from(*subkey))
        .encrypt_in_place(&Nonce::from(nonce), &aad, &mut *buf)
        .map_err(|_| VaultCryptoError::CryptoFailed("killswitch reason encrypt"))?;
    let env = SealedE2EEEnvelope {
        e2ee_v: E2EE_ENVELOPE_VERSION,
        alg: E2EE_ENVELOPE_ALG.to_string(),
        epoch,
        nonce_b64: STANDARD.encode(nonce),
        ciphertext_b64: STANDARD.encode(&*buf),
    };
    let json = serde_json::to_vec(&env)
        .map_err(|_| VaultCryptoError::Malformed("killswitch reason json"))?;
    Ok(STANDARD.encode(json))
}

/// Parses and decrypts `reason_ct_b64` from a verified killswitch record.
pub fn open_killswitch_reason(
    space_key: &[u8; 32],
    space_id: &str,
    state: &str,
    seq: u64,
    reason_ct_b64: &str,
) -> Result<String> {
    let raw = STANDARD
        .decode(reason_ct_b64.trim())
        .map_err(|_| VaultCryptoError::Malformed("reason_ct_b64"))?;
    let env: SealedE2EEEnvelope = serde_json::from_slice(&raw)
        .map_err(|_| VaultCryptoError::Malformed("reason_ct_b64 json"))?;
    if env.e2ee_v != E2EE_ENVELOPE_VERSION || env.alg != E2EE_ENVELOPE_ALG || env.epoch == 0 {
        return Err(VaultCryptoError::Malformed("reason_ct_b64 envelope header"));
    }
    let info = killswitch_reason_info(space_id, env.epoch)?;
    let aad = killswitch_reason_aad(space_id, state, seq, env.epoch)?;
    let hk = Hkdf::<Sha256>::new(None, space_key);
    let mut subkey = Zeroizing::new([0u8; 32]);
    hk.expand(&info, &mut *subkey)
        .map_err(|_| VaultCryptoError::InvalidInput("hkdf killswitch reason"))?;
    let nonce_raw = STANDARD
        .decode(&env.nonce_b64)
        .map_err(|_| VaultCryptoError::Malformed("reason_ct_b64 nonce"))?;
    let nonce: [u8; 12] = nonce_raw
        .as_slice()
        .try_into()
        .map_err(|_| VaultCryptoError::Malformed("reason_ct_b64 nonce len"))?;
    let ct = STANDARD
        .decode(&env.ciphertext_b64)
        .map_err(|_| VaultCryptoError::Malformed("reason_ct_b64 ciphertext"))?;
    let mut buf = Zeroizing::new(ct);
    ChaCha20Poly1305::new(&Key::from(*subkey))
        .decrypt_in_place(&Nonce::from(nonce), &aad, &mut *buf)
        .map_err(|_| VaultCryptoError::CryptoFailed("killswitch reason decrypt"))?;
    String::from_utf8(buf.to_vec()).map_err(|_| VaultCryptoError::Malformed("reason_ct_b64 utf8"))
}
