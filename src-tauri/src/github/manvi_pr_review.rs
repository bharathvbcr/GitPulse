//! Opt-in Tier 2 multi-persona agentic PR pre-review backed by Manvi's
//! `work.review.pr` RPC (`Manvi/manvi/serve/pr_review.go`).
//!
//! Security and honesty guarantees:
//! - Explicit budget opt-in: `max_spend_nano_usd` MUST be strictly positive.
//! - Strict 40-character lowercase hex validation on `base_sha`, `head_sha`,
//!   and optional `last_reviewed_sha`.
//! - Fail-closed Ed25519 attestation verification: verifies the returned
//!   `manvi.pr_review_attestation/v1` signature over canonical sorted JSON,
//!   bound to `review_record.signature`, `base_sha`, `head_sha`, and the
//!   SHA-256 digest of `pr_gate`. Any verification failure sets
//!   `attestation_verified = false`, `degraded = true`, `ok = false`, and
//!   withholds any passing verdict.

use std::collections::BTreeMap;

use base64::Engine as _;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::engine::git_cli::validate_repo;
use crate::github::pr_gate::{is_sha40, PrGateLocalReport};
use crate::ipc_error::CommandError;
use crate::workbench::pre_review::{
    build_pre_review_report_with_degraded, PreReviewCategory, PreReviewFinding, PreReviewReport,
    PreReviewSeverity, MAX_PRE_REVIEW_FINDINGS,
};
use crate::workbench::WorkbenchState;

pub const MANVI_PR_REVIEW_OP: &str = "work.review.pr";
pub const MANVI_ATTESTATION_SCHEMA: &str = "manvi.pr_review_attestation/v1";
const EPHEMERAL_KEY_ID: &str = "manvi-pr-review-ephemeral";

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: Deserializer<'de>,
{
    let opt = Option::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManviPrInlineComment {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub line: u32,
    #[serde(default)]
    pub side: String,
    #[serde(default)]
    pub severity: String,
    #[serde(default)]
    pub persona: String,
    #[serde(default)]
    pub body: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManviPrFileOmission {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManviPrVerdict {
    #[serde(default)]
    pub recommendation: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub decided_by: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManviPrBudgetSummary {
    #[serde(default)]
    pub ceiling_nano_usd: i64,
    #[serde(default)]
    pub settled_nano_usd: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_nano_usd: Option<i64>,
    #[serde(default)]
    pub retained_nano_usd: i64,
    #[serde(default)]
    pub settled_calls: i64,
    #[serde(default)]
    pub input_tokens: i64,
    #[serde(default)]
    pub output_tokens: i64,
    #[serde(default)]
    pub inference_tier: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManviPrReviewFindingRecord {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub severity: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub location: String,
    #[serde(default)]
    pub resolution: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManviPrReviewReport {
    pub ok: bool,
    pub attestation_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attestation_error: Option<String>,
    #[serde(default)]
    pub attestation_key_id: String,
    #[serde(default)]
    pub ephemeral_key: bool,
    pub degraded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degraded_reason: Option<String>,
    pub summary: String,
    pub reviewed_head_sha: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incremental_from_sha: Option<String>,
    #[serde(default)]
    pub files_reviewed: Vec<String>,
    #[serde(default)]
    pub files_omitted: Vec<ManviPrFileOmission>,
    #[serde(default)]
    pub files_skipped: Vec<String>,
    #[serde(default)]
    pub unanchored_findings: Vec<String>,
    #[serde(default)]
    pub findings_over_cap: i64,
    #[serde(default)]
    pub reviewers_at_cap: i64,
    #[serde(default)]
    pub redaction: String,
    pub verdict: ManviPrVerdict,
    pub budget: ManviPrBudgetSummary,
    #[serde(default)]
    pub comments: Vec<ManviPrInlineComment>,
    #[serde(default)]
    pub findings: Vec<ManviPrReviewFindingRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_gate: Option<PrGateLocalReport>,
    /// Pre-review report derived from this Tier 2 run for local `change_review` attachment.
    pub pre_review_report: PreReviewReport,
}

#[derive(Debug, Clone)]
pub struct ManviPrReviewParamsInput<'a> {
    pub repo_path: &'a str,
    pub base_sha: &'a str,
    pub head_sha: &'a str,
    pub max_spend_nano_usd: i64,
    pub branch: Option<&'a str>,
    pub repository: Option<&'a str>,
    pub pull_number: Option<u64>,
    pub title: Option<&'a str>,
    pub description: Option<&'a str>,
    pub last_reviewed_sha: Option<&'a str>,
}

/// Builds strict `PRReviewParams` wire JSON matching `Manvi/manvi/serve/pr_review.go:L150-L168`.
pub fn build_pr_review_params(
    canonical_repo: &str,
    input: &ManviPrReviewParamsInput<'_>,
) -> Result<Value, CommandError> {
    let base = input.base_sha.trim();
    let head = input.head_sha.trim();
    if !is_sha40(base) {
        return Err(CommandError::plain(
            "Invalid base commit SHA: expected a 40-character lowercase hex commit SHA.",
        ));
    }
    if !is_sha40(head) {
        return Err(CommandError::plain(
            "Invalid head commit SHA: expected a 40-character lowercase hex commit SHA.",
        ));
    }
    if let Some(last) = input
        .last_reviewed_sha
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !is_sha40(last) {
            return Err(CommandError::plain(
                "Invalid last_reviewed_sha: expected a 40-character lowercase hex commit SHA.",
            ));
        }
    }
    if input.max_spend_nano_usd <= 0 {
        return Err(CommandError::plain(
            "budget_envelope.max_spend_nano_usd must be strictly positive; unbudgeted agent pre-reviews are refused.",
        ));
    }

    let mut map = serde_json::Map::new();
    map.insert("checkout_path".into(), json!(canonical_repo));
    map.insert("base_sha".into(), json!(base));
    map.insert("head_sha".into(), json!(head));
    if let Some(last) = input
        .last_reviewed_sha
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        map.insert("last_reviewed_sha".into(), json!(last));
    }
    if let Some(repo) = input.repository.map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("repository".into(), json!(repo));
    }
    if let Some(num) = input.pull_number.filter(|n| *n > 0) {
        map.insert("pull_number".into(), json!(num));
    }
    if let Some(title) = input.title.map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("title".into(), json!(title));
    }
    if let Some(desc) = input.description.map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("description".into(), json!(desc));
    }
    map.insert(
        "budget_envelope".into(),
        json!({
            "max_spend_nano_usd": input.max_spend_nano_usd,
        }),
    );
    Ok(Value::Object(map))
}

