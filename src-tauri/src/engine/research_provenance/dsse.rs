//! DSSE v1 envelopes and `in-toto` v1 verification statements bound to Git
//! `tree_oid` (Study 004, Requirement 3).
//!
//! Enforces owner decision 10 from [`crate::engine::provenance`]: verification
//! statements bind strictly to the commit's `tree_oid` (never patch-id), so a
//! rewritten commit with a different tree cannot inherit a verification
//! receipt. Uses the existing `ed25519-dalek` v3, `sha2`, `base64`, and
//! `getrandom` dependencies already present in `src-tauri/Cargo.toml`.

use crate::engine::provenance::VerificationNote;
use crate::ipc_error::CommandError;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use zeroize::Zeroize;

/// Standard `in-toto` Statement v1 type URI.
pub const IN_TOTO_STATEMENT_TYPE: &str = "https://in-toto.io/Statement/v1";

/// Standard DSSE payloadType for `in-toto` v1 JSON statements.
pub const DSSE_IN_TOTO_PAYLOAD_TYPE: &str = "application/vnd.in-toto+json";

/// Waylode verification note predicate type URI.
pub const WAYLODE_VERIFICATION_PREDICATE_TYPE: &str =
    "https://waylode.dev/attestations/verification-note/v1";

/// ASN.1 DER SubjectPublicKeyInfo (SPKI) prefix for a 32-byte Ed25519 public key
/// (RFC 8410): `SEQUENCE { SEQUENCE { OID 1.3.101.112 }, BIT STRING (32 bytes) }`.
const ED25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

/// Signing key provenance mode recorded in the attestation predicate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SigningMode {
    /// Ephemeral Ed25519 key generated per attestation (zero manual key management).
    EphemeralEd25519,
    /// Ephemeral Ed25519 key annotated with OIDC identity claims (keyless flow).
    OidcEphemeralEd25519,
    /// Persistent local Ed25519 keypair (baseline comparison mode).
    LocalEd25519,
}

/// Optional OIDC identity metadata bound into an ephemeral signing flow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OidcIdentity {
    pub issuer: String,
    pub subject: String,
}

/// Standard DSSE v1 signature entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DsseSignature {
    pub keyid: String,
    pub sig: String,
}

/// Standard DSSE v1 envelope (`https://github.com/secure-systems-lab/dsse`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DsseEnvelope {
    #[serde(rename = "payloadType")]
    pub payload_type: String,
    pub payload: String,
    pub signatures: Vec<DsseSignature>,
}

/// Standard `in-toto` v1 subject binding an artifact name to one or more digests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InTotoSubject {
    pub name: String,
    pub digest: BTreeMap<String, String>,
}

/// Predicate payload wrapping [`VerificationNote`] with tree binding and signing
/// metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationNotePredicate {
    pub verdict: String,
    pub verified_at: i64,
    pub checked_by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
    pub tree_oid: String,
    pub commit_sha: String,
    pub signing_mode: SigningMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oidc: Option<OidcIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hunk_attribution_digest: Option<String>,
}

/// Standard `in-toto` v1 statement (`https://in-toto.io/Statement/v1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InTotoStatement {
    #[serde(rename = "_type")]
    pub statement_type: String,
    pub subject: Vec<InTotoSubject>,
    #[serde(rename = "predicateType")]
    pub predicate_type: String,
    pub predicate: VerificationNotePredicate,
}

/// Reason a DSSE `in-toto` verification failed (fail-closed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DsseVerifyError {
    InvalidPayloadType(String),
    MissingSignatures,
    InvalidPublicKey(String),
    InvalidBase64(String),
    KeyIdMismatch { expected: String, actual: String },
    InvalidSignature,
    InvalidStatementJson(String),
    InvalidStatementType(String),
    InvalidPredicateType(String),
    MissingSubject,
    TreeOidMismatch { expected: String, actual: String },
    TreeOidDigestMismatch,
    PredicateTreeMismatch { subject: String, predicate: String },
}

impl std::fmt::Display for DsseVerifyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidPayloadType(t) => write!(f, "unexpected DSSE payloadType: {t}"),
            Self::MissingSignatures => write!(f, "DSSE envelope carries no signatures"),
            Self::InvalidPublicKey(e) => write!(f, "invalid Ed25519 public key: {e}"),
            Self::InvalidBase64(e) => write!(f, "invalid base64 encoding: {e}"),
            Self::KeyIdMismatch { expected, actual } => {
                write!(f, "DSSE keyid mismatch: expected {expected}, got {actual}")
            }
            Self::InvalidSignature => write!(f, "DSSE Ed25519 signature verification failed"),
            Self::InvalidStatementJson(e) => write!(f, "invalid in-toto statement JSON: {e}"),
            Self::InvalidStatementType(t) => write!(f, "unexpected in-toto _type: {t}"),
            Self::InvalidPredicateType(t) => write!(f, "unexpected in-toto predicateType: {t}"),
            Self::MissingSubject => write!(f, "in-toto statement has no subject"),
            Self::TreeOidMismatch { expected, actual } => write!(
                f,
                "in-toto subject gitTree mismatch: expected {expected}, got {actual}"
            ),
            Self::TreeOidDigestMismatch => {
                write!(f, "in-toto subject sha256(tree_oid) digest mismatch")
            }
            Self::PredicateTreeMismatch { subject, predicate } => write!(
                f,
                "predicate tree_oid ({predicate}) disagrees with subject gitTree ({subject})"
            ),
        }
    }
}

