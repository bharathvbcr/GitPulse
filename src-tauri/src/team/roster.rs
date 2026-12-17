//! Ed25519-signed Space roster manifest (`manifest/roster.json`) signing,
//! verification, and assignee validation.
//!
//! Every Team Space roster mutation signs a canonical JSON payload with an
//! admin's Ed25519 identity key. Task commits and backlog sync verify the
//! manifest signature against pinned admin identity keys before trusting
//! assignees.

use super::state::{decode_verifying_key, encode_verifying_key, verifying_key_fingerprint};
use super::types::{RosterMember, SignedRosterManifest, SpaceRole};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::Serialize;
use std::collections::BTreeMap;

pub const ROSTER_SCHEMA_VERSION: u32 = 1;
const ROSTER_SIGN_DOMAIN: &[u8] = b"waylode-space-roster-v1\0";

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
