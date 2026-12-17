//! Ed25519-signed Space roster manifest (`manifest/roster.json`) signing,
//! verification, and assignee validation.
//!
//! Every Team Space roster mutation signs a canonical JSON payload with an
//! admin's Ed25519 identity key. Task commits and backlog sync verify the
//! manifest signature against pinned admin identity keys before trusting
//! assignees.

use super::state::{
    decode_verifying_key, encode_verifying_key, is_valid_id, verifying_key_fingerprint,
};
use super::types::{RosterMember, SignedRosterManifest, SpaceRole};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const ROSTER_SCHEMA_VERSION: u32 = 1;
const ROSTER_SIGN_DOMAIN: &[u8] = b"waylode-space-roster-v1\0";
const INVITE_SIGN_DOMAIN: &[u8] = b"waylode-space-invite-v1\0";
pub const SIGNED_INVITE_PREFIX: &str = "wli1.";

#[derive(Serialize)]
struct CanonicalRosterPayload<'a> {
    schema_version: u32,
    space_id: &'a str,
    space_name: &'a str,
    version: u64,
    updated_at: &'a str,
    signer_account: &'a str,
    signer_public_key_b64: &'a str,
    members: &'a [RosterMember],
}

fn canonical_signing_bytes(
    schema_version: u32,
    space_id: &str,
    space_name: &str,
    version: u64,
    updated_at: &str,
    signer_account: &str,
    signer_public_key_b64: &str,
    members: &[RosterMember],
) -> Result<Vec<u8>, String> {
    let payload = CanonicalRosterPayload {
        schema_version,
        space_id,
        space_name,
        version,
        updated_at,
        signer_account,
        signer_public_key_b64,
        members,
    };
    let json = serde_json::to_vec(&payload)
        .map_err(|e| format!("failed to serialize canonical roster payload: {e}"))?;
    let mut out = Vec::with_capacity(ROSTER_SIGN_DOMAIN.len() + json.len());
    out.extend_from_slice(ROSTER_SIGN_DOMAIN);
    out.extend_from_slice(&json);
    Ok(out)
}

/// Signs a Space roster manifest using an admin's Ed25519 signing key.
/// Members are sorted deterministically by `account` before signing so every
/// commit produces a clean, stable diff.
pub fn sign_roster_manifest(
    space_id: &str,
    space_name: &str,
    version: u64,
    updated_at: &str,
    signer_account: &str,
    mut members: Vec<RosterMember>,
    signing_key: &SigningKey,
) -> Result<SignedRosterManifest, String> {
    members.sort_by(|a, b| a.account.cmp(&b.account));
    let signer_public_key_b64 = encode_verifying_key(&signing_key.verifying_key());
    let msg = canonical_signing_bytes(
        ROSTER_SCHEMA_VERSION,
        space_id,
        space_name,
        version,
        updated_at,
        signer_account,
        &signer_public_key_b64,
        &members,
    )?;
    let sig: Signature = signing_key.sign(&msg);
    Ok(SignedRosterManifest {
        schema_version: ROSTER_SCHEMA_VERSION,
        space_id: space_id.to_string(),
        space_name: space_name.to_string(),
        version,
        updated_at: updated_at.to_string(),
        signer_account: signer_account.to_string(),
        signer_public_key_b64,
        members,
        signature_b64: STANDARD.encode(sig.to_bytes()),
    })
}

/// Result of verifying a [`SignedRosterManifest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RosterVerification {
    Verified {
        signer_account: String,
        signer_fingerprint: String,
    },
    Invalid(String),
}

impl RosterVerification {
    pub fn is_verified(&self) -> bool {
        matches!(self, Self::Verified { .. })
    }
}