/// Computes the DSSE v1 Pre-Authentication Encoding (PAE):
/// `PAE(type, body) = "DSSEv1" SP LEN(type) SP type SP LEN(body) SP body`.
pub fn dsse_pae(payload_type: &str, payload: &[u8]) -> Vec<u8> {
    let type_bytes = payload_type.as_bytes();
    let header = format!("DSSEv1 {} ", type_bytes.len());
    let mid = format!(" {} ", payload.len());
    let mut out = Vec::with_capacity(header.len() + type_bytes.len() + mid.len() + payload.len());
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(type_bytes);
    out.extend_from_slice(mid.as_bytes());
    out.extend_from_slice(payload);
    out
}

/// Lowercase hex SHA-256 digest helper.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex_encode(&digest)
}

/// Lowercase hex encoding helper.
pub fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

/// Hex decoding helper.
pub fn hex_decode(hex: &str) -> Result<Vec<u8>, String> {
    let hex = hex.trim();
    if !hex.len().is_multiple_of(2) {
        return Err("odd-length hex string".to_string());
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    let bytes = hex.as_bytes();
    for pair in bytes.as_chunks::<2>().0 {
        let hi = hex_nibble(pair[0]).ok_or_else(|| "invalid hex character".to_string())?;
        let lo = hex_nibble(pair[1]).ok_or_else(|| "invalid hex character".to_string())?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Generates a fresh ephemeral Ed25519 signing key using OS CSPRNG (`getrandom`).
pub fn generate_ephemeral_signing_key() -> Result<SigningKey, CommandError> {
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed)
        .map_err(|e| CommandError::from(format!("CSPRNG unavailable for ephemeral key: {e}")))?;
    let key = SigningKey::from_bytes(&seed);
    seed.zeroize();
    Ok(key)
}

/// Encodes an Ed25519 verifying key as RFC 8410 SPKI DER bytes.
pub fn encode_ed25519_spki_der(key: &VerifyingKey) -> [u8; 44] {
    let mut der = [0u8; 44];
    der[..12].copy_from_slice(&ED25519_SPKI_PREFIX);
    der[12..].copy_from_slice(key.as_bytes());
    der
}

/// Encodes an Ed25519 verifying key as a PEM-armored SPKI public key.
pub fn encode_ed25519_spki_pem(key: &VerifyingKey) -> String {
    let der = encode_ed25519_spki_der(key);
    let b64 = B64.encode(der);
    format!("-----BEGIN PUBLIC KEY-----\n{b64}\n-----END PUBLIC KEY-----\n")
}

/// Decodes a PEM-armored RFC 8410 SPKI Ed25519 public key.
pub fn decode_ed25519_spki_pem(pem: &str) -> Result<VerifyingKey, String> {
    let body: String = pem
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("-----"))
        .collect();
    let der = B64
        .decode(body.as_bytes())
        .map_err(|e| format!("PEM base64 decode failed: {e}"))?;
    if der.len() != 44 || der[..12] != ED25519_SPKI_PREFIX {
        return Err("not a valid Ed25519 SPKI DER key".to_string());
    }
    let mut raw = [0u8; 32];
    raw.copy_from_slice(&der[12..]);
    VerifyingKey::from_bytes(&raw).map_err(|e| format!("invalid Ed25519 point: {e}"))
}

/// Deterministic SHA-256 fingerprint of an Ed25519 SPKI public key.
pub fn key_id_for_verifying_key(key: &VerifyingKey) -> String {
    sha256_hex(&encode_ed25519_spki_der(key))
}

/// Builds an `in-toto` v1 statement binding `note` strictly to `tree_oid`.
pub fn build_verification_statement(
    note: &VerificationNote,
    commit_sha: &str,
    tree_oid: &str,
    signing_mode: SigningMode,
    oidc: Option<OidcIdentity>,
    hunk_attribution_digest: Option<String>,
) -> InTotoStatement {
    let mut digest = BTreeMap::new();
    digest.insert("gitTree".to_string(), tree_oid.to_string());
    digest.insert("sha256".to_string(), sha256_hex(tree_oid.as_bytes()));

    InTotoStatement {
        statement_type: IN_TOTO_STATEMENT_TYPE.to_string(),
        subject: vec![InTotoSubject {
            name: format!("git-tree:{commit_sha}"),
            digest,
        }],
        predicate_type: WAYLODE_VERIFICATION_PREDICATE_TYPE.to_string(),
        predicate: VerificationNotePredicate {
            verdict: note.verdict.clone(),
            verified_at: note.verified_at,
            checked_by: note.checked_by.clone(),
            task_id: note.task_id.clone(),
            details: note.details.clone(),
            tree_oid: tree_oid.to_string(),
            commit_sha: commit_sha.to_string(),
            signing_mode,
            oidc,
            hunk_attribution_digest,
        },
    }
}

/// Wraps an `in-toto` v1 statement in a DSSE v1 envelope signed with `signing_key`.
/// Returns `(envelope, public_key_pem)`.
pub fn sign_statement(
    statement: &InTotoStatement,
    signing_key: &SigningKey,
) -> Result<(DsseEnvelope, String), CommandError> {
    let payload_bytes = serde_json::to_vec(statement)
        .map_err(|e| CommandError::from(format!("failed to serialize in-toto statement: {e}")))?;
    let pae = dsse_pae(DSSE_IN_TOTO_PAYLOAD_TYPE, &payload_bytes);
    let sig: Signature = signing_key.sign(&pae);
    let verifying_key = signing_key.verifying_key();
    let keyid = key_id_for_verifying_key(&verifying_key);
    let envelope = DsseEnvelope {
        payload_type: DSSE_IN_TOTO_PAYLOAD_TYPE.to_string(),
        payload: B64.encode(&payload_bytes),
        signatures: vec![DsseSignature {
            keyid,
            sig: B64.encode(sig.to_bytes()),
        }],
    };
    Ok((envelope, encode_ed25519_spki_pem(&verifying_key)))
}

/// Verifies a DSSE v1 envelope containing an `in-toto` v1 verification statement
/// against `public_key_pem` and `expected_tree_oid`. Fails closed on any mismatch.
pub fn verify_dsse_in_toto(
    envelope: &DsseEnvelope,
    public_key_pem: &str,
    expected_tree_oid: &str,
) -> Result<InTotoStatement, DsseVerifyError> {
    if envelope.payload_type != DSSE_IN_TOTO_PAYLOAD_TYPE {
        return Err(DsseVerifyError::InvalidPayloadType(
            envelope.payload_type.clone(),
        ));
    }
    if envelope.signatures.is_empty() {
        return Err(DsseVerifyError::MissingSignatures);
    }

    let verifying_key =
        decode_ed25519_spki_pem(public_key_pem).map_err(DsseVerifyError::InvalidPublicKey)?;
    let expected_keyid = key_id_for_verifying_key(&verifying_key);

    let payload_bytes = B64
        .decode(envelope.payload.as_bytes())
        .map_err(|e| DsseVerifyError::InvalidBase64(e.to_string()))?;
    let pae = dsse_pae(&envelope.payload_type, &payload_bytes);

    let sig_entry = &envelope.signatures[0];
    if sig_entry.keyid != expected_keyid {
        return Err(DsseVerifyError::KeyIdMismatch {
            expected: expected_keyid,
            actual: sig_entry.keyid.clone(),
        });
    }
    let sig_bytes = B64
        .decode(sig_entry.sig.as_bytes())
        .map_err(|e| DsseVerifyError::InvalidBase64(e.to_string()))?;
    let sig = Signature::from_slice(&sig_bytes).map_err(|_| DsseVerifyError::InvalidSignature)?;
    verifying_key
        .verify(&pae, &sig)
        .map_err(|_| DsseVerifyError::InvalidSignature)?;

    let statement: InTotoStatement = serde_json::from_slice(&payload_bytes)
        .map_err(|e| DsseVerifyError::InvalidStatementJson(e.to_string()))?;

    if statement.statement_type != IN_TOTO_STATEMENT_TYPE {
        return Err(DsseVerifyError::InvalidStatementType(
            statement.statement_type,
        ));
    }
    if statement.predicate_type != WAYLODE_VERIFICATION_PREDICATE_TYPE {
        return Err(DsseVerifyError::InvalidPredicateType(
            statement.predicate_type,
        ));
    }
    let subject = statement
        .subject
        .first()
        .ok_or(DsseVerifyError::MissingSubject)?;
    let subject_tree = subject
        .digest
        .get("gitTree")
        .map(String::as_str)
        .unwrap_or("");
    if subject_tree != expected_tree_oid {
        return Err(DsseVerifyError::TreeOidMismatch {
            expected: expected_tree_oid.to_string(),
            actual: subject_tree.to_string(),
        });
    }
    let expected_sha256 = sha256_hex(expected_tree_oid.as_bytes());
    if subject.digest.get("sha256").map(String::as_str) != Some(expected_sha256.as_str()) {
        return Err(DsseVerifyError::TreeOidDigestMismatch);
    }
    if statement.predicate.tree_oid != expected_tree_oid {
        return Err(DsseVerifyError::PredicateTreeMismatch {
            subject: subject_tree.to_string(),
            predicate: statement.predicate.tree_oid,
        });
    }

    Ok(statement)
}
