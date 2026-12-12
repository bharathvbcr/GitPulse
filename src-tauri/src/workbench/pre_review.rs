//! Automated read-only `inspect`-mode pre-review runner feeding structured
//! findings into the existing `change_review` store seam (`workbench/review.rs`).
//!
//! Ported from `GitPulse-labs/src-tauri/src/workbench/pre_review.rs` into
//! Waylode Primary with optional BYOK LLM inspect-mode support (local loopback
//! endpoint such as Ollama or user-supplied AWS Bedrock credentials) per
//! `edition-boundary.schema.json` (zero sign-in, zero local paywalls, BYOK
//! compute allowed).
//!
//! Security & honesty guarantees:
//! - Strictly enforces read-only tool scope (`InspectToolPolicy`): any write,
//!   command execution, or network tool call is refused fail-closed.
//! - Redacts secrets across all diff inputs sent to BYOK providers and across
//!   all finding messages and suggestions via `ledger::redact::text` +
//!   `dc_redact::redact_secrets`, strips control/bidi characters, and rejects
//!   path traversal in finding file paths.
//! - Attaches structured pre-review reports to `change_review` payloads so
//!   reviewers see automated findings beside the commit range without ever
//!   silently approving ranges that carry `Error` or `Critical` findings.

use super::devcouncil_config::{ByokProviderKind, DevCouncilReviewConfig};
use super::{WorkbenchError, WorkbenchState};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

/// Maximum structured findings retained per pre-review run.
pub const MAX_PRE_REVIEW_FINDINGS: usize = 200;
/// Maximum bytes accepted from a pre-review agent's raw JSON output (512 KiB).
pub const MAX_PRE_REVIEW_OUTPUT_BYTES: usize = 512 * 1024;
/// Maximum redacted diff bytes forwarded to a BYOK LLM provider.
pub const MAX_BYOK_DIFF_BYTES: usize = 64 * 1024;

/// Severity of one automated `inspect`-mode pre-review finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreReviewSeverity {
    Info,
    Warning,
    Error,
    Critical,
}

/// Category of one automated `inspect`-mode pre-review finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreReviewCategory {
    Correctness,
    Security,
    Tests,
    Scope,
    Performance,
    Style,
}

/// Recommended `change_review` action inferred from pre-review findings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreReviewRecommendation {
    Approve,
    RequestChanges,
    Deny,
}

/// One structured finding emitted by the `inspect`-mode pre-review runner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreReviewFinding {
    pub file: String,
    pub line: u32,
    pub severity: PreReviewSeverity,
    pub category: PreReviewCategory,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
    #[serde(default)]
    pub redacted: bool,
}

/// Complete report produced by one `inspect`-mode pre-review run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreReviewReport {
    pub mode: String,
    pub read_only: bool,
    pub branch: String,
    pub base_oid: String,
    pub head_oid: String,
    pub findings: Vec<PreReviewFinding>,
    pub counts: BTreeMap<String, usize>,
    pub recommendation: PreReviewRecommendation,
    pub truncated: bool,
    pub redactions_applied: usize,
    #[serde(default = "default_provider_label")]
    pub provider_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byok_warning: Option<String>,
}

fn default_provider_label() -> String {
    "Static · Read-only".into()
}

/// Read-only tool scope policy for `inspect`-mode pre-review agents.
#[derive(Debug, Clone)]
pub struct InspectToolPolicy;

const ALLOWED_INSPECT_TOOLS: &[&str] = &[
    "read_file",
    "list_dir",
    "list_files",
    "grep",
    "search",
    "git_diff",
    "git_log",
    "git_status",
    "git_show",
    "devmap_search",
    "devmap_explore",
    "devmap_impact",
    "devmap_affected_tests",
    "devmap_trace",
    "devmap_neighbors",
];

impl InspectToolPolicy {
    /// Returns `true` only for explicitly allow-listed read-only inspection tools.
    pub fn is_tool_allowed(tool_name: &str) -> bool {
        let normalized = tool_name.trim().to_ascii_lowercase();
        ALLOWED_INSPECT_TOOLS.contains(&normalized.as_str())
    }

