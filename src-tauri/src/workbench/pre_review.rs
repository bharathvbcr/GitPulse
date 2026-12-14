//! Automated read-only `inspect`-mode pre-review runner feeding structured
//! findings into the existing `change_review` store seam (`workbench/review.rs`).
//!
//! Security & honesty guarantees:
//! - Strictly enforces read-only tool scope (`InspectToolPolicy`): any write,
//!   command execution, or network tool call is refused.
//! - Redacts secrets across all finding messages and suggestions via
//!   `ledger::redact::text` + `dc_redact::redact_secrets`, strips control/bidi
//!   characters, and rejects path traversal in finding file paths.
//! - Attaches structured pre-review reports to `change_review` payloads so
//!   reviewers see automated findings beside the commit range without ever
//!   silently approving ranges that carry `Error` or `Critical` findings.

use super::{WorkbenchError, WorkbenchState};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

/// Maximum structured findings retained per pre-review run.
pub const MAX_PRE_REVIEW_FINDINGS: usize = 200;
/// Maximum bytes accepted from a pre-review agent's raw JSON output (512 KiB).
pub const MAX_PRE_REVIEW_OUTPUT_BYTES: usize = 512 * 1024;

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
    #[serde(default)]
    pub degraded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degraded_reason: Option<String>,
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

/// Parse structured JSON findings returned by an `inspect`-mode agent.
/// Accepts either a top-level JSON array of findings or `{"findings": [...]}`.
pub fn parse_findings_json(
    raw_json: &str,
) -> Result<(Vec<PreReviewFinding>, bool), WorkbenchError> {
    if raw_json.len() > MAX_PRE_REVIEW_OUTPUT_BYTES {
        return Err(WorkbenchError::new(
            "pre_review_output_too_large",
            format!("pre-review output exceeds {MAX_PRE_REVIEW_OUTPUT_BYTES} bytes"),
        ));
    }
    let value: Value = serde_json::from_str(raw_json.trim()).map_err(|e| {
        WorkbenchError::new(
            "invalid_pre_review_json",
            format!("failed to parse inspect-mode findings JSON: {e}"),
        )
    })?;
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
/// Catches newly added secrets (`dc_redact`), debug panic/breakpoint leftovers
/// (`dbg!`, `debugger;`), and placeholder macros (`todo!`, `unimplemented!`).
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
            // Format: @@ -a,b +c,d @@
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
    build_pre_review_report_with_degraded(
        branch, base_oid, head_oid, findings, truncated, false, None,
    )
}

/// Assemble a [`PreReviewReport`] with explicit degradation metadata.
/// A degraded run never yields `PreReviewRecommendation::Approve`.
pub fn build_pre_review_report_with_degraded(
    branch: &str,
    base_oid: &str,
    head_oid: &str,
    findings: Vec<PreReviewFinding>,
    truncated: bool,
    degraded: bool,
    degraded_reason: Option<String>,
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
    } else if has_error || degraded {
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
        degraded,
        degraded_reason,
    }
}

fn map_pr_gate_finding(item: &crate::github::pr_gate::PrGateFindingItem) -> PreReviewFinding {
    let mut redactions = 0usize;
    let file = sanitize_relative_path(&item.path).unwrap_or_else(|_| "(pull request)".into());
    let line = u32::try_from(item.line.max(1)).unwrap_or(1);
    let gap_lower = item.gap_type.to_ascii_lowercase();
    let category = if item.hard_safety
        || gap_lower.contains("secret")
        || gap_lower.contains("security")
        || gap_lower.contains("cred")
    {
        PreReviewCategory::Security
    } else if gap_lower.contains("test") || gap_lower.contains("coverage") {
        PreReviewCategory::Tests
    } else if gap_lower.contains("perf") {
        PreReviewCategory::Performance
    } else if gap_lower.contains("style") || gap_lower.contains("lint") {
        PreReviewCategory::Style
    } else {
        PreReviewCategory::Correctness
    };
    let severity = if item.hard_safety || item.severity.eq_ignore_ascii_case("critical") {
        PreReviewSeverity::Critical
    } else if item.blocking || item.severity.eq_ignore_ascii_case("error") {
        PreReviewSeverity::Error
    } else if item.severity.eq_ignore_ascii_case("info") {
        PreReviewSeverity::Info
    } else {
        PreReviewSeverity::Warning
    };
    let message = sanitize_text(&item.message, &mut redactions);
    PreReviewFinding {
        file,
        line,
        severity,
        category,
        message,
        suggestion: None,
        redacted: redactions > 0 || !item.evidence_redacted.is_empty(),
    }
}

/// Reads the unified diff for `base_oid..head_oid` from `repo` when the caller
/// did not supply `diff_text` directly, so the static fallback inspects the
/// actual committed range rather than an empty string.
fn read_local_range_diff(repo: &str, base_oid: &str, head_oid: &str) -> String {
    let Ok(canonical) = crate::engine::git_cli::validate_repo(repo) else {
        return String::new();
    };
    let range = format!("{}..{}", base_oid.trim(), head_oid.trim());
    crate::engine::git_cli::git_text(&canonical, &["diff", "--no-color", &range])
        .unwrap_or_default()
}

