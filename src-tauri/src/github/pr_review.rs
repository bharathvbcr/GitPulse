//! Wire types, egress consent enforcement, and `PRReviewAttestation` verification
//! for Manvi's `work.review.pr` operation.
//!
//! Mirrors `Manvi/manvi/serve/pr_review.go`, `pr_review_attest.go`,
//! `pr_review_gate.go`, `pr_review_pack.go`, and `pr_review_provider.go`, and
//! agrees field-for-field with `src/lib/github/prReview.ts`.

use crate::engine::git_cli::{git_text, validate_repo};
use crate::ipc_error::CommandError;
use base64::Engine as _;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

/// Attestation layout schema emitted by Manvi's `work.review.pr`.
pub const PR_REVIEW_ATTESTATION_SCHEMA: &str = "manvi.pr_review_attestation/v1";
/// Key ID emitted when Manvi signed with a per-process ephemeral key.
pub const EPHEMERAL_REVIEW_KEY_ID: &str = "manvi-pr-review-ephemeral";
/// Default per-run spend ceiling in nano-USD ($0.50). Manvi refuses unbudgeted reviews.
pub const DEFAULT_MAX_SPEND_NANO_USD: i64 = 500_000_000;

/// One changed file the reviewers did not see in full (mirrors `PRFileOmission`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewFileOmission {
    pub path: String,
    pub reason: String,
}

/// The review's recommendation and every reason that set it (mirrors `PRReviewVerdict`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewVerdict {
    pub recommendation: String,
    #[serde(default)]
    pub decided_by: Vec<String>,
}

/// Provider and endpoint class used for the review (mirrors `PRReviewProviderInfo`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewProviderInfo {
    pub name: String,
    pub endpoint_class: String,
}

/// One structured review finding rendered as an evidence card in the UI.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewFinding {
    pub id: String,
    pub severity: String,
    pub persona: String,
    pub path: String,
    pub line: Option<u64>,
    pub title: String,
    pub detail: String,
    pub evidence: String,
    pub unanchored: bool,
}

/// Signed attestation over gate outcome, verdict, and omissions (mirrors `PRReviewAttestation`).
/// Field order matches Go's `PRReviewAttestation` struct declaration order so
/// `serde_json::to_vec` produces the exact bytes Manvi signs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewAttestation {
    pub schema: String,
    pub record_signature: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_number: Option<u64>,
    pub base_sha: String,
    pub merge_base_sha: String,
    pub head_sha: String,
    pub pr_gate_sha256: String,
    pub pr_gate_outcome: String,
    pub verdict: PrReviewVerdict,
    #[serde(default)]
    pub files_omitted: Vec<PrReviewFileOmission>,
    #[serde(default)]
    pub unanchored_findings: Vec<String>,
    #[serde(default)]
    pub findings_over_cap: i64,
    #[serde(default)]
    pub reviewers_at_cap: i64,
    #[serde(default)]
    pub incremental_from_sha: String,
    #[serde(default)]
    pub files_skipped: Vec<String>,
    pub key_id: String,
    pub signature: String,
}

/// Result of verifying `PRReviewAttestation` and `redaction` metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewAttestationVerification {
    pub verified: bool,
    pub reason: String,
    pub redaction_mode: String,
    pub is_ephemeral_key: bool,
}

/// Structured response returned by `cmd_github_pr_review` to the frontend.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewResponse {
    pub ok: bool,
    pub summary: String,
    pub reviewed_head_sha: String,
    pub redaction: String,
    pub provider: Option<PrReviewProviderInfo>,
    pub verdict: Option<PrReviewVerdict>,
    pub findings: Vec<PrReviewFinding>,
    pub unanchored_findings: Vec<String>,
    pub files_reviewed: Vec<String>,
    pub files_omitted: Vec<PrReviewFileOmission>,
    pub files_skipped: Vec<String>,
    pub findings_over_cap: i64,
    pub reviewers_at_cap: i64,
    pub review_record_signature: String,
    pub signing_public_key: String,
    pub pr_gate_outcome: String,
    pub pr_gate_sha256: String,
    pub attestation: Option<PrReviewAttestation>,
    pub verification: PrReviewAttestationVerification,
    pub elapsed_ms: u64,
}