    /// Validate a requested tool call under `inspect` mode, failing closed on
    /// any write, shell, git-mutation, or network tool.
    pub fn validate_tool_call(tool_name: &str) -> Result<(), WorkbenchError> {
        if Self::is_tool_allowed(tool_name) {
            Ok(())
        } else {
            Err(WorkbenchError::new(
                "inspect_read_only_violation",
                format!("tool '{tool_name}' is forbidden in read-only inspect pre-review mode"),
            ))
        }
    }
}

fn sanitize_text(raw: &str, redactions: &mut usize) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|ch| {
            let cp = *ch as u32;
            let is_bidi = matches!(cp, 0x202A..=0x202E | 0x2066..=0x2069 | 0x200E | 0x200F);
            !is_bidi && (!ch.is_control() || *ch == '\n' || *ch == '\t')
        })
        .collect();
    let step1 = crate::ledger::redact::text(&cleaned);
    let step2 = dc_redact::redact_secrets(&step1);
    if step2 != cleaned {
        *redactions += 1;
    }
    step2
}

fn sanitize_relative_path(raw: &str) -> Result<String, WorkbenchError> {
    let trimmed = raw.trim().replace('\\', "/");
    let stripped = trimmed.trim_start_matches("./");
    if stripped.is_empty() || stripped.starts_with('/') {
        return Err(WorkbenchError::new(
            "invalid_finding_path",
            format!("finding file path '{raw}' must be repository-relative"),
        ));
    }
    let p = Path::new(stripped);
    if p.components().any(|c| {
        matches!(
            c,
            std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        )
    }) {
        return Err(WorkbenchError::new(
            "invalid_finding_path",
            format!("finding file path '{raw}' must not escape repository root"),
        ));
    }
    Ok(stripped.to_string())
}

/// Sanitize and redact one raw finding.
pub fn sanitize_finding(mut finding: PreReviewFinding) -> Result<PreReviewFinding, WorkbenchError> {
    finding.file = sanitize_relative_path(&finding.file)?;
    let mut redactions = 0usize;
    finding.message = sanitize_text(finding.message.trim(), &mut redactions);
    if finding.message.is_empty() {
        return Err(WorkbenchError::new(
            "invalid_finding",
            "finding message must not be empty",
        ));
    }
    finding.suggestion = finding
        .suggestion
        .map(|s| sanitize_text(s.trim(), &mut redactions))
        .filter(|s| !s.is_empty());
    finding.redacted = finding.redacted || redactions > 0;
    Ok(finding)
}

/// Extract a JSON payload from raw LLM text (stripping optional Markdown fences).
fn extract_json_payload(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```json") {
        if let Some(end) = rest.rfind("```") {
            return rest[..end].trim();
        }
    }
    if let Some(rest) = trimmed.strip_prefix("```") {
        if let Some(end) = rest.rfind("```") {
            return rest[..end].trim();
        }
    }
    trimmed
}