/// Verifies a [`SignedRosterManifest`]'s structure, signer authority, pinned
/// admin public key (when `pinned_identities` is non-empty), and Ed25519
/// signature.
pub fn verify_roster_manifest(
    manifest: &SignedRosterManifest,
    expected_space_id: &str,
    pinned_identities: &BTreeMap<String, String>,
) -> RosterVerification {
    if manifest.schema_version != ROSTER_SCHEMA_VERSION {
        return RosterVerification::Invalid(format!(
            "unsupported roster manifest schema_version {}",
            manifest.schema_version
        ));
    }
    if manifest.space_id != expected_space_id {
        return RosterVerification::Invalid(format!(
            "roster manifest space_id '{}' does not match expected '{}'",
            manifest.space_id, expected_space_id
        ));
    }
    let Some(signer_member) = manifest
        .members
        .iter()
        .find(|m| m.account == manifest.signer_account)
    else {
        return RosterVerification::Invalid(format!(
            "roster signer '{}' is not listed in the manifest members",
            manifest.signer_account
        ));
    };
    let Some(signer_role) = SpaceRole::parse(&signer_member.role) else {
        return RosterVerification::Invalid(format!(
            "roster signer '{}' has unknown role '{}'",
            manifest.signer_account, signer_member.role
        ));
    };
    if !signer_role.can_admin() {
        return RosterVerification::Invalid(format!(
            "roster signer '{}' has role '{}' without admin authority",
            manifest.signer_account, signer_member.role
        ));
    }

    let verifying_key: VerifyingKey = match decode_verifying_key(&manifest.signer_public_key_b64) {
        Ok(k) => k,
        Err(e) => return RosterVerification::Invalid(format!("invalid signer public key: {e}")),
    };

    if !pinned_identities.is_empty() {
        let Some(pinned_b64) = pinned_identities.get(&manifest.signer_account) else {
            return RosterVerification::Invalid(format!(
                "roster signer '{}' is not in pinned admin identities",
                manifest.signer_account
            ));
        };
        let Ok(pinned_key) = decode_verifying_key(pinned_b64) else {
            return RosterVerification::Invalid(
                "pinned admin public key could not be decoded".to_string(),
            );
        };
        if pinned_key != verifying_key {
            return RosterVerification::Invalid(format!(
                "roster signer '{}' public key does not match pinned admin identity",
                manifest.signer_account
            ));
        }
    }

    let sig_bytes = match STANDARD.decode(manifest.signature_b64.trim()) {
        Ok(b) => b,
        Err(_) => {
            return RosterVerification::Invalid("invalid base64 roster signature".to_string())
        }
    };
    let sig_arr: [u8; 64] = match sig_bytes.try_into() {
        Ok(a) => a,
        Err(_) => {
            return RosterVerification::Invalid("Ed25519 signature must be 64 bytes".to_string())
        }
    };
    let signature = Signature::from_bytes(&sig_arr);

    let msg = match canonical_signing_bytes(
        manifest.schema_version,
        &manifest.space_id,
        &manifest.space_name,
        manifest.version,
        &manifest.updated_at,
        &manifest.signer_account,
        &manifest.signer_public_key_b64,
        &manifest.members,
    ) {
        Ok(m) => m,
        Err(e) => return RosterVerification::Invalid(e),
    };

    if verifying_key.verify(&msg, &signature).is_err() {
        return RosterVerification::Invalid("roster manifest Ed25519 signature failed".to_string());
    }

    RosterVerification::Verified {
        signer_account: manifest.signer_account.clone(),
        signer_fingerprint: verifying_key_fingerprint(&verifying_key),
    }
}

/// Validates whether `assignee` is a recognized member of the verified Space
/// roster manifest. Returns `Ok(())` when `assignee` is `None` or matches a
/// roster member's canonical `account`.
pub fn validate_assignee_against_roster(
    assignee: Option<&str>,
    manifest: &SignedRosterManifest,
    expected_space_id: &str,
    pinned_identities: &BTreeMap<String, String>,
) -> Result<(), String> {
    if let RosterVerification::Invalid(reason) =
        verify_roster_manifest(manifest, expected_space_id, pinned_identities)
    {
        return Err(format!(
            "Space roster manifest verification failed: {reason}"
        ));
    }
    let Some(target) = assignee else {
        return Ok(());
    };
    if manifest.members.iter().any(|m| m.account == target) {
        Ok(())
    } else {
        Err(format!(
            "Assignee '{target}' is not a verified member of Space '{expected_space_id}'"
        ))
    }
}

/// Self-contained payload carried inside an offline `wli1.` invite token so a
/// separate Waylode installation can verify and join a Space without a relay.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedInvitePayload {
    pub v: u32,
    pub id: String,
    pub space_id: String,
    pub space_name: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_account: Option<String>,
    pub created_by: String,
    pub admin_public_key_b64: String,
    pub created_at: i64,
    pub expires_at: i64,
}