/// Recursively converts JSON objects to lexicographically key-sorted `Value`
/// matching Go's `encoding/json/v2` `Deterministic(true)` canonical encoding.
fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<&String, Value> =
                map.iter().map(|(k, v)| (k, canonicalize_json(v))).collect();
            let mut out = serde_json::Map::new();
            for (k, v) in sorted {
                out.insert(k.clone(), v);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

fn canonical_json_bytes(value: &Value) -> Result<Vec<u8>, String> {
    let sorted = canonicalize_json(value);
    serde_json::to_vec(&sorted).map_err(|e| format!("encode canonical JSON: {e}"))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Verifies the Ed25519 attestation returned by Manvi `work.review.pr`
/// (`manvi.pr_review_attestation/v1`). Returns `Ok(key_id)` when valid.
pub fn verify_pr_review_attestation(
    raw_result: &Value,
    expected_base_sha: &str,
    expected_head_sha: &str,
) -> Result<String, String> {
    let pub_b64 = raw_result
        .get("signing_public_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing signing_public_key in work.review.pr response".to_string())?;
    let pub_bytes = base64::engine::general_purpose::STANDARD
        .decode(pub_b64)
        .map_err(|e| format!("invalid base64 signing_public_key: {e}"))?;
    let pub_arr: [u8; 32] = pub_bytes
        .try_into()
        .map_err(|_| "signing_public_key must be 32 bytes (Ed25519)".to_string())?;
    let verifying_key = VerifyingKey::from_bytes(&pub_arr)
        .map_err(|e| format!("invalid Ed25519 public key: {e}"))?;

    let attestation = raw_result
        .get("attestation")
        .and_then(Value::as_object)
        .ok_or_else(|| "missing attestation object in work.review.pr response".to_string())?;

    let schema = attestation
        .get("schema")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if schema != MANVI_ATTESTATION_SCHEMA {
        return Err(format!(
            "unsupported attestation schema '{schema}' (expected '{MANVI_ATTESTATION_SCHEMA}')"
        ));
    }

    let record_sig = raw_result
        .get("review_record")
        .and_then(|r| r.get("signature"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let attest_record_sig = attestation
        .get("record_signature")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if record_sig.is_empty() || attest_record_sig != record_sig {
        return Err("attestation record_signature does not match review_record.signature".into());
    }

    let attest_base = attestation
        .get("base_sha")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let attest_head = attestation
        .get("head_sha")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if attest_base != expected_base_sha || attest_head != expected_head_sha {
        return Err(format!(
            "attestation commit range {attest_base}..{attest_head} does not match requested {expected_base_sha}..{expected_head_sha}"
        ));
    }

    let pr_gate_val = raw_result
        .get("pr_gate")
        .ok_or_else(|| "missing pr_gate report in work.review.pr response".to_string())?;
    let pr_gate_bytes = canonical_json_bytes(pr_gate_val)?;
    let computed_gate_sha = sha256_hex(&pr_gate_bytes);
    let attest_gate_sha = attestation
        .get("pr_gate_sha256")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let gate_outcome = pr_gate_val
        .get("outcome")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let attest_gate_outcome = attestation
        .get("pr_gate_outcome")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if computed_gate_sha != attest_gate_sha || gate_outcome != attest_gate_outcome {
        return Err("pr_gate report digest or outcome does not match signed attestation".into());
    }

    let sig_b64 = attestation
        .get("signature")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing Ed25519 signature in attestation".to_string())?;
    let sig_bytes = base64::engine::general_purpose::STANDARD
        .decode(sig_b64)
        .map_err(|e| format!("invalid base64 attestation signature: {e}"))?;
    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| "attestation signature must be 64 bytes (Ed25519)".to_string())?;
    let signature = Signature::from_bytes(&sig_arr);

    let mut unsigned = attestation.clone();
    unsigned.insert("signature".into(), Value::String(String::new()));
    let msg = canonical_json_bytes(&Value::Object(unsigned))?;
    verifying_key
        .verify_strict(&msg, &signature)
        .map_err(|_| "Ed25519 attestation signature verification failed".to_string())?;

    let key_id = attestation
        .get("key_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    Ok(key_id)
}

fn map_comment_to_pre_review_finding(comment: &ManviPrInlineComment) -> PreReviewFinding {
    let sev_lower = comment.severity.trim().to_ascii_lowercase();
    let persona_lower = comment.persona.trim().to_ascii_lowercase();
    let is_security = persona_lower.contains("security") || persona_lower.contains("audit");
    let category = if is_security {
        PreReviewCategory::Security
    } else {
        PreReviewCategory::Correctness
    };
    let severity = match sev_lower.as_str() {
        "blocker" | "critical" => {
            if is_security {
                PreReviewSeverity::Critical
            } else {
                PreReviewSeverity::Error
            }
        }
        "major" | "error" => PreReviewSeverity::Error,
        "nit" | "info" => PreReviewSeverity::Info,
        _ => PreReviewSeverity::Warning,
    };
    PreReviewFinding {
        file: if comment.path.trim().is_empty() {
            "(pull request)".into()
        } else {
            comment.path.clone()
        },
        line: comment.line.max(1),
        severity,
        category,
        message: comment.body.clone(),
        suggestion: None,
        redacted: true,
    }
}

/// Parses and verifies a raw `work.review.pr` JSON response into a typed
/// [`ManviPrReviewReport`], failing closed on any attestation error.
pub fn parse_and_verify_manvi_pr_review(
    raw_result: &Value,
    branch: &str,
    base_sha: &str,
    head_sha: &str,
) -> ManviPrReviewReport {
    let verify_res = verify_pr_review_attestation(raw_result, base_sha, head_sha);
    let (attestation_verified, attestation_key_id, attestation_error) = match verify_res {
        Ok(key_id) => (true, key_id, None),
        Err(err) => (false, String::new(), Some(err)),
    };
    let ephemeral_key = attestation_key_id == EPHEMERAL_KEY_ID;

    let raw_ok = raw_result
        .get("ok")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let summary = raw_result
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let reviewed_head_sha = raw_result
        .get("reviewed_head_sha")
        .and_then(Value::as_str)
        .unwrap_or(head_sha)
        .to_string();
    let incremental_from_sha = raw_result
        .get("incremental_from_sha")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let files_reviewed: Vec<String> = raw_result
        .get("files_reviewed")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let files_omitted: Vec<ManviPrFileOmission> = raw_result
        .get("files_omitted")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let files_skipped: Vec<String> = raw_result
        .get("files_skipped")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let unanchored_findings: Vec<String> = raw_result
        .get("unanchored_findings")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let findings_over_cap = raw_result
        .get("findings_over_cap")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let reviewers_at_cap = raw_result
        .get("reviewers_at_cap")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let redaction = raw_result
        .get("redaction")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut verdict: ManviPrVerdict = raw_result
        .get("verdict")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let budget: ManviPrBudgetSummary = raw_result
        .get("budget")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let comments: Vec<ManviPrInlineComment> = raw_result
        .get("comments")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let findings: Vec<ManviPrReviewFindingRecord> = raw_result
        .get("review_record")
        .and_then(|r| r.get("findings"))
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let pr_gate: Option<PrGateLocalReport> = raw_result
        .get("pr_gate")
        .and_then(|v| serde_json::from_value(v.clone()).ok());

    // Fail-closed honesty: unverified attestation, omitted files, or failed
    // reviewers must mark degraded and an unverified attestation must NEVER
    // present a passing verdict.
    let mut degraded_reasons: Vec<String> = Vec::new();
    if let Some(err) = &attestation_error {
        degraded_reasons.push(format!("Unverified Ed25519 attestation: {err}"));
        verdict = ManviPrVerdict {
            recommendation: "unverified".into(),
            decided_by: vec!["attestation_verification_failed".into()],
        };
    }
    if !raw_ok {
        degraded_reasons
            .push("Fewer than the required independent reviewer personas completed.".into());
    }
    if !files_omitted.is_empty() {
        degraded_reasons.push(format!(
            "{} changed file(s) were omitted from agent review.",
            files_omitted.len()
        ));
    }
    let degraded = !degraded_reasons.is_empty();
    let degraded_reason = if degraded {
        Some(degraded_reasons.join(" "))
    } else {
        None
    };
    let ok = raw_ok && attestation_verified;

    let pre_review_findings: Vec<PreReviewFinding> = comments
        .iter()
        .take(MAX_PRE_REVIEW_FINDINGS)
        .map(map_comment_to_pre_review_finding)
        .collect();
    let pre_review_report = build_pre_review_report_with_degraded(
        branch,
        base_sha,
        head_sha,
        pre_review_findings,
        comments.len() > MAX_PRE_REVIEW_FINDINGS || findings_over_cap > 0,
        degraded,
        degraded_reason.clone(),
    );

    ManviPrReviewReport {
        ok,
        attestation_verified,
        attestation_error,
        attestation_key_id,
        ephemeral_key,
        degraded,
        degraded_reason,
        summary,
        reviewed_head_sha,
        incremental_from_sha,
        files_reviewed,
        files_omitted,
        files_skipped,
        unanchored_findings,
        findings_over_cap,
        reviewers_at_cap,
        redaction,
        verdict,
        budget,
        comments,
        findings,
        pr_gate,
        pre_review_report,
    }
}

/// Runs Manvi `work.review.pr` through the profile worker and verifies its
/// Ed25519 attestation before returning the report.
pub fn run_manvi_pr_review(
    workbench: &WorkbenchState,
    input: &ManviPrReviewParamsInput<'_>,
) -> Result<ManviPrReviewReport, CommandError> {
    let canonical_repo = validate_repo(input.repo_path)?;
    let repo_str = canonical_repo.to_string_lossy().into_owned();
    let params = build_pr_review_params(&repo_str, input)?;
    let raw = workbench
        .run_manvi_pr_review(params)
        .map_err(|e| CommandError::plain(e.message))?;
    let branch = input.branch.unwrap_or("pull-request");
    Ok(parse_and_verify_manvi_pr_review(
        &raw,
        branch,
        input.base_sha.trim(),
        input.head_sha.trim(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer as _, SigningKey};

    const BASE_SHA: &str = "1111111111111111111111111111111111111111";
    const HEAD_SHA: &str = "2222222222222222222222222222222222222222";

    fn signed_sample_response() -> Value {
        let signing_key = SigningKey::from_bytes(&[0x42u8; 32]);
        let pub_b64 = base64::engine::general_purpose::STANDARD
            .encode(signing_key.verifying_key().to_bytes());
        let pr_gate = json!({
            "schema": "devcouncil.pr_gate/v1",
            "outcome": "success",
            "exit_code": 0,
            "base_sha": BASE_SHA,
            "head_sha": HEAD_SHA,
            "degraded": []
        });
        let gate_sha = sha256_hex(&canonical_json_bytes(&pr_gate).unwrap());
        let record_sig = "record-sig-abc123";
        let mut attestation = json!({
            "schema": MANVI_ATTESTATION_SCHEMA,
            "record_signature": record_sig,
            "base_sha": BASE_SHA,
            "merge_base_sha": BASE_SHA,
            "head_sha": HEAD_SHA,
            "pr_gate_sha256": gate_sha,
            "pr_gate_outcome": "success",
            "verdict": {
                "recommendation": "no_concerns_found",
                "decided_by": ["pr_gate", "reviewers"]
            },
            "files_omitted": [],
            "unanchored_findings": [],
            "findings_over_cap": 0,
            "reviewers_at_cap": 0,
            "incremental_from_sha": "",
            "files_skipped": [],
            "key_id": "test-key-1",
            "signature": ""
        });
        let msg = canonical_json_bytes(&attestation).unwrap();
        let sig = signing_key.sign(&msg);
        let sig_b64 = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());
        attestation["signature"] = json!(sig_b64);

        json!({
            "ok": true,
            "review_record": {
                "signature": record_sig,
                "findings": []
            },
            "signing_public_key": pub_b64,
            "comments": [
                {
                    "path": "src/auth.rs",
                    "line": 12,
                    "side": "RIGHT",
                    "severity": "blocker",
                    "persona": "security-auditor",
                    "body": "**[security-auditor · blocker]** Missing signature verification"
                }
            ],
            "summary": "Completed 2/2 independent reviewer personas.",
            "reviewed_head_sha": HEAD_SHA,
            "files_reviewed": ["src/auth.rs"],
            "files_omitted": [],
            "files_skipped": [],
            "unanchored_findings": [],
            "redaction": "dcredact",
            "pr_gate": pr_gate,
            "verdict": {
                "recommendation": "no_concerns_found",
                "decided_by": ["pr_gate", "reviewers"]
            },
            "attestation": attestation,
            "budget": {
                "ceiling_nano_usd": 500_000_000,
                "settled_nano_usd": 12_500_000,
                "review_nano_usd": 12_500_000,
                "settled_calls": 2,
                "input_tokens": 1000,
                "output_tokens": 250,
                "inference_tier": "default"
            }
        })
    }

    #[test]
    fn rejects_non_positive_budget_and_invalid_shas() {
        let bad_budget = ManviPrReviewParamsInput {
            repo_path: "/tmp/repo",
            base_sha: BASE_SHA,
            head_sha: HEAD_SHA,
            max_spend_nano_usd: 0,
            branch: None,
            repository: None,
            pull_number: None,
            title: None,
            description: None,
            last_reviewed_sha: None,
        };
        assert!(build_pr_review_params("/tmp/repo", &bad_budget).is_err());

        let bad_sha = ManviPrReviewParamsInput {
            max_spend_nano_usd: 1000,
            base_sha: "main",
            ..bad_budget
        };
        assert!(build_pr_review_params("/tmp/repo", &bad_sha).is_err());
    }

    #[test]
    fn verifies_valid_ed25519_attestation_and_maps_blocking_findings() {
        let raw = signed_sample_response();
        let report = parse_and_verify_manvi_pr_review(&raw, "feat/test", BASE_SHA, HEAD_SHA);
        assert!(report.ok);
        assert!(report.attestation_verified);
        assert!(report.attestation_error.is_none());
        assert_eq!(report.attestation_key_id, "test-key-1");
        assert!(!report.degraded);
        assert_eq!(report.verdict.recommendation, "no_concerns_found");
        assert_eq!(report.comments.len(), 1);
        assert_eq!(
            report.pre_review_report.recommendation,
            crate::workbench::pre_review::PreReviewRecommendation::Deny
        );
    }

    #[test]
    fn fails_closed_when_attestation_or_pr_gate_is_tampered() {
        let mut tampered_gate = signed_sample_response();
        tampered_gate["pr_gate"]["outcome"] = json!("failure");
        let report =
            parse_and_verify_manvi_pr_review(&tampered_gate, "feat/test", BASE_SHA, HEAD_SHA);
        assert!(!report.ok);
        assert!(!report.attestation_verified);
        assert!(report.degraded);
        assert_eq!(report.verdict.recommendation, "unverified");

        let mut tampered_verdict = signed_sample_response();
        tampered_verdict["attestation"]["verdict"]["recommendation"] = json!("changes_required");
        let report2 =
            parse_and_verify_manvi_pr_review(&tampered_verdict, "feat/test", BASE_SHA, HEAD_SHA);
        assert!(!report2.ok);
        assert!(!report2.attestation_verified);
        assert!(report2.degraded);
        assert_eq!(report2.verdict.recommendation, "unverified");
    }
}