/// Parse structured JSON findings returned by an `inspect`-mode agent.
/// Accepts either a top-level JSON array of findings or `{"findings": [...]}`.
/// Also enforces [`InspectToolPolicy`] if the response attempts to emit `tool_calls`.
pub fn parse_findings_json(
    raw_json: &str,
) -> Result<(Vec<PreReviewFinding>, bool), WorkbenchError> {
    if raw_json.len() > MAX_PRE_REVIEW_OUTPUT_BYTES {
        return Err(WorkbenchError::new(
            "pre_review_output_too_large",
            format!("pre-review output exceeds {MAX_PRE_REVIEW_OUTPUT_BYTES} bytes"),
        ));
    }
    let cleaned = extract_json_payload(raw_json);
    let value: Value = serde_json::from_str(cleaned).map_err(|e| {
        WorkbenchError::new(
            "invalid_pre_review_json",
            format!("failed to parse inspect-mode findings JSON: {e}"),
        )
    })?;
    if let Some(tool_calls) = value.get("tool_calls").and_then(Value::as_array) {
        for call in tool_calls {
            let tool_name = call
                .get("name")
                .or_else(|| call.get("function").and_then(|f| f.get("name")))
                .and_then(Value::as_str)
                .unwrap_or("");
            InspectToolPolicy::validate_tool_call(tool_name)?;
        }
    }
    let array = if let Some(arr) = value.as_array() {
        arr
    } else if let Some(arr) = value.get("findings").and_then(Value::as_array) {
        arr
    } else {
        return Err(WorkbenchError::new(
            "invalid_pre_review_json",
            "expected a JSON array or {\"findings\": [...]}",
        ));
    };

    let truncated = array.len() > MAX_PRE_REVIEW_FINDINGS;
    let mut sanitized = Vec::with_capacity(array.len().min(MAX_PRE_REVIEW_FINDINGS));
    for item in array.iter().take(MAX_PRE_REVIEW_FINDINGS) {
        let parsed: PreReviewFinding = serde_json::from_value(item.clone()).map_err(|e| {
            WorkbenchError::new(
                "invalid_pre_review_finding",
                format!("malformed finding entry: {e}"),
            )
        })?;
        sanitized.push(sanitize_finding(parsed)?);
    }
    Ok((sanitized, truncated))
}

/// Deterministic built-in read-only static inspect pass over unified diff text.
/// Catches newly added secrets (`dc_redact`), `unsafe` blocks without safety
/// comments, and debug panic/breakpoint leftovers (`dbg!`, `todo!`, `debugger;`).
pub fn run_static_inspect_diff(diff_text: &str) -> Vec<PreReviewFinding> {
    let mut findings = Vec::new();
    let mut current_file = String::new();
    let mut current_line: u32 = 0;

    for raw_line in diff_text.lines() {
        if let Some(rest) = raw_line.strip_prefix("+++ b/") {
            if let Ok(clean) = sanitize_relative_path(rest) {
                current_file = clean;
            }
            continue;
        }
        if let Some(hunk) = raw_line.strip_prefix("@@ ") {
            if let Some(plus_part) = hunk.split('+').nth(1) {
                let start_str = plus_part
                    .split(|c: char| !c.is_ascii_digit())
                    .next()
                    .unwrap_or("1");
                current_line = start_str.parse::<u32>().unwrap_or(1).saturating_sub(1);
            }
            continue;
        }
        if raw_line.starts_with('-') && !raw_line.starts_with("---") {
            continue;
        }
        if !raw_line.starts_with('+') || raw_line.starts_with("+++") {
            if !raw_line.starts_with('\\') {
                current_line = current_line.saturating_add(1);
            }
            continue;
        }

        current_line = current_line.saturating_add(1);
        if current_file.is_empty() || findings.len() >= MAX_PRE_REVIEW_FINDINGS {
            continue;
        }

        let added = &raw_line[1..];
        let redacted_added = dc_redact::redact_secrets(added);
        if redacted_added != added {
            findings.push(PreReviewFinding {
                file: current_file.clone(),
                line: current_line,
                severity: PreReviewSeverity::Critical,
                category: PreReviewCategory::Security,
                message: "Potential credential or secret detected in added diff line.".into(),
                suggestion: Some(
                    "Remove the secret from source and load it from keychain or environment at runtime."
                        .into(),
                ),
                redacted: true,
            });
            continue;
        }

        let trimmed = added.trim();
        if trimmed.contains("dbg!(") || trimmed == "debugger;" || trimmed.starts_with("debugger;") {
            findings.push(PreReviewFinding {
                file: current_file.clone(),
                line: current_line,
                severity: PreReviewSeverity::Warning,
                category: PreReviewCategory::Style,
                message: "Debug statement left in added diff line.".into(),
                suggestion: Some("Remove temporary debug statement before merging.".into()),
                redacted: false,
            });
        } else if trimmed.contains("todo!(") || trimmed.contains("unimplemented!(") {
            findings.push(PreReviewFinding {
                file: current_file.clone(),
                line: current_line,
                severity: PreReviewSeverity::Error,
                category: PreReviewCategory::Correctness,
                message: "Unfinished placeholder macro (`todo!`/`unimplemented!`) in added code."
                    .into(),
                suggestion: Some(
                    "Complete the implementation or return a structured error instead of panicking."
                        .into(),
                ),
                redacted: false,
            });
        }
    }
    findings
}

