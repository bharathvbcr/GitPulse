//! Managed Manvi sidecar JSON-RPC client for `work.review.pr` and local
//! Ed25519 `dc.ReviewRecord` signature + isolation probe verification.
//!
//! Security and honesty invariants:
//! - `base_sha`, `head_sha`, and optional `last_reviewed_sha` are validated as
//!   strict 40-character lowercase hex commit SHAs before invoking the sidecar.
//! - The `manvi` binary is resolved strictly outside the inspected Git
//!   repository (including symlinks) to prevent untrusted repo-local execution.
//! - `budget_envelope.max_spend_nano_usd` MUST be strictly positive (`> 0`),
//!   making unbudgeted model execution impossible.
//! - Every reviewer persona MUST use the `flex` inference tier.
//! - Every returned (local or hosted) `dc.ReviewRecord` is cryptographically
//!   verified with Ed25519 against `.devcouncil/review_signers.json` AND
//!   checked for `schema == 1`, `isolation.probe == "passed"`, and at least 2
//!   completed reviewers before it can ever be marked verified.
//! - Missing sidecar, repo-local binary, timeout, budget exhaustion, invalid
//!   signature, or failed isolation probe ALWAYS fail closed.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Deserializer, Serialize};

use crate::engine::git_cli::validate_repo;
use crate::github::pr_gate::{is_sha40, path_is_inside_repo};
use crate::harness::protocol::OP_WORK_REVIEW_PR;
use crate::harness::sidecar::{self, HarnessError, PR_REVIEW_TIMEOUT};
use crate::ipc_error::CommandError;

pub const REVIEW_RECORD_SCHEMA: i32 = 1;
pub const MIN_INDEPENDENT_REVIEWERS: usize = 2;
pub const FLEX_INFERENCE_TIER: &str = "flex";
pub const REVIEW_SIGNERS_REL: &str = ".devcouncil/review_signers.json";
const MAX_SIGNERS_FILE_BYTES: u64 = 1 << 20;
const MAX_REVIEW_ID_BYTES: usize = 256;

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: Deserializer<'de>,
{
    let opt = Option::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

/// Wire type matching `Manvi/manvi/serve/pr_review.go:PRDevMapSlice`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrDevMapSlice {
    pub path: String,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub impacted_symbols: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub callers: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub affected_tests: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub snippet: String,
}

/// Wire type matching `Manvi/manvi/serve/pr_review.go:PRReviewPersona`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewPersona {
    pub id: String,
    pub persona: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub system_prompt: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub inference_tier: String,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub max_tokens: i64,
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// Wire type matching `Manvi/manvi/serve/pr_review.go:PRReviewBudgetEnvelope`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewBudgetEnvelope {
    pub max_spend_nano_usd: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ledger_path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub run_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub envelope_token: String,
}

/// Wire type matching `Manvi/manvi/serve/pr_review.go:PRReviewAutoFixConfig`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewAutoFixConfig {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_fork: bool,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub max_files: i64,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub allow_paths: Vec<String>,
}

/// Wire type matching `DevCouncil/backend/go_orchestrator/dc/review.go:ReviewRubric`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DcReviewRubric {
    pub path: String,
    pub sha256: String,
}

/// Wire type matching `DevCouncil/backend/go_orchestrator/dc/review.go:ReviewIsolation`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DcReviewIsolation {
    pub probe: String,
    pub detail: String,
}

/// Wire type matching `DevCouncil/backend/go_orchestrator/dc/review.go:ReviewerRun`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DcReviewerRun {
    pub id: String,
    pub persona: String,
    pub model: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// Wire type matching `DevCouncil/backend/go_orchestrator/dc/review.go:ReviewFinding`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DcReviewFinding {
    pub id: String,
    pub severity: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub location: String,
    pub resolution: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// Wire type matching `DevCouncil/backend/go_orchestrator/dc/review.go:ReviewRecord`.
