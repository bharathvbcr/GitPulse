//! Sigstore Rekor transparency log client and offline RFC 6962 inclusion proof
//! verifier (Study 004, Requirement 4).
//!
//! # Privacy Protection
//!
//! Never transmits source code, file paths, commit messages, or prompts to
//! Rekor. Only a `hashedrekord` v0.0.1 entry containing the opaque SHA-256
//! digest of the canonical DSSE envelope bytes, an Ed25519 signature over the
//! envelope digest, and the Ed25519 SPKI PEM public key is submitted.
//!
//! # Offline Resilience & TLS
//!
//! Uses `reqwest` with Waylode's existing `rustls` ring provider
//! ([`crate::remote::tunnel::relay_tls_client_config`]) and strict connect /
//! request timeouts. When Rekor is unreachable, times out, or returns an error,
//! [`submit_or_fallback`] records an `unanchored_local_only` bundle so local
//! commits never fail or stall, while verification fails closed whenever Rekor
//! anchoring is required.

use super::dsse::{
    dsse_pae, encode_ed25519_spki_pem, hex_decode, hex_encode, sha256_hex, verify_dsse_in_toto,
    DsseEnvelope, InTotoStatement,
};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use ed25519_dalek::{Signer, SigningKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::time::Duration;
use url::Url;

/// Default Sigstore Rekor transparency log base URL.
pub const DEFAULT_REKOR_URL: &str = "https://rekor.sigstore.dev";

/// Public Sigstore staging Rekor transparency log base URL (for research evaluation).
pub const STAGING_REKOR_URL: &str = "https://rekor.sigstage.dev";

/// Optional environment variable overriding the Rekor base URL.
pub const REKOR_URL_ENV: &str = "WAYLODE_REKOR_URL";

/// Default strict TCP/TLS connect timeout for Rekor submissions.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_millis(1_500);

/// Default strict end-to-end HTTP timeout for Rekor submissions.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_millis(3_000);

/// Maximum tolerated clock skew between `VerificationNote::verified_at` and
/// Rekor's `integratedTime` before a receipt is rejected as backdated/future-dated.
pub const DEFAULT_MAX_TIMESTAMP_SKEW_SECS: i64 = 300;

/// Anchoring status of an [`AttestationBundle`] stored under
/// `refs/notes/waylode/attestation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttestationStatus {
    /// DSSE `in-toto` statement is signed and anchored with a Rekor inclusion proof.
    Anchored,
    /// DSSE `in-toto` statement is signed locally, but Rekor was unreachable or skipped.
    UnanchoredLocalOnly,
}

/// RFC 6962 Merkle tree inclusion proof returned by Rekor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RekorInclusionProof {
    pub log_index: u64,
    pub root_hash: String,
    pub tree_size: u64,
    pub hashes: Vec<String>,
    pub checkpoint: String,
}

/// Self-contained Rekor transparency log entry bundle stored for offline
/// verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RekorEntryBundle {
    pub rekor_url: String,
    pub entry_uuid: String,
    pub log_id: String,
    pub log_index: u64,
    pub integrated_time: i64,
    pub body_b64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_entry_timestamp_b64: Option<String>,
    pub inclusion_proof: RekorInclusionProof,
}

/// Complete attestation bundle persisted in `refs/notes/waylode/attestation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttestationBundle {
    pub schema_version: u32,
    pub status: AttestationStatus,
    pub dsse: DsseEnvelope,
    pub public_key_pem: String,
    pub envelope_sha256: String,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rekor: Option<RekorEntryBundle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_error: Option<String>,
}

/// Rekor submission configuration.
#[derive(Debug, Clone)]
pub struct RekorConfig {
    pub base_url: String,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
    pub offline: bool,
    /// Allow plain `http://127.0.0.1` / `http://localhost` for hermetic local mock tests.
    pub allow_loopback_http: bool,
}

impl Default for RekorConfig {
    fn default() -> Self {
        let base_url = std::env::var(REKOR_URL_ENV)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_REKOR_URL.to_string());
        Self {
            base_url,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            offline: false,
            allow_loopback_http: false,
        }
    }
}