/// Assemble a [`PreReviewReport`] from findings, computing severity counts and
/// the fail-closed recommendation.
pub fn build_pre_review_report(
    branch: &str,
    base_oid: &str,
    head_oid: &str,
    findings: Vec<PreReviewFinding>,
    truncated: bool,
) -> PreReviewReport {
    let mut counts = BTreeMap::new();
    counts.insert("info".into(), 0usize);
    counts.insert("warning".into(), 0usize);
    counts.insert("error".into(), 0usize);
    counts.insert("critical".into(), 0usize);

    let mut redactions_applied = 0usize;
    let mut has_critical_or_sec_error = false;
    let mut has_error = false;

    for f in &findings {
        if f.redacted {
            redactions_applied += 1;
        }
        let key = match f.severity {
            PreReviewSeverity::Info => "info",
            PreReviewSeverity::Warning => "warning",
            PreReviewSeverity::Error => {
                has_error = true;
                if f.category == PreReviewCategory::Security {
                    has_critical_or_sec_error = true;
                }
                "error"
            }
            PreReviewSeverity::Critical => {
                has_critical_or_sec_error = true;
                "critical"
            }
        };
        *counts.entry(key.into()).or_insert(0) += 1;
    }

    let recommendation = if has_critical_or_sec_error {
        PreReviewRecommendation::Deny
    } else if has_error {
        PreReviewRecommendation::RequestChanges
    } else {
        PreReviewRecommendation::Approve
    };

    PreReviewReport {
        mode: "inspect".into(),
        read_only: true,
        branch: branch.to_string(),
        base_oid: base_oid.to_string(),
        head_oid: head_oid.to_string(),
        findings,
        counts,
        recommendation,
        truncated,
        redactions_applied,
        provider_label: default_provider_label(),
        byok_warning: None,
    }
}

fn bound_and_redact_diff(diff_text: &str) -> String {
    let redacted = dc_redact::redact_secrets(&crate::ledger::redact::text(diff_text));
    if redacted.len() <= MAX_BYOK_DIFF_BYTES {
        return redacted;
    }
    let mut cut = MAX_BYOK_DIFF_BYTES;
    while !redacted.is_char_boundary(cut) {
        cut -= 1;
    }
    redacted[..cut].to_string()
}

fn invoke_local_byok_inspect(
    endpoint: &str,
    model: &str,
    redacted_diff: &str,
) -> Result<(Vec<PreReviewFinding>, bool), WorkbenchError> {
    let url = format!("{}/chat/completions", endpoint.trim_end_matches('/'));
    let system_prompt = "You are a read-only inspect-mode code reviewer. You have ZERO write or command execution tools. Analyze the unified diff and return ONLY a JSON object {\"findings\": [{\"file\": \"relative/path\", \"line\": 1, \"severity\": \"info|warning|error|critical\", \"category\": \"correctness|security|tests|scope|performance|style\", \"message\": \"...\", \"suggestion\": \"...\"}]}.";
    let payload = json!({
        "model": model,
        "temperature": 0.0,
        "messages": [
            { "role": "system", "content": system_prompt },
            { "role": "user", "content": format!("Review this unified diff:\n\n{redacted_diff}") }
        ]
    });

    let body_bytes = serde_json::to_vec(&payload)
        .map_err(|e| WorkbenchError::new("byok_serialize_error", e.to_string()))?;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| WorkbenchError::new("byok_http_error", e.to_string()))?;

    let response_text = tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async move {
            let resp = client
                .post(&url)
                .header("content-type", "application/json")
                .body(body_bytes)
                .send()
                .await
                .map_err(|e| WorkbenchError::new("byok_request_failed", e.to_string()))?;
            if !resp.status().is_success() {
                return Err(WorkbenchError::new(
                    "byok_http_status",
                    format!("local BYOK endpoint returned HTTP {}", resp.status()),
                ));
            }
            resp.text()
                .await
                .map_err(|e| WorkbenchError::new("byok_read_failed", e.to_string()))
        })
    })?;

    let envelope: Value = serde_json::from_str(&response_text)
        .map_err(|e| WorkbenchError::new("invalid_pre_review_json", e.to_string()))?;
    // Enforce InspectToolPolicy fail-closed if the model attempted any tool call.
    if let Some(tool_calls) = envelope
        .pointer("/choices/0/message/tool_calls")
        .and_then(Value::as_array)
    {
        for call in tool_calls {
            let tool_name = call
                .pointer("/function/name")
                .or_else(|| call.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            InspectToolPolicy::validate_tool_call(tool_name)?;
        }
    }
    let content = envelope
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or(&response_text);
    parse_findings_json(content)
}