///
/// Field declaration order MUST match `dc.ReviewRecord` in Go so `serde_json`
/// serialization with `signature = ""` reproduces the exact signed byte stream
/// computed by `ReviewRecord.signingBytes()` in `dc/review_signing.go`.
/// `findings` is `Option<Vec<DcReviewFinding>>` to preserve Go's distinction
/// between `null` (nil slice) and `[]` (empty non-nil slice) when verifying
/// signatures.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DcReviewRecord {
    pub schema: i32,
    pub task_id: String,
    pub acceptance_criterion_id: String,
    pub subject_hash: String,
    pub criterion_sha256: String,
    pub harness: String,
    pub rubric: DcReviewRubric,
    pub isolation: DcReviewIsolation,
    pub reviewers: Vec<DcReviewerRun>,
    pub findings: Option<Vec<DcReviewFinding>>,
    pub key_id: String,
    pub signature: String,
}

/// Wire type matching `Manvi/manvi/serve/pr_review.go:PRReviewParams`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewParams {
    pub checkout_path: String,
    pub base_sha: String,
    pub head_sha: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_reviewed_sha: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub repository: String,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub pull_number: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub devmap_slices: Vec<PrDevMapSlice>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub personas: Vec<PrReviewPersona>,
    pub budget_envelope: PrReviewBudgetEnvelope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rubric: Option<DcReviewRubric>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_fix: Option<PrReviewAutoFixConfig>,
}

/// Wire type matching `Manvi/manvi/serve/pr_review.go:PRInlineComment`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrInlineComment {
    pub path: String,
    pub line: i64,
    #[serde(default)]
    pub side: String,
    pub severity: String,
    pub persona: String,
    pub body: String,
}

/// Wire type matching `Manvi/manvi/serve/pr_review.go:PRReviewBudgetSummary`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewBudgetSummary {
    pub ceiling_nano_usd: i64,
    pub settled_nano_usd: i64,
    #[serde(default)]
    pub retained_nano_usd: i64,
    pub settled_calls: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub inference_tier: String,
}

/// Wire type matching `Manvi/manvi/serve/pr_review.go:PRAutoFixResult`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrAutoFixResult {
    pub requested: bool,
    pub verified: bool,
    #[serde(default)]
    pub skipped_reason: String,
    #[serde(default)]
    pub patch_diff: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub files_changed: Vec<String>,
    #[serde(default)]
    pub commit_message: String,
    #[serde(default)]
    pub verify_summary: String,
}

/// Wire type matching `Manvi/manvi/serve/pr_review.go:PRReviewResult`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewResult {
    pub ok: bool,
    pub review_record: DcReviewRecord,
    #[serde(default)]
    pub signing_public_key: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub comments: Vec<PrInlineComment>,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub reviewed_head_sha: String,
    #[serde(default)]
    pub incremental_from_sha: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub files_reviewed: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub files_skipped: Vec<String>,
    #[serde(default)]
    pub budget: PrReviewBudgetSummary,
    #[serde(default)]
    pub auto_fix: Option<PrAutoFixResult>,
}

/// Outcome of verifying a `dc.ReviewRecord` against `.devcouncil/review_signers.json`
/// and isolation invariants.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReviewRecordVerification {
    pub verified: bool,
    pub signature_valid: bool,
    pub isolation_passed: bool,
    pub key_id: String,
    pub trusted_signer_count: usize,
    pub completed_reviewers: usize,
    #[serde(default)]
    pub reason: String,
}

/// Request payload passed from the desktop UI to `cmd_pr_review_local`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewLocalRequest {
    pub repo_path: String,
    pub base_sha: String,
    pub head_sha: String,
    #[serde(default)]
    pub last_reviewed_sha: Option<String>,
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    pub pull_number: Option<u64>,
    #[serde(default)]
    pub devmap_slices: Vec<PrDevMapSlice>,
    pub max_spend_nano_usd: i64,
    #[serde(default)]
    pub auto_fix_enabled: bool,
    #[serde(default)]
    pub is_fork: bool,
}

/// Fail-closed execution report returned by `cmd_pr_review_local`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewExecutionReport {
    /// Always `"local-byok"` for local Manvi sidecar multi-persona reviews.
    pub tier: String,
    pub ok: bool,
    pub degraded: bool,
    pub binary_available: bool,
    #[serde(default)]
    pub error_code: String,
    #[serde(default)]
    pub error_message: String,
    pub verification: ReviewRecordVerification,
    #[serde(default)]
    pub result: Option<PrReviewResult>,
}

