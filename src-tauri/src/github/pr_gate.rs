//! Read-only runner for the external Go `devcouncil pr-gate` CLI.
//!
//! Security and honesty invariants:
//! - Both `base_sha` and `head_sha` are validated as strict 40-character
//!   lowercase hex before spawning any process (never option-like or branch
//!   names).
//! - The `devcouncil` binary is resolved strictly outside the target
//!   repository path (matching `DevCouncil/backend/go_orchestrator/cmd/devcouncil/prgate.go`).
//! - Runs through `crate::engine::process::run_captured` with a bounded
//!   timeout (120s) and output cap (2 MiB) — never raw `std::process::Command`.
//! - Exit code `2`, missing binary, repo-local binary refusal, timeout,
//!   non-empty `degraded` list, or malformed JSON ALWAYS yield `outcome = "error"`
//!   and `exit_code = 2` (or actual non-zero code) — never a passing state.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize};

use crate::engine::git_cli::validate_repo;
use crate::engine::process::{self, RunOutcome};
use crate::ipc_error::CommandError;
use crate::tool_install::release::app_bin_dir_path;

pub const PR_GATE_SCHEMA_VERSION: &str = "devcouncil.pr_gate/v1";
pub const PR_GATE_STATUS_CONTEXT: &str = "devcouncil/pr-gate";
const WAYLODE_DEVCOUNCIL_ENV: &str = "WAYLODE_DEVCOUNCIL_BIN";
const GITPULSE_DEVCOUNCIL_ENV: &str = "GITPULSE_DEVCOUNCIL_BIN";
const DEVCOUNCIL_BIN_NAME: &str = if cfg!(windows) {
    "devcouncil.exe"
} else {
    "devcouncil"
};
const PR_GATE_TIMEOUT: Duration = Duration::from_secs(120);
const PR_GATE_OUTPUT_CAP: usize = 2 * 1024 * 1024;
const MAX_DEGRADED_MESSAGE_BYTES: usize = 1024;

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: Deserializer<'de>,
{
    let opt = Option::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

fn default_true() -> bool {
    true
}

/// Strict 40-character lowercase hex commit SHA check.
pub fn is_sha40(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrGateSummaryCounts {
    #[serde(default)]
    pub changed_files: u64,
    #[serde(default)]
    pub blocking_findings: u64,
    #[serde(default)]
    pub advisory_findings: u64,
    #[serde(default)]
    pub hard_safety: u64,
    #[serde(default)]
    pub stub_allowed: u64,
    #[serde(default)]
    pub degraded: u64,
    #[serde(default)]
    pub notices: u64,
    #[serde(default)]
    pub sensitive_paths: u64,
    #[serde(default)]
    pub dependency_paths: u64,
    #[serde(default)]
    pub affected_tests: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrGateCoverageSummary {
    #[serde(default)]
    pub measured: bool,
    #[serde(default)]
    pub status: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrGateDegradedItem {
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrGateNoticeItem {
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrGateBlastQualification {
    #[serde(default)]
    pub available: bool,
    #[serde(default)]
    pub complete: bool,
    #[serde(default)]
    pub head_sha: String,
    #[serde(default)]
    pub error: bool,
    #[serde(default)]
    pub error_code: String,
    #[serde(default)]
    pub changed_files_count: u64,
    #[serde(default)]
    pub seeds_count: u64,
    #[serde(default)]
    pub impacted_count: u64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub affected_tests: Vec<String>,
    #[serde(default)]
    pub unattributed_count: u64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub degraded: Vec<PrGateDegradedItem>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub notices: Vec<PrGateNoticeItem>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrGateFindingItem {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub gap_type: String,
    #[serde(default)]
    pub severity: String,
    #[serde(default)]
    pub blocking: bool,
    #[serde(default)]
    pub hard_safety: bool,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub line: u64,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub evidence_redacted: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrGateStubAllowedItem {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub line: u64,
}

/// Canonical `devcouncil.pr_gate/v1` JSON report returned by [`run_pr_gate_local`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrGateLocalReport {
    #[serde(default)]
    pub schema: String,
    #[serde(default)]
    pub outcome: String,
    #[serde(default)]
    pub exit_code: i32,
    #[serde(default)]
    pub should_post: bool,
    #[serde(default)]
    pub status_context: String,
    #[serde(default)]
    pub status_state: String,
    #[serde(default)]
    pub status_description: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub base_sha: String,
    #[serde(default)]
    pub head_sha: String,
    #[serde(default)]
    pub merge_base_sha: String,
    #[serde(default)]
    pub error_code: String,
    #[serde(default)]
    pub summary: PrGateSummaryCounts,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub gates_run: Vec<String>,
    #[serde(default)]
    pub coverage: PrGateCoverageSummary,
    #[serde(default)]
    pub blast: PrGateBlastQualification,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub findings: Vec<PrGateFindingItem>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub stub_allowed: Vec<PrGateStubAllowedItem>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub degraded: Vec<PrGateDegradedItem>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub notices: Vec<PrGateNoticeItem>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub sensitive_paths: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub dependency_paths: Vec<String>,
    #[serde(default = "default_true")]
    pub binary_available: bool,
}

impl PrGateLocalReport {
    pub fn degraded_error(
        base_sha: &str,
        head_sha: &str,
        exit_code: i32,
        error_code: &str,
        message: impl Into<String>,
        binary_available: bool,
    ) -> Self {
        let msg = truncate_message(message.into());
        let item = PrGateDegradedItem {
            code: error_code.to_string(),
            path: String::new(),
            message: msg.clone(),
        };
        Self {
            schema: PR_GATE_SCHEMA_VERSION.to_string(),
            outcome: "error".to_string(),
            exit_code: if exit_code == 0 { 2 } else { exit_code },
            should_post: false,
            status_context: PR_GATE_STATUS_CONTEXT.to_string(),
            status_state: "error".to_string(),
            status_description: msg,
            mode: "enforce".to_string(),
            base_sha: base_sha.to_string(),
            head_sha: head_sha.to_string(),
            merge_base_sha: String::new(),
            error_code: error_code.to_string(),
            summary: PrGateSummaryCounts {
                degraded: 1,
                ..PrGateSummaryCounts::default()
            },
            gates_run: Vec::new(),
            coverage: PrGateCoverageSummary {
                measured: false,
                status: "unavailable".to_string(),
            },
            blast: PrGateBlastQualification::default(),
            findings: Vec::new(),
            stub_allowed: Vec::new(),
            degraded: vec![item],
            notices: Vec::new(),
            sensitive_paths: Vec::new(),
            dependency_paths: Vec::new(),
            binary_available,
        }
    }

    /// Returns `true` only when the gate ran cleanly with exit code 0,
    /// `outcome == "success"`, and zero degraded items.
    pub fn is_clean_pass(&self) -> bool {
        self.outcome == "success"
            && self.exit_code == 0
            && self.degraded.is_empty()
            && self.blast.degraded.is_empty()
    }
}

fn truncate_message(message: String) -> String {
    let trimmed = message.trim().to_string();
    if trimmed.len() <= MAX_DEGRADED_MESSAGE_BYTES {
        return trimmed;
    }
    process::byte_tail(trimmed.as_bytes(), MAX_DEGRADED_MESSAGE_BYTES)
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|meta| meta.is_file())
        .unwrap_or(false)
}

/// Returns `true` when `candidate` resolves inside `canonical_repo` (including
/// symlinks pointing inside the repo). Matches DevCouncil's security rule that
/// verification binaries must never be loaded from the untrusted repository tree.
pub(crate) fn path_is_inside_repo(candidate: &Path, canonical_repo: &Path) -> bool {
    if candidate.starts_with(canonical_repo) {
        return true;
    }
    if let Ok(canon_bin) = std::fs::canonicalize(candidate) {
        if canon_bin.starts_with(canonical_repo) {
            return true;
        }
    }
    false
}

enum BinaryResolution {
    Found(PathBuf),
    Missing(String),
    RejectedInsideRepo(String),
}

fn resolve_devcouncil_binary_outside_repo(canonical_repo: &Path) -> BinaryResolution {
    if let Some(explicit) =
        crate::env_compat::var_compat(WAYLODE_DEVCOUNCIL_ENV, GITPULSE_DEVCOUNCIL_ENV)
    {
        let path = PathBuf::from(&explicit);
        if path_is_inside_repo(&path, canonical_repo) {
            return BinaryResolution::RejectedInsideRepo(format!(
                "Refused devcouncil binary inside target repository: {}",
                path.display()
            ));
        }
        if is_executable_file(&path) {
            return BinaryResolution::Found(path);
        }
        return BinaryResolution::Missing(format!(
            "Configured devcouncil binary is missing or not executable: {}",
            path.display()
        ));
    }

    if let Ok(bin_dir) = app_bin_dir_path() {
        let bundled = bin_dir.join(DEVCOUNCIL_BIN_NAME);
        if is_executable_file(&bundled) && !path_is_inside_repo(&bundled, canonical_repo) {
            return BinaryResolution::Found(bundled);
        }
    }

    if let Some(found) = process::find_external_tool("devcouncil") {
        let path = PathBuf::from(&found);
        if path_is_inside_repo(&path, canonical_repo) {
            return BinaryResolution::RejectedInsideRepo(format!(
                "Refused devcouncil binary resolved inside target repository: {}",
                path.display()
            ));
        }
        if is_executable_file(&path) {
            return BinaryResolution::Found(path);
        }
    }

    BinaryResolution::Missing(
        "devcouncil binary is not installed or not on PATH. Install DevCouncil outside this repository to run local PR Gate checks."
            .to_string(),
    )
}

/// Parses `devcouncil pr-gate --format json` stdout and reconciles exit codes
/// (`0`, `1`, `2`, etc.) so degraded or failed runs never report as passed.
pub(crate) fn parse_pr_gate_output(
    stdout: &str,
    stderr: &str,
    status_code: i32,
    truncated: bool,
    base_sha: &str,
    head_sha: &str,
) -> PrGateLocalReport {
    if truncated {
        return PrGateLocalReport::degraded_error(
            base_sha,
            head_sha,
            if status_code == 0 { 2 } else { status_code },
            "output_truncated",
            "devcouncil pr-gate output exceeded the capture limit and was truncated.",
            true,
        );
    }

    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        let detail = if stderr.trim().is_empty() {
            format!("devcouncil pr-gate exited with code {status_code} and produced no report.")
        } else {
            format!(
                "devcouncil pr-gate exited with code {status_code}: {}",
                truncate_message(stderr.to_string())
            )
        };
        return PrGateLocalReport::degraded_error(
            base_sha,
            head_sha,
            if status_code == 0 { 2 } else { status_code },
            "empty_report",
            detail,
            true,
        );
    }

    let mut report: PrGateLocalReport = match serde_json::from_str(trimmed) {
        Ok(parsed) => parsed,
        Err(err) => {
            return PrGateLocalReport::degraded_error(
                base_sha,
                head_sha,
                if status_code == 0 { 2 } else { status_code },
                "invalid_report",
                format!("Could not parse devcouncil pr-gate JSON report: {err}"),
                true,
            );
        }
    };

    if report.schema != PR_GATE_SCHEMA_VERSION {
        return PrGateLocalReport::degraded_error(
            base_sha,
            head_sha,
            if status_code == 0 { 2 } else { status_code },
            "unsupported_schema",
            format!(
                "Unsupported PR Gate report schema '{}' (expected '{}').",
                report.schema, PR_GATE_SCHEMA_VERSION
            ),
            true,
        );
    }

    report.binary_available = true;
    if report.base_sha.is_empty() {
        report.base_sha = base_sha.to_string();
    }
    if report.head_sha.is_empty() {
        report.head_sha = head_sha.to_string();
    }
    if report.status_context.is_empty() {
        report.status_context = PR_GATE_STATUS_CONTEXT.to_string();
    }

    // Reconcile process exit code and degraded signals: exit code 2 (or any
    // unexpected non-zero code, or non-empty degraded items) must NEVER read
    // as passed.
    let has_degraded = !report.degraded.is_empty() || !report.blast.degraded.is_empty();
    match status_code {
        0 => {
            if has_degraded || report.outcome == "error" {
                report.outcome = "error".to_string();
                report.exit_code = 2;
                if report.error_code.is_empty() {
                    report.error_code = "degraded".to_string();
                }
            } else {
                report.exit_code = 0;
                if report.outcome.is_empty() {
                    report.outcome = "success".to_string();
                }
            }
        }
        1 => {
            report.exit_code = 1;
            if report.outcome != "error" {
                report.outcome = "failure".to_string();
            }
        }
        other => {
            report.exit_code = other;
            report.outcome = "error".to_string();
            if report.error_code.is_empty() {
                report.error_code = if other == 2 {
                    "degraded".to_string()
                } else {
                    format!("exit_{other}")
                };
            }
            if report.degraded.is_empty() {
                let detail = if !stderr.trim().is_empty() {
                    truncate_message(stderr.to_string())
                } else if !report.status_description.trim().is_empty() {
                    report.status_description.clone()
                } else {
                    format!("devcouncil pr-gate exited with code {other} (degraded/incomplete).")
                };
                report.degraded.push(PrGateDegradedItem {
                    code: report.error_code.clone(),
                    path: String::new(),
                    message: detail,
                });
                report.summary.degraded = report.degraded.len() as u64;
            }
        }
    }

    report
}

/// Runs `devcouncil pr-gate --base <base_sha> --head <head_sha> --repo <path> --format json`
/// read-only against a validated repository.
pub fn run_pr_gate_local(
    repo_path: &str,
    base_sha: &str,
    head_sha: &str,
) -> Result<PrGateLocalReport, CommandError> {
    let base = base_sha.trim();
    let head = head_sha.trim();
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

    let canonical_repo = validate_repo(repo_path)?;
    let bin_path = match resolve_devcouncil_binary_outside_repo(&canonical_repo) {
        BinaryResolution::Found(p) => p,
        BinaryResolution::Missing(msg) => {
            return Ok(PrGateLocalReport::degraded_error(
                base,
                head,
                2,
                "devcouncil_unavailable",
                msg,
                false,
            ));
        }
        BinaryResolution::RejectedInsideRepo(msg) => {
            return Ok(PrGateLocalReport::degraded_error(
                base,
                head,
                2,
                "binary_inside_repo",
                msg,
                false,
            ));
        }
    };

    let program = bin_path.to_string_lossy().into_owned();
    let repo_arg = canonical_repo.to_string_lossy().into_owned();
    let args = [
        "pr-gate", "--base", base, "--head", head, "--repo", &repo_arg, "--format", "json",
    ];

    match process::run_captured(
        &program,
        &args,
        Some(&canonical_repo),
        PR_GATE_TIMEOUT,
        &[],
        PR_GATE_OUTPUT_CAP,
    ) {
        Ok(RunOutcome::Finished(run)) => Ok(parse_pr_gate_output(
            &run.stdout_tail,
            &run.stderr_tail,
            run.status_code,
            run.truncated,
            base,
            head,
        )),
        Ok(RunOutcome::TimedOut(elapsed)) => Ok(PrGateLocalReport::degraded_error(
            base,
            head,
            2,
            "timeout",
            format!("devcouncil pr-gate timed out after {}s.", elapsed.as_secs()),
            true,
        )),
        Err(err) => Ok(PrGateLocalReport::degraded_error(
            base,
            head,
            2,
            "spawn_failed",
            format!("Failed to run devcouncil pr-gate: {}", err.message()),
            false,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE_SHA: &str = "1111111111111111111111111111111111111111";
    const HEAD_SHA: &str = "2222222222222222222222222222222222222222";

    fn sample_json(outcome: &str, exit_code: i32, degraded_json: &str) -> String {
        format!(
            r#"{{
  "schema": "devcouncil.pr_gate/v1",
  "outcome": "{outcome}",
  "exit_code": {exit_code},
  "should_post": true,
  "status_context": "devcouncil/pr-gate",
  "status_state": "{outcome}",
  "status_description": "summary",
  "mode": "enforce",
  "base_sha": "{BASE_SHA}",
  "head_sha": "{HEAD_SHA}",
  "merge_base_sha": "{BASE_SHA}",
  "summary": {{
    "changed_files": 2,
    "blocking_findings": 1,
    "advisory_findings": 0,
    "hard_safety": 0,
    "stub_allowed": 0,
    "degraded": 0,
    "notices": 0,
    "sensitive_paths": 1,
    "dependency_paths": 1,
    "affected_tests": 1
  }},
  "gates_run": ["secrets", "stubs", "blast"],
  "coverage": {{ "measured": false, "status": "not_provided" }},
  "blast": {{
    "available": true,
    "complete": true,
    "head_sha": "{HEAD_SHA}",
    "changed_files_count": 2,
    "seeds_count": 3,
    "impacted_count": 5,
    "affected_tests": ["tests/auth.test.ts"],
    "unattributed_count": 0,
    "degraded": [],
    "notices": []
  }},
  "findings": [
    {{
      "id": "f-1",
      "gap_type": "stub",
      "severity": "error",
      "blocking": true,
      "hard_safety": false,
      "path": "src/auth.ts",
      "line": 14,
      "message": "Unfinished stub detected"
    }}
  ],
  "stub_allowed": [],
  "degraded": {degraded_json},
  "notices": [],
  "sensitive_paths": ["src/auth.ts"],
  "dependency_paths": ["package.json"]
}}"#
        )
    }

    #[test]
    fn validates_strict_40_char_lowercase_hex_shas() {
        assert!(is_sha40(BASE_SHA));
        assert!(is_sha40("0123456789abcdef0123456789abcdef01234567"));
        assert!(!is_sha40(""));
        assert!(!is_sha40("HEAD"));
        assert!(!is_sha40("--base"));
        assert!(!is_sha40("111111111111111111111111111111111111111G"));
        assert!(!is_sha40("111111111111111111111111111111111111111A"));
        assert!(!is_sha40("111111111111111111111111111111111111111"));
    }

    #[test]
    fn rejects_invalid_shas_before_repo_validation() {
        let err = run_pr_gate_local("/nonexistent", "--evil", HEAD_SHA).unwrap_err();
        assert!(err.message().contains("Invalid base commit SHA"));

        let err2 = run_pr_gate_local("/nonexistent", BASE_SHA, "main").unwrap_err();
        assert!(err2.message().contains("Invalid head commit SHA"));
    }

    #[test]
    fn rejects_binary_inside_repository_path() {
        let dir = tempfile::tempdir().unwrap();
        let repo = std::fs::canonicalize(dir.path()).unwrap();
        let inside = repo.join("bin").join("devcouncil");
        std::fs::create_dir_all(inside.parent().unwrap()).unwrap();
        std::fs::write(&inside, "#!/bin/sh\n").unwrap();

        assert!(path_is_inside_repo(&inside, &repo));
        let outside = dir.path().parent().unwrap().join("devcouncil-outside");
        assert!(!path_is_inside_repo(&outside, &repo));
    }

    #[test]
    fn parses_exit_code_0_1_and_2_honestly() {
        let pass_json = sample_json("success", 0, "[]");
        let pass = parse_pr_gate_output(&pass_json, "", 0, false, BASE_SHA, HEAD_SHA);
        assert_eq!(pass.outcome, "success");
        assert_eq!(pass.exit_code, 0);
        assert!(pass.is_clean_pass());
        assert!(pass.binary_available);
        assert_eq!(pass.gates_run, vec!["secrets", "stubs", "blast"]);
        assert_eq!(pass.sensitive_paths, vec!["src/auth.ts"]);
        assert_eq!(pass.dependency_paths, vec!["package.json"]);

        let fail_json = sample_json("failure", 1, "[]");
        let fail = parse_pr_gate_output(&fail_json, "", 1, false, BASE_SHA, HEAD_SHA);
        assert_eq!(fail.outcome, "failure");
        assert_eq!(fail.exit_code, 1);
        assert!(!fail.is_clean_pass());
        assert_eq!(fail.findings.len(), 1);

        // Exit code 2 MUST NEVER read as success, even if JSON claimed success.
        let degraded_json = sample_json("success", 0, "[]");
        let degraded = parse_pr_gate_output(
            &degraded_json,
            "missing base commit",
            2,
            false,
            BASE_SHA,
            HEAD_SHA,
        );
        assert_eq!(degraded.outcome, "error");
        assert_eq!(degraded.exit_code, 2);
        assert!(!degraded.is_clean_pass());
        assert!(!degraded.degraded.is_empty());

        // Non-empty degraded items with exit 0 also downgrade to error/2.
        let partial_json = sample_json(
            "success",
            0,
            r#"[{"code":"devmap_missing","path":"","message":"devmap unavailable"}]"#,
        );
        let partial = parse_pr_gate_output(&partial_json, "", 0, false, BASE_SHA, HEAD_SHA);
        assert_eq!(partial.outcome, "error");
        assert_eq!(partial.exit_code, 2);
        assert!(!partial.is_clean_pass());
    }

    #[test]
    fn malformed_json_yields_degraded_error() {
        let rep = parse_pr_gate_output("{not-json", "", 0, false, BASE_SHA, HEAD_SHA);
        assert_eq!(rep.outcome, "error");
        assert_eq!(rep.exit_code, 2);
        assert_eq!(rep.error_code, "invalid_report");
        assert!(!rep.degraded.is_empty());
    }

    #[test]
    fn truncated_output_yields_degraded_error() {
        let pass_json = sample_json("success", 0, "[]");
        let rep = parse_pr_gate_output(&pass_json, "", 0, true, BASE_SHA, HEAD_SHA);
        assert_eq!(rep.outcome, "error");
        assert_eq!(rep.exit_code, 2);
        assert_eq!(rep.error_code, "output_truncated");
    }
}