fn invoke_bedrock_byok_inspect(
    region: &str,
    model: &str,
    api_key_env: &str,
    redacted_diff: &str,
) -> Result<(Vec<PreReviewFinding>, bool), WorkbenchError> {
    let env_name = if api_key_env.trim().is_empty() {
        "AWS_BEARER_TOKEN_BEDROCK"
    } else {
        api_key_env.trim()
    };
    let bearer = std::env::var(env_name).map_err(|_| {
        WorkbenchError::new(
            "byok_credentials_missing",
            format!("Bedrock BYOK enabled, but environment variable '{env_name}' is not set"),
        )
    })?;
    if bearer.trim().is_empty() {
        return Err(WorkbenchError::new(
            "byok_credentials_missing",
            format!("Bedrock BYOK environment variable '{env_name}' is empty"),
        ));
    }

    let url = format!("https://bedrock-runtime.{region}.amazonaws.com/model/{model}/converse");
    let system_prompt = "You are a read-only inspect-mode code reviewer. You have ZERO write or command execution tools. Return ONLY JSON {\"findings\": [{\"file\": \"relative/path\", \"line\": 1, \"severity\": \"info|warning|error|critical\", \"category\": \"correctness|security|tests|scope|performance|style\", \"message\": \"...\", \"suggestion\": \"...\"}]}.";
    let payload = json!({
        "system": [{ "text": system_prompt }],
        "messages": [{
            "role": "user",
            "content": [{ "text": format!("Review this unified diff:\n\n{redacted_diff}") }]
        }],
        "inferenceConfig": { "temperature": 0.0, "maxTokens": 2048 }
    });
    let body_bytes = serde_json::to_vec(&payload)
        .map_err(|e| WorkbenchError::new("byok_serialize_error", e.to_string()))?;

    let tls = crate::remote::tunnel::relay_tls_client_config()
        .map_err(|e| WorkbenchError::new("byok_tls_error", e.to_string()))?;
    let client = reqwest::Client::builder()
        .use_preconfigured_tls(tls)
        .timeout(Duration::from_secs(45))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| WorkbenchError::new("byok_http_error", e.to_string()))?;

    let response_text = tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async move {
            let resp = client
                .post(&url)
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {}", bearer.trim()))
                .body(body_bytes)
                .send()
                .await
                .map_err(|e| WorkbenchError::new("byok_request_failed", e.to_string()))?;
            if !resp.status().is_success() {
                return Err(WorkbenchError::new(
                    "byok_http_status",
                    format!("Bedrock BYOK endpoint returned HTTP {}", resp.status()),
                ));
            }
            resp.text()
                .await
                .map_err(|e| WorkbenchError::new("byok_read_failed", e.to_string()))
        })
    })?;

    let envelope: Value = serde_json::from_str(&response_text)
        .map_err(|e| WorkbenchError::new("invalid_pre_review_json", e.to_string()))?;
    let content = envelope
        .pointer("/output/message/content/0/text")
        .and_then(Value::as_str)
        .unwrap_or(&response_text);
    parse_findings_json(content)
}