/// Resolves a base ref (branch name or SHA) to a 40-char commit SHA in `repo`.
fn resolve_base_sha(repo: &std::path::Path, base_ref: &str) -> Result<String, CommandError> {
    let trimmed = base_ref.trim();
    if trimmed.is_empty() {
        return Err("Base ref is required to run work.review.pr".into());
    }
    let candidates = [
        format!("{trimmed}^{{commit}}"),
        format!("origin/{trimmed}^{{commit}}"),
        format!("refs/remotes/origin/{trimmed}^{{commit}}"),
    ];
    for candidate in &candidates {
        if let Ok(out) = git_text(repo, &["rev-parse", "--verify", "--quiet", candidate]) {
            let sha = out.trim().to_string();
            if sha.len() == 40 && sha.chars().all(|c| c.is_ascii_hexdigit()) {
                return Ok(sha);
            }
        }
    }
    Err(format!(
        "Could not resolve base ref '{trimmed}' to a local commit SHA. Fetch the base branch first."
    )
    .into())
}

/// Builds validated wire parameters for Manvi's `work.review.pr`.
///
/// Fails closed if `consent_granted` is false or `max_spend_nano_usd` is not positive.
#[allow(clippy::too_many_arguments)]
pub fn build_pr_review_params(
    repo_path: &str,
    number: u64,
    base_ref: &str,
    head_oid: &str,
    repository: &str,
    title: &str,
    description: &str,
    consent_granted: bool,
    max_spend_nano_usd: Option<i64>,
) -> Result<Value, CommandError> {
    if !consent_granted {
        return Err(
            "Explicit third-party egress consent is required before running work.review.pr.".into(),
        );
    }
    let repo = validate_repo(repo_path)?;
    let head_sha = head_oid.trim();
    if head_sha.is_empty() {
        return Err("Pull request head SHA is required to run work.review.pr.".into());
    }
    let budget_cap = max_spend_nano_usd.unwrap_or(DEFAULT_MAX_SPEND_NANO_USD);
    if budget_cap <= 0 {
        return Err("Budget envelope max_spend_nano_usd must be strictly positive.".into());
    }
    let base_sha = resolve_base_sha(&repo, base_ref)?;
    let mut params = json!({
        "checkout_path": repo.to_string_lossy(),
        "base_sha": base_sha,
        "head_sha": head_sha,
        "budget_envelope": {
            "max_spend_nano_usd": budget_cap
        }
    });
    if !repository.trim().is_empty() {
        params["repository"] = json!(repository.trim());
    }
    if number > 0 {
        params["pull_number"] = json!(number);
    }
    if !title.trim().is_empty() {
        params["title"] = json!(title.trim());
    }
    if !description.trim().is_empty() {
        params["description"] = json!(description.trim());
    }
    Ok(params)
}

/// Canonical signing bytes matching `Manvi/manvi/serve/pr_review_attest.go`.
pub fn attestation_signing_bytes(attestation: &PrReviewAttestation) -> Result<Vec<u8>, String> {
    let mut unsigned = attestation.clone();
    unsigned.signature.clear();
    serde_json::to_vec(&unsigned).map_err(|e| format!("encode attestation signing bytes: {e}"))
}