impl PrReviewExecutionReport {
    pub fn degraded_error(
        error_code: &str,
        message: impl Into<String>,
        binary_available: bool,
    ) -> Self {
        Self {
            tier: "local-byok".to_string(),
            ok: false,
            degraded: true,
            binary_available,
            error_code: error_code.to_string(),
            error_message: message.into(),
            verification: ReviewRecordVerification::default(),
            result: None,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SignerFile {
    signers: Vec<SignerEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SignerEntry {
    key_id: String,
    public_key: String,
}

/// Trusted Ed25519 public keys loaded from `.devcouncil/review_signers.json`.
#[derive(Debug, Clone, Default)]
pub struct ReviewSigners {
    keys: HashMap<String, VerifyingKey>,
}

impl ReviewSigners {
    pub fn count(&self) -> usize {
        self.keys.len()
    }

    pub fn get(&self, key_id: &str) -> Option<&VerifyingKey> {
        self.keys.get(key_id)
    }

    #[cfg(test)]
    pub fn from_map(keys: HashMap<String, VerifyingKey>) -> Self {
        Self { keys }
    }
}

fn check_review_id(field: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() || value.len() > MAX_REVIEW_ID_BYTES {
        return Err(format!(
            "review {field} must be 1-{MAX_REVIEW_ID_BYTES} bytes and not blank"
        ));
    }
    if value.chars().any(char::is_control) {
        return Err(format!("review {field} carries a control character"));
    }
    Ok(())
}

fn decode_ed25519_public(raw_b64: &str) -> Result<VerifyingKey, String> {
    let raw = BASE64_STANDARD
        .decode(raw_b64.trim())
        .map_err(|e| format!("public key is not base64: {e}"))?;
    if raw.len() != 32 {
        return Err(format!("public key is {} bytes, not 32", raw.len()));
    }
    if raw.iter().all(|&b| b == 0) {
        return Err("public key is all zero, which is not a signing key".to_string());
    }
    let bytes: [u8; 32] = raw
        .try_into()
        .map_err(|_| "public key length mismatch".to_string())?;
    VerifyingKey::from_bytes(&bytes).map_err(|e| format!("invalid ed25519 public key: {e}"))
}

/// Loads `.devcouncil/review_signers.json` from `repo_root`.
/// Missing file returns an empty signer set (fail-closed during verification).
pub fn load_review_signers(repo_root: &Path) -> Result<ReviewSigners, String> {
    let path = repo_root.join(REVIEW_SIGNERS_REL);
    let meta = match std::fs::metadata(&path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ReviewSigners::default());
        }
        Err(err) => return Err(format!("opening {REVIEW_SIGNERS_REL}: {err}")),
    };
    if meta.len() > MAX_SIGNERS_FILE_BYTES {
        return Err(format!(
            "{REVIEW_SIGNERS_REL} is larger than {MAX_SIGNERS_FILE_BYTES} bytes"
        ));
    }
    let data = std::fs::read(&path).map_err(|e| format!("reading {REVIEW_SIGNERS_REL}: {e}"))?;
    let parsed: SignerFile =
        serde_json::from_slice(&data).map_err(|e| format!("{REVIEW_SIGNERS_REL}: {e}"))?;
    let mut keys = HashMap::with_capacity(parsed.signers.len());
    for (idx, entry) in parsed.signers.into_iter().enumerate() {
        check_review_id(&format!("signers[{idx}].key_id"), &entry.key_id)?;
        if keys.contains_key(&entry.key_id) {
            return Err(format!(
                "{REVIEW_SIGNERS_REL} lists key_id {:?} twice",
                entry.key_id
            ));
        }
        let pub_key = decode_ed25519_public(&entry.public_key)
            .map_err(|e| format!("{REVIEW_SIGNERS_REL}: key_id {:?}: {e}", entry.key_id))?;
        keys.insert(entry.key_id, pub_key);
    }
    Ok(ReviewSigners { keys })
}

/// Computes the canonical Go `encoding/json.Marshal` signing bytes for a
/// `DcReviewRecord` (with `signature` cleared to `""`, and HTML-escaping
/// `<`, `>`, `&` as `\u003c`, `\u003e`, `\u0026` to match Go's `json.Marshal`).
pub fn review_record_signing_bytes(record: &DcReviewRecord) -> Result<Vec<u8>, String> {
    let mut cleared = record.clone();
    cleared.signature = String::new();
    let json = serde_json::to_string(&cleared)
        .map_err(|e| format!("serialize review record signing bytes: {e}"))?;
    let mut out = String::with_capacity(json.len());
    for ch in json.chars() {
        match ch {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            other => out.push(other),
        }
    }
    Ok(out.into_bytes())
}

/// Verifies a `dc.ReviewRecord` against `signers`, requiring:
/// 1. `schema == 1`
/// 2. `isolation.probe == "passed"`
/// 3. At least `MIN_INDEPENDENT_REVIEWERS` (2) completed reviewers
/// 4. Non-empty trusted signer set containing `record.key_id`
/// 5. Valid 64-byte Ed25519 signature over canonical signing bytes (`verify_strict`).
pub fn verify_review_record(
    record: &DcReviewRecord,
    signers: &ReviewSigners,
) -> ReviewRecordVerification {
    let completed = record
        .reviewers
        .iter()
        .filter(|r| r.status == "completed")
        .count();
    let isolation_passed = record.isolation.probe == "passed";
    let mut result = ReviewRecordVerification {
        verified: false,
        signature_valid: false,
        isolation_passed,
        key_id: record.key_id.clone(),
        trusted_signer_count: signers.count(),
        completed_reviewers: completed,
        reason: String::new(),
    };

    if record.schema != REVIEW_RECORD_SCHEMA {
        result.reason = format!(
            "unsupported review record schema {} (expected {REVIEW_RECORD_SCHEMA})",
            record.schema
        );
        return result;
    }

    if signers.count() == 0 {
        result.reason = format!(
            "no review signers are configured in {REVIEW_SIGNERS_REL}, so no review can be trusted"
        );
        return result;
    }

    let Some(verifying_key) = signers.get(&record.key_id) else {
        result.reason = format!(
            "the review is signed by key {:?}, which {REVIEW_SIGNERS_REL} does not trust",
            record.key_id
        );
        return result;
    };

    let sig_raw = match BASE64_STANDARD.decode(record.signature.trim()) {
        Ok(bytes) if bytes.len() == 64 => bytes,
        _ => {
            result.reason = "the review's signature is not a 64-byte ed25519 signature".to_string();
            return result;
        }
    };
    let sig_arr: [u8; 64] = match sig_raw.try_into() {
        Ok(arr) => arr,
        Err(_) => {
            result.reason = "the review's signature length is invalid".to_string();
            return result;
        }
    };
    let signature = Signature::from_bytes(&sig_arr);

    let msg = match review_record_signing_bytes(record) {
        Ok(bytes) => bytes,
        Err(err) => {
            result.reason = err;
            return result;
        }
    };

    if verifying_key.verify_strict(&msg, &signature).is_err() {
        result.reason = format!(
            "the review's signature does not verify against key {:?}: its bytes were changed after it was signed",
            record.key_id
        );
        return result;
    }
    result.signature_valid = true;

    if !isolation_passed {
        result.reason = format!(
            "review isolation probe is {:?} (expected \"passed\")",
            record.isolation.probe
        );
        return result;
    }

    if completed < MIN_INDEPENDENT_REVIEWERS {
        result.reason = format!(
            "review completed {completed} independent reviewer(s), fewer than required {MIN_INDEPENDENT_REVIEWERS}"
        );
        return result;
    }

    result.verified = true;
    result
}

/// Resolves the `manvi` binary and refuses any path that resides inside
/// `canonical_repo` (including symlinks resolving into the repository).
pub fn resolve_manvi_binary_outside_repo(canonical_repo: &Path) -> Result<PathBuf, (String, String)> {
    let Some(resolved) = sidecar::resolve_binary() else {
        return Err((
            "manvi_unavailable".to_string(),
            sidecar::resolve_binary_absence(),
        ));
    };
    validate_external_manvi_path(Path::new(&resolved), canonical_repo)
}

/// Validates that a candidate `manvi` binary path lies strictly outside `canonical_repo`.
pub fn validate_external_manvi_path(
    candidate: &Path,
    canonical_repo: &Path,
) -> Result<PathBuf, (String, String)> {
    if path_is_inside_repo(candidate, canonical_repo) {
        return Err((
            "binary_inside_repo".to_string(),
            format!(
                "Refused manvi binary inside target repository: {}",
                candidate.display()
            ),
        ));
    }
    Ok(candidate.to_path_buf())
}

/// Validates budget envelope and persona constraints before invoking `work.review.pr`.
pub fn validate_review_budget_and_personas(
    budget: &PrReviewBudgetEnvelope,
    personas: &[PrReviewPersona],
) -> Result<(), CommandError> {
    if budget.max_spend_nano_usd <= 0 {
        return Err(CommandError::plain(
            "budget_envelope.max_spend_nano_usd must be strictly positive (> 0); unbudgeted local reviews are refused.",
        ));
    }
    for persona in personas {
        let tier = persona.inference_tier.trim().to_ascii_lowercase();
        if !tier.is_empty() && tier != FLEX_INFERENCE_TIER {
            return Err(CommandError::plain(format!(
                "Persona '{}' inference_tier '{}' is not allowed; work.review.pr requires the 'flex' inference tier.",
                persona.id, persona.inference_tier
            )));
        }
    }
    Ok(())
}

/// Builds validated `PrReviewParams` for `work.review.pr`.
pub fn build_pr_review_params(
    canonical_repo: &Path,
    req: &PrReviewLocalRequest,
) -> Result<PrReviewParams, CommandError> {
    let base = req.base_sha.trim();
    let head = req.head_sha.trim();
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

    let last_reviewed_sha = match req.last_reviewed_sha.as_deref().map(str::trim) {
        Some(s) if !s.is_empty() => {
            if !is_sha40(s) {
                return Err(CommandError::plain(
                    "Invalid last_reviewed_sha: expected a 40-character lowercase hex commit SHA.",
                ));
            }
            s.to_string()
        }
        _ => String::new(),
    };

    let budget_envelope = PrReviewBudgetEnvelope {
        max_spend_nano_usd: req.max_spend_nano_usd,
        ledger_path: String::new(),
        run_id: String::new(),
        envelope_token: String::new(),
    };
    validate_review_budget_and_personas(&budget_envelope, &[])?;

    let auto_fix = if req.auto_fix_enabled {
        Some(PrReviewAutoFixConfig {
            enabled: true,
            is_fork: req.is_fork,
            max_files: 0,
            allow_paths: Vec::new(),
        })
    } else {
        None
    };

    Ok(PrReviewParams {
        checkout_path: canonical_repo.to_string_lossy().into_owned(),
        base_sha: base.to_string(),
        head_sha: head.to_string(),
        last_reviewed_sha,
        repository: req.repository.clone().unwrap_or_default().trim().to_string(),
        pull_number: req.pull_number.unwrap_or(0),
        task_id: req
            .pull_number
            .filter(|&n| n > 0)
            .map(|n| format!("pr-{n}"))
            .unwrap_or_default(),
        devmap_slices: req.devmap_slices.clone(),
        personas: Vec::new(),
        budget_envelope,
        rubric: None,
        auto_fix,
    })
}

/// Evaluates a `PrReviewResult` against `.devcouncil/review_signers.json` and
/// constructs a fail-closed `PrReviewExecutionReport`.
pub fn evaluate_pr_review_result(
    canonical_repo: &Path,
    result: PrReviewResult,
) -> PrReviewExecutionReport {
    let verification = match load_review_signers(canonical_repo) {
        Ok(signers) => verify_review_record(&result.review_record, &signers),
        Err(err) => ReviewRecordVerification {
            verified: false,
            signature_valid: false,
            isolation_passed: result.review_record.isolation.probe == "passed",
            key_id: result.review_record.key_id.clone(),
            trusted_signer_count: 0,
            completed_reviewers: result
                .review_record
                .reviewers
                .iter()
                .filter(|r| r.status == "completed")
                .count(),
            reason: err,
        },
    };

    let (ok, degraded, error_code, error_message) = if !result.ok {
        (
            false,
            true,
            "review_incomplete".to_string(),
            "Multi-persona review did not reach minimum independent reviewer quorum.".to_string(),
        )
    } else if !verification.verified {
        (
            false,
            true,
            if !verification.isolation_passed {
                "isolation_failed".to_string()
            } else {
                "signature_unverified".to_string()
            },
            verification.reason.clone(),
        )
    } else {
        (true, false, String::new(), String::new())
    };

    PrReviewExecutionReport {
        tier: "local-byok".to_string(),
        ok,
        degraded,
        binary_available: true,
        error_code,
        error_message,
        verification,
        result: Some(result),
    }
}

/// Runs `work.review.pr` on the managed Manvi sidecar with strict outside-repo
/// binary isolation, positive budget enforcement, and local Ed25519 verification.
pub fn run_pr_review_local(
    req: PrReviewLocalRequest,
) -> Result<PrReviewExecutionReport, CommandError> {
    let canonical_repo = validate_repo(&req.repo_path)?;
    let params = build_pr_review_params(&canonical_repo, &req)?;

    if let Err((code, msg)) = resolve_manvi_binary_outside_repo(&canonical_repo) {
        return Ok(PrReviewExecutionReport::degraded_error(&code, msg, false));
    }

    let params_val = serde_json::to_value(&params)
        .map_err(|e| CommandError::plain(format!("Failed to encode work.review.pr params: {e}")))?;

    match sidecar::call_typed::<PrReviewResult>(
        OP_WORK_REVIEW_PR,
        Some(params_val),
        PR_REVIEW_TIMEOUT,
    ) {
        Ok(result) => Ok(evaluate_pr_review_result(&canonical_repo, result)),
        Err(HarnessError::NotInstalled(msg)) => Ok(PrReviewExecutionReport::degraded_error(
            "manvi_unavailable",
            msg,
            false,
        )),
        Err(HarnessError::Refused(wire)) => {
            let code = if wire.code == "E_BUDGET_EXCEEDED"
                || wire.message.to_ascii_lowercase().contains("budget")
            {
                "budget_exceeded"
            } else {
                "sidecar_refused"
            };
            Ok(PrReviewExecutionReport::degraded_error(
                code,
                format!("{}: {}", wire.code, wire.message),
                true,
            ))
        }
        Err(HarnessError::Timeout(msg)) => Ok(PrReviewExecutionReport::degraded_error(
            "timeout",
            msg,
            true,
        )),
        Err(err) => Ok(PrReviewExecutionReport::degraded_error(
            err.code(),
            err.message(),
            true,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    const BASE_SHA: &str = "1111111111111111111111111111111111111111";
    const HEAD_SHA: &str = "2222222222222222222222222222222222222222";
    const PREV_SHA: &str = "3333333333333333333333333333333333333333";

    fn sample_signing_key() -> SigningKey {
        SigningKey::from_bytes(&[7u8; 32])
    }

    fn sign_record(record: &mut DcReviewRecord, key_id: &str, signing_key: &SigningKey) {
        record.key_id = key_id.to_string();
        record.signature = String::new();
        let bytes = review_record_signing_bytes(record).expect("signing bytes");
        let sig = signing_key.sign(&bytes);
        record.signature = BASE64_STANDARD.encode(sig.to_bytes());
    }

    fn sample_record(isolation_probe: &str) -> DcReviewRecord {
        DcReviewRecord {
            schema: 1,
            task_id: "pr-42".to_string(),
            acceptance_criterion_id: "pr-multi-persona-review".to_string(),
            subject_hash: "commit-sha256:abcdef0123456789".to_string(),
            criterion_sha256: "a".repeat(64),
            harness: "manvi-serve".to_string(),
            rubric: DcReviewRubric {
                path: ".devcouncil/pr_review_rubric.md".to_string(),
                sha256: "b".repeat(64),
            },
            isolation: DcReviewIsolation {
                probe: isolation_probe.to_string(),
                detail: "isolated single-turn read-only context".to_string(),
            },
            reviewers: vec![
                DcReviewerRun {
                    id: "security-auditor-1".to_string(),
                    persona: "security-auditor".to_string(),
                    model: "us.anthropic.claude-sonnet".to_string(),
                    status: "completed".to_string(),
                    error: String::new(),
                },
                DcReviewerRun {
                    id: "correctness-reviewer-1".to_string(),
                    persona: "correctness-reviewer".to_string(),
                    model: "us.anthropic.claude-sonnet".to_string(),
                    status: "completed".to_string(),
                    error: String::new(),
                },
            ],
            findings: Some(vec![DcReviewFinding {
                id: "f-1".to_string(),
                severity: "major".to_string(),
                summary: "Check null & bounds < 0".to_string(),
                location: "src/auth.rs:42".to_string(),
                resolution: "open".to_string(),
                note: String::new(),
            }]),
            key_id: String::new(),
            signature: String::new(),
        }
    }

    #[test]
    fn enforces_strictly_positive_budget_envelope_and_flex_tier() {
        let zero = PrReviewBudgetEnvelope {
            max_spend_nano_usd: 0,
            ..Default::default()
        };
        assert!(validate_review_budget_and_personas(&zero, &[]).is_err());

        let negative = PrReviewBudgetEnvelope {
            max_spend_nano_usd: -500,
            ..Default::default()
        };
        assert!(validate_review_budget_and_personas(&negative, &[]).is_err());

        let positive = PrReviewBudgetEnvelope {
            max_spend_nano_usd: 50_000_000,
            ..Default::default()
        };
        assert!(validate_review_budget_and_personas(&positive, &[]).is_ok());

        let bad_tier = vec![PrReviewPersona {
            id: "p-1".to_string(),
            persona: "auditor".to_string(),
            inference_tier: "batch".to_string(),
            ..Default::default()
        }];
        assert!(validate_review_budget_and_personas(&positive, &bad_tier).is_err());

        let flex_tier = vec![PrReviewPersona {
            id: "p-1".to_string(),
            persona: "auditor".to_string(),
            inference_tier: "flex".to_string(),
            ..Default::default()
        }];
        assert!(validate_review_budget_and_personas(&positive, &flex_tier).is_ok());
    }

    #[test]
    fn rejects_manvi_binary_inside_inspected_repository() {
        let dir = tempfile::tempdir().unwrap();
        let repo = std::fs::canonicalize(dir.path()).unwrap();
        let inside = repo.join("bin").join("manvi");
        std::fs::create_dir_all(inside.parent().unwrap()).unwrap();
        std::fs::write(&inside, "#!/bin/sh\n").unwrap();

        let err = validate_external_manvi_path(&inside, &repo).unwrap_err();
        assert_eq!(err.0, "binary_inside_repo");

        let outside = dir.path().parent().unwrap().join("manvi-external");
        assert!(validate_external_manvi_path(&outside, &repo).is_ok());
    }

    #[test]
    fn verifies_valid_ed25519_record_and_rejects_tampering() {
        let sk = sample_signing_key();
        let vk = sk.verifying_key();
        let mut record = sample_record("passed");
        sign_record(&mut record, "manvi-local-1", &sk);

        let mut map = HashMap::new();
        map.insert("manvi-local-1".to_string(), vk);
        let signers = ReviewSigners::from_map(map);

        let ok = verify_review_record(&record, &signers);
        assert!(ok.verified, "expected valid record: {ok:?}");
        assert!(ok.signature_valid);
        assert!(ok.isolation_passed);
        assert_eq!(ok.completed_reviewers, 2);

        // Tamper with finding summary after signing -> MUST fail closed.
        let mut tampered = record.clone();
        tampered.findings.as_mut().unwrap()[0].summary = "Tampered summary".to_string();
        let bad = verify_review_record(&tampered, &signers);
        assert!(!bad.verified);
        assert!(!bad.signature_valid);
        assert!(bad.reason.contains("does not verify"));

        // Unknown key_id -> MUST fail closed.
        let mut unknown = record.clone();
        unknown.key_id = "untrusted-key".to_string();
        let bad_key = verify_review_record(&unknown, &signers);
        assert!(!bad_key.verified);
        assert!(bad_key.reason.contains("does not trust"));

        // Empty signers -> MUST fail closed.
        let empty = verify_review_record(&record, &ReviewSigners::default());
        assert!(!empty.verified);
        assert!(empty.reason.contains("no review signers"));
    }

    #[test]
    fn rejects_failed_isolation_probe_even_when_signature_is_valid() {
        let sk = sample_signing_key();
        let vk = sk.verifying_key();
        let mut record = sample_record("failed");
        sign_record(&mut record, "manvi-local-1", &sk);

        let mut map = HashMap::new();
        map.insert("manvi-local-1".to_string(), vk);
        let signers = ReviewSigners::from_map(map);

        let res = verify_review_record(&record, &signers);
        assert!(!res.verified);
        assert!(res.signature_valid);
        assert!(!res.isolation_passed);
        assert!(res.reason.contains("isolation probe"));
    }

    #[test]
    fn loads_review_signers_file_from_repo_and_evaluates_result() {
        let dir = tempfile::tempdir().unwrap();
        let repo = std::fs::canonicalize(dir.path()).unwrap();
        let sk = sample_signing_key();
        let pub_b64 = BASE64_STANDARD.encode(sk.verifying_key().to_bytes());

        let dc_dir = repo.join(".devcouncil");
        std::fs::create_dir_all(&dc_dir).unwrap();
        std::fs::write(
            dc_dir.join("review_signers.json"),
            format!(r#"{{"signers":[{{"key_id":"manvi-1","public_key":"{pub_b64}"}}]}}"#),
        )
        .unwrap();

        let mut record = sample_record("passed");
        sign_record(&mut record, "manvi-1", &sk);
        let review_res = PrReviewResult {
            ok: true,
            review_record: record,
            reviewed_head_sha: HEAD_SHA.to_string(),
            incremental_from_sha: PREV_SHA.to_string(),
            files_reviewed: vec!["src/auth.rs".to_string()],
            files_skipped: vec!["README.md".to_string()],
            budget: PrReviewBudgetSummary {
                ceiling_nano_usd: 100_000_000,
                settled_nano_usd: 12_500_000,
                retained_nano_usd: 0,
                settled_calls: 2,
                input_tokens: 1500,
                output_tokens: 400,
                inference_tier: "flex".to_string(),
            },
            ..Default::default()
        };

        let evaluated = evaluate_pr_review_result(&repo, review_res);
        assert!(evaluated.ok);
        assert!(!evaluated.degraded);
        assert!(evaluated.verification.verified);
        assert_eq!(evaluated.tier, "local-byok");
    }

    #[test]
    fn builds_params_with_devmap_slices_and_incremental_sha() {
        let dir = tempfile::tempdir().unwrap();
        let req = PrReviewLocalRequest {
            repo_path: dir.path().to_string_lossy().into_owned(),
            base_sha: BASE_SHA.to_string(),
            head_sha: HEAD_SHA.to_string(),
            last_reviewed_sha: Some(PREV_SHA.to_string()),
            repository: Some("acme/waylode".to_string()),
            pull_number: Some(42),
            devmap_slices: vec![PrDevMapSlice {
                path: "src/auth.rs".to_string(),
                impacted_symbols: vec!["verify_token".to_string()],
                callers: vec!["src/api.rs:handle_req".to_string()],
                affected_tests: vec!["tests/auth_test.rs".to_string()],
                snippet: String::new(),
            }],
            max_spend_nano_usd: 250_000_000,
            auto_fix_enabled: true,
            is_fork: false,
        };

        let params = build_pr_review_params(dir.path(), &req).expect("valid params");
        assert_eq!(params.base_sha, BASE_SHA);
        assert_eq!(params.head_sha, HEAD_SHA);
        assert_eq!(params.last_reviewed_sha, PREV_SHA);
        assert_eq!(params.devmap_slices.len(), 1);
        assert_eq!(params.budget_envelope.max_spend_nano_usd, 250_000_000);
        assert!(params.auto_fix.as_ref().unwrap().enabled);
    }
}