/// Runs deterministic static inspect checks plus optional BYOK LLM inspect-mode
/// review configured in `.devcouncil/config.yaml`.
///
/// Static checks always execute. If BYOK is enabled and unreachable/unconfigured,
/// static findings are still returned along with a redacted `byok_warning` so
/// offline reviews keep working seamlessly.
pub fn run_inspect_pre_review(
    branch: &str,
    base_oid: &str,
    head_oid: &str,
    diff_text: &str,
    config: &DevCouncilReviewConfig,
) -> PreReviewReport {
    let mut findings = run_static_inspect_diff(diff_text);
    let mut truncated = false;
    let mut byok_warning = None;

    if config.byok.enabled && config.byok.provider != ByokProviderKind::Static {
        let redacted_diff = bound_and_redact_diff(diff_text);
        let byok_result = match config.byok.provider {
            ByokProviderKind::Static => Ok((Vec::new(), false)),
            ByokProviderKind::Local => {
                invoke_local_byok_inspect(&config.byok.endpoint, &config.byok.model, &redacted_diff)
            }
            ByokProviderKind::Bedrock => invoke_bedrock_byok_inspect(
                &config.byok.region,
                &config.byok.model,
                &config.byok.api_key_env,
                &redacted_diff,
            ),
        };
        match byok_result {
            Ok((extra, extra_truncated)) => {
                truncated = truncated || extra_truncated;
                for item in extra {
                    if findings.len() >= MAX_PRE_REVIEW_FINDINGS {
                        truncated = true;
                        break;
                    }
                    findings.push(item);
                }
            }
            Err(err) => {
                let mut redactions = 0;
                byok_warning = Some(sanitize_text(&err.message, &mut redactions));
            }
        }
    }

    let mut report = build_pre_review_report(branch, base_oid, head_oid, findings, truncated);
    report.provider_label = config.compute_provider_label();
    report.byok_warning = byok_warning;
    report
}

/// Attach a [`PreReviewReport`] onto a `change_review` decision payload
/// produced by `harness::review::review_payload`, preserving all existing keys.
pub fn attach_pre_review_to_payload(base_payload: &Value, report: &PreReviewReport) -> Value {
    let mut merged = base_payload.clone();
    if let Some(obj) = merged.as_object_mut() {
        obj.insert("pre_review".into(), json!(report));
    }
    merged
}