/// Verifies `PRReviewAttestation` and `redaction` metadata before trusting a verdict.
pub fn verify_pr_review_attestation(
    attestation: Option<&PrReviewAttestation>,
    redaction: &str,
    record_signature: &str,
    reviewed_head_sha: &str,
    verdict: Option<&PrReviewVerdict>,
    pr_gate_outcome: &str,
    pr_gate_sha256: &str,
    signing_public_key_b64: &str,
) -> PrReviewAttestationVerification {
    let redaction_trimmed = redaction.trim().to_string();
    let is_ephemeral_key = attestation
        .map(|a| a.key_id == EPHEMERAL_REVIEW_KEY_ID)
        .unwrap_or(false);
    let fail = |reason: String| PrReviewAttestationVerification {
        verified: false,
        reason,
        redaction_mode: redaction_trimmed.clone(),
        is_ephemeral_key,
    };

    if redaction_trimmed != "dcredact" && redaction_trimmed != "builtin" {
        return fail("Missing or unrecognized egress redaction metadata.".into());
    }
    let Some(att) = attestation else {
        return fail("Missing PRReviewAttestation; review verdict is unverified.".into());
    };
    if att.schema != PR_REVIEW_ATTESTATION_SCHEMA {
        return fail(format!(
            "Attestation schema '{}' is not '{}'.",
            att.schema, PR_REVIEW_ATTESTATION_SCHEMA
        ));
    }
    if att.key_id.trim().is_empty() || att.signature.trim().is_empty() {
        return fail("Attestation is missing key_id or signature.".into());
    }
    if att.record_signature.is_empty() || att.record_signature != record_signature {
        return fail("Attestation record_signature does not match review_record.signature.".into());
    }
    if !reviewed_head_sha.is_empty() && att.head_sha != reviewed_head_sha {
        return fail("Attestation head_sha does not match reviewed_head_sha.".into());
    }
    if let Some(v) = verdict {
        if &att.verdict != v {
            return fail("Attestation verdict does not match the returned review verdict.".into());
        }
    }
    if !pr_gate_sha256.is_empty() && att.pr_gate_sha256 != pr_gate_sha256 {
        return fail("Attestation pr_gate_sha256 does not match the pr_gate report digest.".into());
    }
    if !pr_gate_outcome.is_empty() && att.pr_gate_outcome != pr_gate_outcome {
        return fail("Attestation pr_gate_outcome does not match the pr_gate outcome.".into());
    }
    if signing_public_key_b64.trim().is_empty() {
        return fail("Missing signing_public_key to verify attestation signature.".into());
    }
    let Ok(pub_bytes) = base64::engine::general_purpose::STANDARD.decode(signing_public_key_b64)
    else {
        return fail("signing_public_key is not valid base64.".into());
    };
    let Ok(pub_array): Result<[u8; 32], _> = pub_bytes.try_into() else {
        return fail("signing_public_key is not a 32-byte Ed25519 public key.".into());
    };
    let Ok(verifying_key) = VerifyingKey::from_bytes(&pub_array) else {
        return fail("signing_public_key is not a valid Ed25519 point.".into());
    };
    let Ok(sig_bytes) = base64::engine::general_purpose::STANDARD.decode(&att.signature) else {
        return fail("Attestation signature is not valid base64.".into());
    };
    let Ok(sig_array): Result<[u8; 64], _> = sig_bytes.try_into() else {
        return fail("Attestation signature is not a 64-byte Ed25519 signature.".into());
    };
    let signature = Signature::from_bytes(&sig_array);
    let msg = match attestation_signing_bytes(att) {
        Ok(bytes) => bytes,
        Err(err) => return fail(err),
    };
    if verifying_key.verify(&msg, &signature).is_err() {
        return fail("PRReviewAttestation Ed25519 signature does not verify.".into());
    }

    PrReviewAttestationVerification {
        verified: true,
        reason: if is_ephemeral_key {
            "Signature verified (ephemeral Manvi key); redaction confirmed.".into()
        } else {
            "Signature verified; redaction confirmed.".into()
        },
        redaction_mode: redaction_trimmed,
        is_ephemeral_key,
    }
}