/// Outcome of verifying an [`AttestationBundle`] offline against a Git commit's
/// `tree_oid`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum VerificationOutcome {
    /// DSSE signature, `in-toto` tree_oid subject, Rekor entry hash binding,
    /// timestamp consistency, checkpoint root, and RFC 6962 inclusion proof all passed.
    VerifiedAnchored {
        verdict: String,
        tree_oid: String,
        log_index: u64,
        integrated_time: i64,
        checked_by: String,
    },
    /// DSSE signature and `in-toto` tree_oid subject passed, but no Rekor
    /// anchoring proof is present (`require_rekor == false`).
    UnanchoredLocalOnly {
        verdict: String,
        tree_oid: String,
        checked_by: String,
        anchor_error: Option<String>,
    },
    /// Verification failed closed for the stated reason.
    Invalid { reason: String },
}

impl VerificationOutcome {
    pub fn is_valid(&self) -> bool {
        !matches!(self, Self::Invalid { .. })
    }

    pub fn status_label(&self) -> &'static str {
        match self {
            Self::VerifiedAnchored { .. } => "verified_anchored",
            Self::UnanchoredLocalOnly { .. } => "unanchored_local_only",
            Self::Invalid { .. } => "invalid",
        }
    }
}

/// Privacy-preserving `hashedrekord` v0.0.1 request payload.
/// Contains ONLY the SHA-256 digest of the canonical DSSE envelope, signature,
/// and SPKI public key — never source code, file paths, or prompts.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HashedRekordRequest {
    pub api_version: String,
    pub kind: String,
    pub spec: HashedRekordSpec,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HashedRekordSpec {
    pub data: HashedRekordData,
    pub signature: HashedRekordSignature,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HashedRekordData {
    pub hash: HashedRekordHash,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HashedRekordHash {
    pub algorithm: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HashedRekordSignature {
    pub content: String,
    pub public_key: HashedRekordPublicKey,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HashedRekordPublicKey {
    pub content: String,
}

/// Wire shape of a Rekor `/api/v1/log/entries` response entry.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RekorWireEntry {
    body: String,
    integrated_time: i64,
    #[serde(rename = "logID")]
    log_id: String,
    log_index: u64,
    verification: Option<RekorWireVerification>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RekorWireVerification {
    signed_entry_timestamp: Option<String>,
    inclusion_proof: Option<RekorInclusionProof>,
}

/// Canonical JSON bytes of a DSSE envelope, used as the hashed artifact for Rekor.
pub fn canonical_dsse_bytes(envelope: &DsseEnvelope) -> Result<Vec<u8>, String> {
    serde_json::to_vec(envelope).map_err(|e| format!("failed to serialize DSSE envelope: {e}"))
}

/// Payload type for the privacy-preserving digest-only DSSE entry submitted to Rekor.
pub const REKOR_DIGEST_PAYLOAD_TYPE: &str = "application/vnd.waylode.receipt-digest+json";

/// Privacy-preserving Rekor `dsse` v0.0.1 request payload wrapping ONLY the
/// opaque SHA-256 digest of the canonical `in-toto` DSSE envelope.
///
/// Why `dsse` v0.0.1 over a digest-only payload instead of `hashedrekord`:
/// Sigstore Rekor's `hashedrekord` v0.0.1 requires RFC 8032 `Ed25519ph`
/// (SHA-512 pre-hashed) for Ed25519 keys, whereas `dsse` v0.0.1 verifies pure
/// Ed25519 directly using `ed25519-dalek` with zero new dependencies. Because
/// the inner payload is strictly `{"sha256":"<64-char-hex>"}`, zero source
/// code, file paths, commit messages, or prompts are ever transmitted to Rekor.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RekorDsseRequest {
    pub api_version: String,
    pub kind: String,
    pub spec: RekorDsseSpec,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RekorDsseSpec {
    pub proposed_content: RekorDsseProposedContent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RekorDsseProposedContent {
    pub envelope: String,
    pub verifiers: Vec<String>,
}

/// Canonical JSON bytes of the opaque digest payload logged in Rekor.
pub fn digest_only_payload_bytes(envelope_sha256: &str) -> Vec<u8> {
    format!("{{\"sha256\":\"{envelope_sha256}\"}}").into_bytes()
}

/// Builds a privacy-preserving Rekor `dsse` v0.0.1 request containing ONLY the
/// opaque SHA-256 digest of `envelope_bytes`, a pure Ed25519 DSSE signature,
/// and the Ed25519 SPKI PEM public key.
///
/// No source code, file paths, or prompts are ever included.
pub fn build_hashedrekord_request(
    envelope_bytes: &[u8],
    signing_key: &SigningKey,
) -> RekorDsseRequest {
    let envelope_sha256 = sha256_hex(envelope_bytes);
    let payload_bytes = digest_only_payload_bytes(&envelope_sha256);
    let pae = dsse_pae(REKOR_DIGEST_PAYLOAD_TYPE, &payload_bytes);
    let sig = signing_key.sign(&pae);
    let pubkey_pem = encode_ed25519_spki_pem(&signing_key.verifying_key());

    let inner_envelope = serde_json::json!({
        "payloadType": REKOR_DIGEST_PAYLOAD_TYPE,
        "payload": B64.encode(&payload_bytes),
        "signatures": [{
            "sig": B64.encode(sig.to_bytes()),
        }]
    })
    .to_string();

    RekorDsseRequest {
        api_version: "0.0.1".to_string(),
        kind: "dsse".to_string(),
        spec: RekorDsseSpec {
            proposed_content: RekorDsseProposedContent {
                envelope: inner_envelope,
                verifiers: vec![B64.encode(pubkey_pem.as_bytes())],
            },
        },
    }
}

/// Validates and builds the `reqwest` HTTP client using Waylode's existing
/// `rustls` ring provider configuration.
fn build_rekor_http_client(cfg: &RekorConfig) -> Result<(reqwest::Client, Url), String> {
    let base = Url::parse(&cfg.base_url).map_err(|e| format!("invalid Rekor URL: {e}"))?;
    let is_loopback = matches!(base.host_str(), Some("127.0.0.1" | "localhost" | "::1"));
    match base.scheme() {
        "https" => {}
        "http" if cfg.allow_loopback_http && is_loopback => {}
        scheme => {
            return Err(format!(
                "refusing non-HTTPS Rekor URL scheme {scheme:?} (loopback HTTP allowed only in test mode)"
            ));
        }
    }

    let entries_url = base
        .join("api/v1/log/entries")
        .map_err(|e| format!("failed to join Rekor entries URL: {e}"))?;

    let tls = crate::remote::tunnel::relay_tls_client_config()
        .map_err(|e| format!("failed to configure rustls ring TLS: {e}"))?;

    let mut builder = reqwest::Client::builder()
        .use_preconfigured_tls(rustls::ClientConfig::clone(&tls))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(cfg.connect_timeout)
        .timeout(cfg.request_timeout)
        .user_agent(concat!(
            "Waylode-Research-Provenance/",
            env!("CARGO_PKG_VERSION")
        ));

    if base.scheme() == "https" {
        builder = builder.https_only(true);
    }

    let client = builder
        .build()
        .map_err(|e| format!("failed to build Rekor HTTP client: {e}"))?;
    Ok((client, entries_url))
}

/// Submits a `hashedrekord` entry to Rekor, returning the resulting
/// [`RekorEntryBundle`] or an error string.
pub fn submit_to_rekor(
    envelope_bytes: &[u8],
    signing_key: &SigningKey,
    cfg: &RekorConfig,
) -> Result<RekorEntryBundle, String> {
    if cfg.offline {
        return Err("offline mode enabled".to_string());
    }
    let (client, url) = build_rekor_http_client(cfg)?;
    let req_body = build_hashedrekord_request(envelope_bytes, signing_key);
    let body_json =
        serde_json::to_vec(&req_body).map_err(|e| format!("serialize hashedrekord: {e}"))?;

    let run = async move {
        let resp = client
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(reqwest::header::ACCEPT, "application/json")
            .body(body_json)
            .send()
            .await
            .map_err(|e| format!("Rekor HTTP request failed: {e}"))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("failed reading Rekor response body: {e}"))?;
        if !status.is_success() {
            let preview: String = text.chars().take(240).collect();
            return Err(format!(
                "Rekor returned HTTP {}: {}",
                status.as_u16(),
                preview
            ));
        }
        parse_rekor_response(&cfg.base_url, &text)
    };

    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        tokio::task::block_in_place(|| handle.block_on(run))
    } else {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("failed to create tokio runtime: {e}"))?;
        rt.block_on(run)
    }
}

/// Parses a Rekor `/api/v1/log/entries` JSON response map (`{ "<uuid>": { ... } }`).
pub fn parse_rekor_response(rekor_url: &str, body: &str) -> Result<RekorEntryBundle, String> {
    let entries: BTreeMap<String, RekorWireEntry> =
        serde_json::from_str(body).map_err(|e| format!("invalid Rekor JSON response: {e}"))?;
    let (entry_uuid, entry) = entries
        .into_iter()
        .next()
        .ok_or_else(|| "Rekor response contained no log entries".to_string())?;
    let verification = entry
        .verification
        .ok_or_else(|| "Rekor entry missing verification object".to_string())?;
    let inclusion_proof = verification
        .inclusion_proof
        .ok_or_else(|| "Rekor entry missing inclusionProof".to_string())?;
    Ok(RekorEntryBundle {
        rekor_url: rekor_url.to_string(),
        entry_uuid,
        log_id: entry.log_id,
        log_index: entry.log_index,
        integrated_time: entry.integrated_time,
        body_b64: entry.body,
        signed_entry_timestamp_b64: verification.signed_entry_timestamp,
        inclusion_proof,
    })
}

/// Creates an [`AttestationBundle`], attempting Rekor anchoring and gracefully
/// degrading to [`AttestationStatus::UnanchoredLocalOnly`] if Rekor is
/// unreachable, times out, or fails.
pub fn create_attestation_bundle(
    envelope: DsseEnvelope,
    public_key_pem: String,
    signing_key: &SigningKey,
    created_at: i64,
    cfg: &RekorConfig,
) -> Result<AttestationBundle, String> {
    let envelope_bytes = canonical_dsse_bytes(&envelope)?;
    let envelope_sha256 = sha256_hex(&envelope_bytes);

    match submit_to_rekor(&envelope_bytes, signing_key, cfg) {
        Ok(rekor) => Ok(AttestationBundle {
            schema_version: 1,
            status: AttestationStatus::Anchored,
            dsse: envelope,
            public_key_pem,
            envelope_sha256,
            created_at,
            rekor: Some(rekor),
            anchor_error: None,
        }),
        Err(err) => Ok(AttestationBundle {
            schema_version: 1,
            status: AttestationStatus::UnanchoredLocalOnly,
            dsse: envelope,
            public_key_pem,
            envelope_sha256,
            created_at,
            rekor: None,
            anchor_error: Some(err),
        }),
    }
}

/// Computes an RFC 6962 leaf hash: `SHA256(0x00 || leaf_data)`.
pub fn rfc6962_leaf_hash(leaf_data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update([0x00]);
    h.update(leaf_data);
    h.finalize().into()
}

/// Computes an RFC 6962 interior node hash: `SHA256(0x01 || left || right)`.
pub fn rfc6962_node_hash(left: &[u8; 32], right: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update([0x01]);
    h.update(left);
    h.update(right);
    h.finalize().into()
}

/// Verifies an RFC 6962 / Trillian Merkle tree inclusion proof offline.
pub fn verify_rfc6962_inclusion_proof(
    leaf_data: &[u8],
    log_index: u64,
    tree_size: u64,
    hashes: &[String],
    expected_root_hex: &str,
) -> Result<(), String> {
    if tree_size == 0 || log_index >= tree_size {
        return Err(format!(
            "invalid Merkle coordinates: log_index={log_index}, tree_size={tree_size}"
        ));
    }
    let expected_root =
        hex_decode(expected_root_hex).map_err(|e| format!("invalid expected rootHash hex: {e}"))?;
    if expected_root.len() != 32 {
        return Err(format!(
            "expected rootHash must be 32 bytes, got {}",
            expected_root.len()
        ));
    }

    let mut hash = rfc6962_leaf_hash(leaf_data);
    let mut idx = log_index;
    let mut last = tree_size - 1;

    for (step, sibling_hex) in hashes.iter().enumerate() {
        if last == 0 {
            return Err(format!(
                "inclusion proof contains excess hash at step {step}"
            ));
        }
        let sibling_vec = hex_decode(sibling_hex)
            .map_err(|e| format!("invalid proof hash hex at step {step}: {e}"))?;
        let sibling: [u8; 32] = sibling_vec
            .try_into()
            .map_err(|_| format!("proof hash at step {step} is not 32 bytes"))?;

        if (idx & 1) == 1 || idx == last {
            hash = rfc6962_node_hash(&sibling, &hash);
            while (idx & 1) == 0 && idx != 0 {
                idx >>= 1;
                last >>= 1;
            }
        } else {
            hash = rfc6962_node_hash(&hash, &sibling);
        }
        idx >>= 1;
        last >>= 1;
    }

    if last != 0 {
        return Err("inclusion proof truncated before reaching tree root".to_string());
    }
    if hash.as_slice() != expected_root.as_slice() {
        return Err(format!(
            "Merkle inclusion proof root mismatch: computed {}, expected {}",
            hex_encode(&hash),
            expected_root_hex.to_lowercase()
        ));
    }
    Ok(())
}

/// Parses a signed-note Rekor checkpoint body and validates that its tree size
/// and base64 root hash match `proof`.
pub fn verify_checkpoint_matches_proof(proof: &RekorInclusionProof) -> Result<(), String> {
    let lines: Vec<&str> = proof.checkpoint.lines().collect();
    if lines.len() < 3 {
        return Err("Rekor checkpoint has fewer than 3 lines".to_string());
    }
    let cp_size: u64 = lines[1]
        .trim()
        .parse()
        .map_err(|_| format!("invalid checkpoint tree size: {:?}", lines[1]))?;
    if cp_size != proof.tree_size {
        return Err(format!(
            "checkpoint tree size ({cp_size}) disagrees with inclusion proof ({})",
            proof.tree_size
        ));
    }
    let cp_root = B64
        .decode(lines[2].trim().as_bytes())
        .map_err(|e| format!("invalid checkpoint base64 root hash: {e}"))?;
    let proof_root =
        hex_decode(&proof.root_hash).map_err(|e| format!("invalid proof rootHash hex: {e}"))?;
    if cp_root != proof_root {
        return Err("checkpoint root hash disagrees with inclusion proof rootHash".to_string());
    }
    Ok(())
}

/// Verifies an [`AttestationBundle`] offline against `expected_tree_oid`.
///
/// Checks:
/// 1. DSSE envelope Ed25519 signature, PAE, `in-toto` v1 structure, and
///    `subject[0].digest.gitTree == expected_tree_oid`.
/// 2. `bundle.envelope_sha256 == SHA256(canonical_dsse_bytes)`.
/// 3. If anchored (or `require_rekor == true`):
///    - Presence of `rekor` bundle (fails closed if missing when `require_rekor == true`).
///    - `rekor.body_b64` decodes to a `hashedrekord` whose `spec.data.hash.value`
///      equals `SHA256(canonical_dsse_bytes)`.
///    - Timestamp consistency: `|statement.predicate.verified_at - rekor.integrated_time| <= max_skew_secs`.
///    - Checkpoint tree size and root hash match `inclusion_proof`.
///    - RFC 6962 Merkle inclusion proof hashes `body_bytes` to `inclusion_proof.root_hash`.
pub fn verify_attestation_bundle(
    bundle: &AttestationBundle,
    expected_tree_oid: &str,
    require_rekor: bool,
    max_skew_secs: i64,
) -> VerificationOutcome {
    let statement: InTotoStatement =
        match verify_dsse_in_toto(&bundle.dsse, &bundle.public_key_pem, expected_tree_oid) {
            Ok(s) => s,
            Err(e) => {
                return VerificationOutcome::Invalid {
                    reason: e.to_string(),
                };
            }
        };

    let envelope_bytes = match canonical_dsse_bytes(&bundle.dsse) {
        Ok(b) => b,
        Err(e) => return VerificationOutcome::Invalid { reason: e },
    };
    let actual_envelope_sha256 = sha256_hex(&envelope_bytes);
    if bundle.envelope_sha256 != actual_envelope_sha256 {
        return VerificationOutcome::Invalid {
            reason: format!(
                "bundle envelope_sha256 mismatch: recorded {}, computed {}",
                bundle.envelope_sha256, actual_envelope_sha256
            ),
        };
    }

    match (&bundle.status, &bundle.rekor) {
        (AttestationStatus::UnanchoredLocalOnly, None) => {
            if require_rekor {
                VerificationOutcome::Invalid {
                    reason: "attestation bundle is unanchored_local_only but Rekor anchoring is required".to_string(),
                }
            } else {
                VerificationOutcome::UnanchoredLocalOnly {
                    verdict: statement.predicate.verdict,
                    tree_oid: statement.predicate.tree_oid,
                    checked_by: statement.predicate.checked_by,
                    anchor_error: bundle.anchor_error.clone(),
                }
            }
        }
        (AttestationStatus::Anchored, None) => VerificationOutcome::Invalid {
            reason: "bundle marked anchored but missing Rekor proof".to_string(),
        },
        (AttestationStatus::UnanchoredLocalOnly, Some(_)) => VerificationOutcome::Invalid {
            reason: "bundle marked unanchored_local_only but carries a Rekor proof".to_string(),
        },
        (AttestationStatus::Anchored, Some(rekor)) => {
            let body_bytes = match B64.decode(rekor.body_b64.as_bytes()) {
                Ok(b) => b,
                Err(e) => {
                    return VerificationOutcome::Invalid {
                        reason: format!("invalid Rekor body base64: {e}"),
                    };
                }
            };

            let body_json: serde_json::Value = match serde_json::from_slice(&body_bytes) {
                Ok(v) => v,
                Err(e) => {
                    return VerificationOutcome::Invalid {
                        reason: format!("Rekor entry body is not valid JSON: {e}"),
                    };
                }
            };
            let kind = body_json
                .get("kind")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            match kind {
                "dsse" => {
                    let expected_payload_bytes = digest_only_payload_bytes(&actual_envelope_sha256);
                    let expected_payload_sha256 = sha256_hex(&expected_payload_bytes);
                    // Live Rekor stores canonicalized `spec.payloadHash.value` = sha256(payload);
                    // local mock servers may echo `spec.proposedContent.envelope`.
                    let payload_hash_match = body_json
                        .pointer("/spec/payloadHash/value")
                        .and_then(serde_json::Value::as_str)
                        .map(|h| h.to_lowercase() == expected_payload_sha256);
                    let proposed_envelope_match = body_json
                        .pointer("/spec/proposedContent/envelope")
                        .and_then(serde_json::Value::as_str)
                        .and_then(|env_str| serde_json::from_str::<serde_json::Value>(env_str).ok())
                        .and_then(|env_val| {
                            env_val
                                .get("payload")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_string)
                        })
                        .and_then(|p_b64| B64.decode(p_b64.as_bytes()).ok())
                        .map(|raw| raw == expected_payload_bytes);

                    if payload_hash_match != Some(true) && proposed_envelope_match != Some(true) {
                        return VerificationOutcome::Invalid {
                            reason: format!(
                                "Rekor dsse entry payload does not match DSSE envelope digest ({actual_envelope_sha256})"
                            ),
                        };
                    }
                }
                "hashedrekord" => {
                    let parsed_entry: HashedRekordRequest = match serde_json::from_value(body_json)
                    {
                        Ok(e) => e,
                        Err(e) => {
                            return VerificationOutcome::Invalid {
                                reason: format!("invalid hashedrekord entry JSON: {e}"),
                            };
                        }
                    };
                    let expected_rekord_hash = match parsed_entry.spec.data.hash.algorithm.as_str()
                    {
                        "sha512" => {
                            hex_encode(&sha2::Sha512::digest(actual_envelope_sha256.as_bytes()))
                        }
                        "sha256" => actual_envelope_sha256.clone(),
                        other => {
                            return VerificationOutcome::Invalid {
                                reason: format!("unsupported Rekor hash algorithm: {other}"),
                            };
                        }
                    };
                    if parsed_entry.spec.data.hash.value.to_lowercase() != expected_rekord_hash {
                        return VerificationOutcome::Invalid {
                            reason: format!(
                                "Rekor entry hash ({}) does not match DSSE envelope digest ({})",
                                parsed_entry.spec.data.hash.value, expected_rekord_hash
                            ),
                        };
                    }
                }
                other => {
                    return VerificationOutcome::Invalid {
                        reason: format!("unexpected Rekor entry kind: {other}"),
                    };
                }
            }

            let skew = (statement.predicate.verified_at - rekor.integrated_time).abs();
            if skew > max_skew_secs {
                return VerificationOutcome::Invalid {
                    reason: format!(
                        "timestamp mismatch (possible backdating): verified_at={} vs Rekor integrated_time={} (skew={}s > max={}s)",
                        statement.predicate.verified_at, rekor.integrated_time, skew, max_skew_secs
                    ),
                };
            }

            if let Err(e) = verify_checkpoint_matches_proof(&rekor.inclusion_proof) {
                return VerificationOutcome::Invalid { reason: e };
            }

            if let Err(e) = verify_rfc6962_inclusion_proof(
                &body_bytes,
                rekor.inclusion_proof.log_index,
                rekor.inclusion_proof.tree_size,
                &rekor.inclusion_proof.hashes,
                &rekor.inclusion_proof.root_hash,
            ) {
                return VerificationOutcome::Invalid { reason: e };
            }

            VerificationOutcome::VerifiedAnchored {
                verdict: statement.predicate.verdict,
                tree_oid: statement.predicate.tree_oid,
                log_index: rekor.log_index,
                integrated_time: rekor.integrated_time,
                checked_by: statement.predicate.checked_by,
            }
        }
    }
}