/// Runs pre-review verification, delegating to `devcouncil pr-gate` when
/// `repo_path` is provided and the binary is available, and falling back to
/// `run_static_inspect_diff` with `degraded = true` when the binary is absent.
pub fn run_pre_review_scan_for_repo(
    branch: &str,
    base_oid: &str,
    head_oid: &str,
    diff_text: &str,
    repo_path: Option<&str>,
) -> PreReviewReport {
    if let Some(repo) = repo_path.map(str::trim).filter(|p| !p.is_empty()) {
        if crate::github::pr_gate::is_sha40(base_oid.trim())
            && crate::github::pr_gate::is_sha40(head_oid.trim())
        {
            match crate::github::pr_gate::run_pr_gate_local(repo, base_oid, head_oid) {
                Ok(gate_report) if gate_report.binary_available => {
                    let findings: Vec<PreReviewFinding> = gate_report
                        .findings
                        .iter()
                        .take(MAX_PRE_REVIEW_FINDINGS)
                        .map(map_pr_gate_finding)
                        .collect();
                    let truncated = gate_report.findings.len() > MAX_PRE_REVIEW_FINDINGS;
                    let is_degraded = gate_report.exit_code == 2
                        || gate_report.outcome == "error"
                        || !gate_report.degraded.is_empty()
                        || !gate_report.blast.degraded.is_empty();
                    let degraded_reason = if is_degraded {
                        let detail = gate_report
                            .degraded
                            .iter()
                            .map(|d| format!("{}: {}", d.code, d.message))
                            .collect::<Vec<_>>()
                            .join("; ");
                        Some(if detail.is_empty() {
                            format!(
                                "devcouncil pr-gate exited with code {} (degraded).",
                                gate_report.exit_code
                            )
                        } else {
                            detail
                        })
                    } else {
                        None
                    };
                    return build_pre_review_report_with_degraded(
                        branch,
                        base_oid,
                        head_oid,
                        findings,
                        truncated,
                        is_degraded,
                        degraded_reason,
                    );
                }
                Ok(gate_report) => {
                    let owned_diff;
                    let effective_diff = if diff_text.trim().is_empty() {
                        owned_diff = read_local_range_diff(repo, base_oid, head_oid);
                        owned_diff.as_str()
                    } else {
                        diff_text
                    };
                    let fallback = run_static_inspect_diff(effective_diff);
                    let reason = gate_report
                        .degraded
                        .first()
                        .map(|d| format!("{} — fell back to static diff inspection.", d.message))
                        .unwrap_or_else(|| {
                            "devcouncil binary unavailable — fell back to static diff inspection."
                                .to_string()
                        });
                    return build_pre_review_report_with_degraded(
                        branch,
                        base_oid,
                        head_oid,
                        fallback,
                        false,
                        true,
                        Some(reason),
                    );
                }
                Err(err) => {
                    let owned_diff;
                    let effective_diff = if diff_text.trim().is_empty() {
                        owned_diff = read_local_range_diff(repo, base_oid, head_oid);
                        owned_diff.as_str()
                    } else {
                        diff_text
                    };
                    let fallback = run_static_inspect_diff(effective_diff);
                    return build_pre_review_report_with_degraded(
                        branch,
                        base_oid,
                        head_oid,
                        fallback,
                        false,
                        true,
                        Some(format!(
                            "devcouncil pr-gate failed ({}) — fell back to static diff inspection.",
                            err.message()
                        )),
                    );
                }
            }
        }
    }

    let findings = run_static_inspect_diff(diff_text);
    build_pre_review_report(branch, base_oid, head_oid, findings, false)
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
/// report recommends `Deny` or carries any `Critical` or `Security` `Error`
/// finding.
pub fn record_pre_review_in_change_review(
    state: &WorkbenchState,
    run: &Value,
    base_payload: &Value,
    report: &PreReviewReport,
    decision: &str,
    note: Option<&str>,
) -> Result<Value, WorkbenchError> {
    let has_blocking_finding = report.findings.iter().any(|f| {
        f.severity == PreReviewSeverity::Critical
            || (f.severity == PreReviewSeverity::Error && f.category == PreReviewCategory::Security)
    });
    if decision == "approve"
        && (report.recommendation == PreReviewRecommendation::Deny || has_blocking_finding)
    {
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
    fn parse_findings_json_redacts_secrets_and_rejects_path_traversal() {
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

    #[test]
    fn degraded_pre_review_never_recommends_approve() {
        let report = build_pre_review_report_with_degraded(
            "feat/pr-gate",
            &"1".repeat(40),
            &"2".repeat(40),
            Vec::new(),
            false,
            true,
            Some("devcouncil binary unavailable — fell back to static diff inspection.".into()),
        );
        assert!(report.degraded);
        assert_eq!(
            report.recommendation,
            PreReviewRecommendation::RequestChanges
        );
    }
}