fn string_vec(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn extract_findings(raw: &Value, unanchored_set: &HashSet<String>) -> Vec<PrReviewFinding> {
    let mut findings = Vec::new();
    let Some(record_findings) = raw
        .get("review_record")
        .and_then(|r| r.get("findings"))
        .and_then(Value::as_array)
    else {
        return findings;
    };
    for (idx, item) in record_findings.iter().enumerate() {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("finding-{}", idx + 1));
        let severity = item
            .get("severity")
            .and_then(Value::as_str)
            .unwrap_or("info")
            .to_string();
        let persona = item
            .get("persona")
            .or_else(|| item.get("reviewer"))
            .and_then(Value::as_str)
            .unwrap_or("reviewer")
            .to_string();
        let path = item
            .get("path")
            .or_else(|| item.get("file"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let line = item.get("line").and_then(Value::as_u64).filter(|&n| n > 0);
        let title = item
            .get("title")
            .or_else(|| item.get("summary"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let detail = item
            .get("detail")
            .or_else(|| item.get("body"))
            .or_else(|| item.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let evidence = item
            .get("evidence")
            .or_else(|| item.get("quote"))
            .or_else(|| item.get("snippet"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let unanchored = unanchored_set.contains(&id) || line.is_none() || path.trim().is_empty();
        findings.push(PrReviewFinding {
            id,
            severity,
            persona,
            path,
            line: if unanchored { None } else { line },
            title,
            detail,
            evidence,
            unanchored,
        });
    }
    findings
}

/// Parses Manvi's `work.review.pr` JSON result and verifies its attestation and redaction metadata.
pub fn parse_and_verify_pr_review_result(
    raw: Value,
    elapsed_ms: u64,
) -> Result<PrReviewResponse, CommandError> {
    let ok = raw.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let summary = raw
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let reviewed_head_sha = raw
        .get("reviewed_head_sha")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let redaction = raw
        .get("redaction")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let provider: Option<PrReviewProviderInfo> = raw
        .get("provider")
        .filter(|v| !v.is_null())
        .and_then(|v| serde_json::from_value(v.clone()).ok());
    let verdict: Option<PrReviewVerdict> = raw
        .get("verdict")
        .filter(|v| !v.is_null())
        .and_then(|v| serde_json::from_value(v.clone()).ok());
    let unanchored_findings = string_vec(raw.get("unanchored_findings"));
    let unanchored_set: HashSet<String> = unanchored_findings.iter().cloned().collect();
    let findings = extract_findings(&raw, &unanchored_set);
    let files_reviewed = string_vec(raw.get("files_reviewed"));
    let files_omitted: Vec<PrReviewFileOmission> = raw
        .get("files_omitted")
        .filter(|v| !v.is_null())
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let files_skipped = string_vec(raw.get("files_skipped"));
    let findings_over_cap = raw
        .get("findings_over_cap")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let reviewers_at_cap = raw
        .get("reviewers_at_cap")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let review_record_signature = raw
        .get("review_record")
        .and_then(|r| r.get("signature"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let signing_public_key = raw
        .get("signing_public_key")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let pr_gate_outcome = raw
        .get("pr_gate")
        .and_then(|g| g.get("outcome"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let pr_gate_sha256 = raw
        .get("pr_gate")
        .filter(|v| !v.is_null())
        .and_then(|g| serde_json::to_vec(g).ok())
        .map(|bytes| {
            let mut hasher = Sha256::new();
            hasher.update(&bytes);
            format!("{:x}", hasher.finalize())
        })
        .unwrap_or_default();
    let attestation: Option<PrReviewAttestation> = raw
        .get("attestation")
        .filter(|v| !v.is_null())
        .and_then(|v| serde_json::from_value(v.clone()).ok());

    let verification = verify_pr_review_attestation(
        attestation.as_ref(),
        &redaction,
        &review_record_signature,
        &reviewed_head_sha,
        verdict.as_ref(),
        &pr_gate_outcome,
        &pr_gate_sha256,
        &signing_public_key,
    );

    Ok(PrReviewResponse {
        ok,
        summary,
        reviewed_head_sha,
        redaction,
        provider,
        verdict,
        findings,
        unanchored_findings,
        files_reviewed,
        files_omitted,
        files_skipped,
        findings_over_cap,
        reviewers_at_cap,
        review_record_signature,
        signing_public_key,
        pr_gate_outcome,
        pr_gate_sha256,
        attestation,
        verification,
        elapsed_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn signed_fixture() -> (PrReviewAttestation, String) {
        let signing_key = SigningKey::from_bytes(&[7u8; 32]);
        let verifying_key = signing_key.verifying_key();
        let pub_b64 = base64::engine::general_purpose::STANDARD.encode(verifying_key.to_bytes());
        let mut att = PrReviewAttestation {
            schema: PR_REVIEW_ATTESTATION_SCHEMA.into(),
            record_signature: "rec-sig-abc".into(),
            repository: Some("acme/waylode".into()),
            pull_number: Some(42),
            base_sha: "b".repeat(40),
            merge_base_sha: "b".repeat(40),
            head_sha: "a".repeat(40),
            pr_gate_sha256: "0".repeat(64),
            pr_gate_outcome: "pass".into(),
            verdict: PrReviewVerdict {
                recommendation: "needs_review".into(),
                decided_by: vec!["reviewer_finding".into()],
            },
            files_omitted: vec![PrReviewFileOmission {
                path: ".env".into(),
                reason: "secret_path".into(),
            }],
            unanchored_findings: vec![],
            findings_over_cap: 0,
            reviewers_at_cap: 0,
            incremental_from_sha: String::new(),
            files_skipped: vec![],
            key_id: "manvi-test-key".into(),
            signature: String::new(),
        };
        let msg = attestation_signing_bytes(&att).unwrap();
        let sig = signing_key.sign(&msg);
        att.signature = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());
        (att, pub_b64)
    }

    #[test]
    fn refuses_pr_review_params_without_explicit_consent() {
        let err = build_pr_review_params(
            "/tmp",
            1,
            "main",
            &"a".repeat(40),
            "acme/waylode",
            "Title",
            "Body",
            false,
            None,
        )
        .unwrap_err();
        assert!(err.message().contains("consent"));
    }

    #[test]
    fn attestation_verification_accepts_valid_and_rejects_tampered() {
        let (att, pub_b64) = signed_fixture();
        let verdict = att.verdict.clone();

        let ok = verify_pr_review_attestation(
            Some(&att),
            "dcredact",
            "rec-sig-abc",
            &"a".repeat(40),
            Some(&verdict),
            "pass",
            &"0".repeat(64),
            &pub_b64,
        );
        assert!(ok.verified, "{ok:?}");
        assert_eq!(ok.redaction_mode, "dcredact");

        // Missing attestation must fail closed.
        let missing = verify_pr_review_attestation(
            None,
            "dcredact",
            "rec-sig-abc",
            &"a".repeat(40),
            Some(&verdict),
            "pass",
            &"0".repeat(64),
            &pub_b64,
        );
        assert!(!missing.verified);

        // Tampered verdict must fail closed.
        let lifted = PrReviewVerdict {
            recommendation: "no_concerns_found".into(),
            decided_by: vec![],
        };
        let bad_verdict = verify_pr_review_attestation(
            Some(&att),
            "dcredact",
            "rec-sig-abc",
            &"a".repeat(40),
            Some(&lifted),
            "pass",
            &"0".repeat(64),
            &pub_b64,
        );
        assert!(!bad_verdict.verified);

        // Missing redaction metadata must fail closed.
        let no_redaction = verify_pr_review_attestation(
            Some(&att),
            "",
            "rec-sig-abc",
            &"a".repeat(40),
            Some(&verdict),
            "pass",
            &"0".repeat(64),
            &pub_b64,
        );
        assert!(!no_redaction.verified);

        // Tampered signed field must fail Ed25519 verification.
        let mut tampered = att.clone();
        tampered.head_sha = "c".repeat(40);
        let bad_sig = verify_pr_review_attestation(
            Some(&tampered),
            "builtin",
            "rec-sig-abc",
            &"c".repeat(40),
            Some(&verdict),
            "pass",
            &"0".repeat(64),
            &pub_b64,
        );
        assert!(!bad_sig.verified);
    }
}