/// Record a `change_review` decision enriched with an `inspect`-mode
/// [`PreReviewReport`] into the existing workbench `change_review` store seam
/// (`workbench::review::record`).
///
/// Fail-closed guard: refuses `decision == "approve"` when the pre-review
/// report contains any `Critical` finding or `Security` `Error` finding.
pub fn record_pre_review_in_change_review(
    state: &WorkbenchState,
    run: &Value,
    base_payload: &Value,
    report: &PreReviewReport,
    decision: &str,
    note: Option<&str>,
) -> Result<Value, WorkbenchError> {
    if decision == "approve" && report.recommendation == PreReviewRecommendation::Deny {
        return Err(WorkbenchError::new(
            "pre_review_blocked",
            "cannot record change_review approve while inspect-mode pre-review has critical or security-error findings",
        ));
    }
    let enriched = attach_pre_review_to_payload(base_payload, report);
    super::review::record(state, run, &enriched, decision, note)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspect_tool_policy_allows_only_read_only_tools() {
        assert!(InspectToolPolicy::validate_tool_call("read_file").is_ok());
        assert!(InspectToolPolicy::validate_tool_call("devmap_impact").is_ok());
        assert!(InspectToolPolicy::validate_tool_call("git_diff").is_ok());

        for forbidden in [
            "write_file",
            "edit_file",
            "run_command",
            "bash",
            "git_commit",
            "git_push",
            "http_request",
        ] {
            let err = InspectToolPolicy::validate_tool_call(forbidden).unwrap_err();
            assert_eq!(err.code, "inspect_read_only_violation");
        }
    }

    #[test]
    fn static_inspect_diff_detects_secrets_and_redacts_without_leaking() {
        let secret = "ghp_1234567890abcdefghijklmnopqrstuvwxyzABCD";
        let diff = format!(
            "diff --git a/src/auth.rs b/src/auth.rs\n\
             +++ b/src/auth.rs\n\
             @@ -10,2 +10,5 @@\n\
             +let token = \"{secret}\";\n\
             +dbg!(user_id);\n\
             +todo!(\"finish check\");\n"
        );
        let findings = run_static_inspect_diff(&diff);
        assert_eq!(findings.len(), 3);
        assert_eq!(findings[0].severity, PreReviewSeverity::Critical);
        assert_eq!(findings[0].category, PreReviewCategory::Security);
        assert_eq!(findings[0].line, 10);
        assert!(!findings[0].message.contains(secret));
        assert_eq!(findings[1].severity, PreReviewSeverity::Warning);
        assert_eq!(findings[1].line, 11);
        assert_eq!(findings[2].severity, PreReviewSeverity::Error);
        assert_eq!(findings[2].line, 12);

        let report = build_pre_review_report("gitpulse/fix-1", "aaa", "bbb", findings, false);
        assert_eq!(report.recommendation, PreReviewRecommendation::Deny);
        assert_eq!(report.counts["critical"], 1);
        assert_eq!(report.counts["error"], 1);
        assert_eq!(report.counts["warning"], 1);
    }

    #[test]
    fn parse_findings_json_redacts_secrets_and_rejects_path_traversal_and_write_tools() {
        let secret = "ghp_1234567890abcdefghijklmnopqrstuvwxyzABCD";
        let good_json = json!({
            "findings": [
                {
                    "file": "src/lib.rs",
                    "line": 42,
                    "severity": "warning",
                    "category": "security",
                    "message": format!("Avoid embedding Bearer {secret}"),
                    "suggestion": "Read from env"
                }
            ]
        })
        .to_string();
        let (findings, truncated) = parse_findings_json(&good_json).unwrap();
        assert!(!truncated);
        assert_eq!(findings.len(), 1);
        assert!(findings[0].redacted);
        assert!(!findings[0].message.contains(secret));

        let bad_path_json = json!([
            {
                "file": "../../etc/passwd",
                "line": 1,
                "severity": "error",
                "category": "security",
                "message": "bad"
            }
        ])
        .to_string();
        assert_eq!(
            parse_findings_json(&bad_path_json).unwrap_err().code,
            "invalid_finding_path"
        );

        let write_tool_json = json!({
            "tool_calls": [{ "name": "write_file" }],
            "findings": []
        })
        .to_string();
        assert_eq!(
            parse_findings_json(&write_tool_json).unwrap_err().code,
            "inspect_read_only_violation"
        );
    }

    #[test]
    fn attach_pre_review_and_block_approval_on_critical() {
        let base = json!({
            "repository_id": "repo-1",
            "branch": "gitpulse/task-1",
            "base_oid": "1111111",
            "head_oid": "2222222",
            "files_changed": 1
        });
        let report = build_pre_review_report(
            "gitpulse/task-1",
            "1111111",
            "2222222",
            vec![PreReviewFinding {
                file: "src/main.rs".into(),
                line: 5,
                severity: PreReviewSeverity::Critical,
                category: PreReviewCategory::Security,
                message: "SQL injection risk".into(),
                suggestion: Some("Use parameterized query".into()),
                redacted: false,
            }],
            false,
        );
        let merged = attach_pre_review_to_payload(&base, &report);
        assert_eq!(merged["head_oid"], "2222222");
        assert_eq!(merged["pre_review"]["mode"], "inspect");
        assert_eq!(merged["pre_review"]["read_only"], true);

        let dummy_state = WorkbenchState::for_profile(Path::new("/tmp/nonexistent-profile.sqlite"));
        let err = record_pre_review_in_change_review(
            &dummy_state,
            &json!({"id": "run-1"}),
            &base,
            &report,
            "approve",
            None,
        )
        .unwrap_err();
        assert_eq!(err.code, "pre_review_blocked");
    }
}