/// Signs and encodes a [`SignedInvitePayload`] as `wli1.<payload_b64u>.<sig_b64u>`.
pub fn encode_signed_invite(
    payload: &SignedInvitePayload,
    signing_key: &SigningKey,
) -> Result<String, String> {
    let json = serde_json::to_vec(payload)
        .map_err(|e| format!("failed to serialize invite payload: {e}"))?;
    let mut msg = Vec::with_capacity(INVITE_SIGN_DOMAIN.len() + json.len());
    msg.extend_from_slice(INVITE_SIGN_DOMAIN);
    msg.extend_from_slice(&json);
    let sig: Signature = signing_key.sign(&msg);
    Ok(format!(
        "{SIGNED_INVITE_PREFIX}{}.{}",
        URL_SAFE_NO_PAD.encode(&json),
        URL_SAFE_NO_PAD.encode(sig.to_bytes())
    ))
}

/// Decodes and cryptographically verifies a `wli1.<payload>.<sig>` offline
/// invite token, returning the verified payload and the admin's SHA-256 key
/// fingerprint.
pub fn decode_and_verify_signed_invite(
    token: &str,
) -> Result<(SignedInvitePayload, String), String> {
    let rest = token
        .strip_prefix(SIGNED_INVITE_PREFIX)
        .ok_or_else(|| "Not a signed offline invite token".to_string())?;
    let (payload_b64, sig_b64) = rest
        .split_once('.')
        .ok_or_else(|| "Malformed signed invite token".to_string())?;
    if sig_b64.contains('.') {
        return Err("Malformed signed invite token".to_string());
    }
    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .map_err(|_| "Invalid base64 payload in signed invite token".to_string())?;
    let sig_bytes = URL_SAFE_NO_PAD
        .decode(sig_b64)
        .map_err(|_| "Invalid base64 signature in signed invite token".to_string())?;
    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| "Invalid Ed25519 signature length in invite token".to_string())?;
    let signature = Signature::from_bytes(&sig_arr);

    let payload: SignedInvitePayload = serde_json::from_slice(&payload_bytes)
        .map_err(|e| format!("Malformed invite token payload: {e}"))?;
    if payload.v != 1 {
        return Err(format!("Unsupported invite token version {}", payload.v));
    }
    if !is_valid_id(&payload.space_id) {
        return Err("Invite token contains an invalid space_id".to_string());
    }
    if SpaceRole::parse(&payload.role).is_none() {
        return Err(format!(
            "Invite token contains an invalid role '{}'",
            payload.role
        ));
    }

    let admin_key = decode_verifying_key(&payload.admin_public_key_b64)?;
    let mut msg = Vec::with_capacity(INVITE_SIGN_DOMAIN.len() + payload_bytes.len());
    msg.extend_from_slice(INVITE_SIGN_DOMAIN);
    msg.extend_from_slice(&payload_bytes);
    admin_key
        .verify(&msg, &signature)
        .map_err(|_| "Invite token Ed25519 signature verification failed".to_string())?;

    let computed_fp = verifying_key_fingerprint(&admin_key);
    Ok((payload, computed_fp))
}

/// Extracts `(code, admin_fp)` whether the caller pasted a raw invite code or a
/// full `waylode://space/join?code=...&admin_fp=...` URI.
pub fn parse_invite_input(
    raw_code: &str,
    explicit_admin_fp: Option<&str>,
) -> (String, Option<String>) {
    let trimmed = raw_code.trim();
    let mut parsed_code = trimmed.to_string();
    let mut parsed_fp = explicit_admin_fp
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if trimmed.starts_with("waylode://") {
        if let Ok(url) = url::Url::parse(trimmed) {
            for (k, v) in url.query_pairs() {
                if k == "code" && !v.trim().is_empty() {
                    parsed_code = v.trim().to_string();
                } else if k == "admin_fp" && parsed_fp.is_none() && !v.trim().is_empty() {
                    parsed_fp = Some(v.trim().to_string());
                }
            }
        }
    }
    (parsed_code, parsed_fp)
}
