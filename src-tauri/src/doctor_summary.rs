//! Read-only `waylode doctor --json` summary for onboarding and workspace preflight cards.
//!
//! Invokes the `waylode` CLI binary through [`crate::engine::process::run_bounded_capped`]
//! (which runs under `procguard` with tight timeouts and output caps) and parses the
//! `DoctorReport` JSON schema (`src-tauri/src/cli/doctor.rs`) without pulling the CLI
//! module into `waylode_lib`.

use crate::engine::process::{build_capture_command, is_spawn_not_found, run_bounded_capped};
use serde::{Deserialize, Serialize};
use std::time::Duration;

const DOCTOR_TIMEOUT: Duration = Duration::from_secs(15);
const DOCTOR_OUTPUT_CAP: usize = 256 * 1024;
const DOCTOR_FIX_COMMAND: &str = "waylode doctor --fix";

/// Compact environment health summary returned to the desktop UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaylodeDoctorSummary {
    /// True when `waylode doctor --json` executed and produced valid JSON.
    pub available: bool,
    /// Overall health reported by `DoctorReport.ok` (`false` when unavailable).
    pub ok: bool,
    /// Number of required companion binaries found installed.
    pub binaries_installed: usize,
    /// Total number of required companion binaries checked.
    pub binaries_total: usize,
    /// Identifiers of missing companion binaries.
    pub missing_binaries: Vec<String>,
    /// Number of stale MCP processes detected.
    pub stale_process_count: usize,
    /// Number of unresolved MCP configuration issues (`status` neither `"ok"` nor `"fixed"`).
    pub mcp_issue_count: usize,
    /// Non-secret warnings or actionable fallback message when the CLI cannot run.
    pub warnings: Vec<String>,
    /// Copyable remediation command when issues exist (e.g. `waylode doctor --fix`).
    pub remediation_command: Option<String>,
}

impl WaylodeDoctorSummary {
    /// Graceful degradation when the `waylode` CLI is missing or could not run.
    pub fn unavailable(warning: impl Into<String>) -> Self {
        Self {
            available: false,
            ok: false,
            binaries_installed: 0,
            binaries_total: 0,
            missing_binaries: Vec::new(),
            stale_process_count: 0,
            mcp_issue_count: 0,
            warnings: vec![warning.into()],
            remediation_command: Some(DOCTOR_FIX_COMMAND.to_string()),
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawBinaryCheck {
    #[serde(default)]
    id: String,
    #[serde(default)]
    installed: bool,
}

#[derive(Debug, Deserialize)]
struct RawStaleProcessCheck {
    #[serde(default)]
    killed: bool,
}

#[derive(Debug, Deserialize)]
struct RawMcpDuplicateCheck {
    #[serde(default)]
    status: String,
}

#[derive(Debug, Default, Deserialize)]
struct RawSandboxSupport {
    #[serde(default = "default_true")]
    available: bool,
    #[serde(default)]
    detail: String,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct RawDoctorReport {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    binaries: Vec<RawBinaryCheck>,
    #[serde(default)]
    stale_processes: Vec<RawStaleProcessCheck>,
    #[serde(default)]
    mcp_duplicates: Vec<RawMcpDuplicateCheck>,
    #[serde(default)]
    sandbox: RawSandboxSupport,
    #[serde(default)]
    warnings: Vec<String>,
}

/// Parses `waylode doctor --json` stdout into a [`WaylodeDoctorSummary`].
pub fn parse_doctor_json(raw: &str) -> Result<WaylodeDoctorSummary, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("`waylode doctor --json` returned empty output.".to_string());
    }
    let report: RawDoctorReport = serde_json::from_str(trimmed)
        .map_err(|err| format!("Could not parse `waylode doctor --json` output: {err}"))?;

    let binaries_total = report.binaries.len();
    let binaries_installed = report.binaries.iter().filter(|b| b.installed).count();
    let missing_binaries: Vec<String> = report
        .binaries
        .iter()
        .filter(|b| !b.installed && !b.id.is_empty())
        .map(|b| b.id.clone())
        .collect();
    let stale_process_count = report.stale_processes.iter().filter(|p| !p.killed).count();
    let mcp_issue_count = report
        .mcp_duplicates
        .iter()
        .filter(|m| m.status != "ok" && m.status != "fixed")
        .count();

    let mut warnings = report.warnings;
    if !report.sandbox.available && !report.sandbox.detail.trim().is_empty() {
        let sandbox_msg = format!("OS sandbox unavailable: {}", report.sandbox.detail.trim());
        if !warnings.iter().any(|w| w.contains(&sandbox_msg)) {
            warnings.push(sandbox_msg);
        }
    }

    let has_issues = !report.ok
        || !warnings.is_empty()
        || !missing_binaries.is_empty()
        || stale_process_count > 0
        || mcp_issue_count > 0;

    Ok(WaylodeDoctorSummary {
        available: true,
        ok: report.ok,
        binaries_installed,
        binaries_total,
        missing_binaries,
        stale_process_count,
        mcp_issue_count,
        warnings,
        remediation_command: has_issues.then(|| DOCTOR_FIX_COMMAND.to_string()),
    })
}

fn resolve_waylode_program() -> String {
    let exe_name = if cfg!(windows) {
        "waylode.exe"
    } else {
        "waylode"
    };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(exe_name);
            if sibling.is_file() {
                return sibling.to_string_lossy().into_owned();
            }
        }
    }
    "waylode".to_string()
}

/// Runs `waylode doctor --json` through bounded subprocess execution and returns
/// a parsed summary, degrading cleanly if the CLI binary is missing or fails.
pub fn run_waylode_doctor_summary() -> WaylodeDoctorSummary {
    let program = resolve_waylode_program();
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let cmd = build_capture_command(
        &program,
        &["doctor", "--json"],
        None,
        &[],
        path_var.as_deref(),
        home.as_deref(),
    );

    match run_bounded_capped(cmd, "waylode", DOCTOR_TIMEOUT, None, DOCTOR_OUTPUT_CAP) {
        Ok(run) => {
            let stdout = String::from_utf8_lossy(&run.stdout);
            match parse_doctor_json(&stdout) {
                Ok(summary) => summary,
                Err(_) => WaylodeDoctorSummary::unavailable(
                    "Could not read `waylode doctor --json` output. Run `waylode doctor` in a terminal to inspect environment health.",
                ),
            }
        }
        Err(err) => {
            if is_spawn_not_found(err.message()) {
                WaylodeDoctorSummary::unavailable(
                    "The `waylode` CLI was not found on PATH. Install the Waylode CLI or run `waylode doctor` from a terminal where it is available.",
                )
            } else {
                WaylodeDoctorSummary::unavailable(
                    "Could not run `waylode doctor --json` right now. Retry or run `waylode doctor --fix` in a terminal.",
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_healthy_doctor_report_json() {
        let json = r#"{
            "ok": true,
            "fix_requested": false,
            "binaries": [
                { "id": "devmap", "installed": true, "path": "/usr/local/bin/devmap", "version": "1.0.0", "mtime_epoch_secs": 1, "reason": null },
                { "id": "manvi", "installed": true, "path": "/usr/local/bin/manvi", "version": "1.0.0", "mtime_epoch_secs": 1, "reason": null }
            ],
            "stale_processes": [],
            "mcp_duplicates": [
                { "host": "claude", "config_path": "/tmp/claude.json", "status": "ok", "detail": "ok" }
            ],
            "sandbox": { "available": true, "backend": "seatbelt", "detail": "available" },
            "fixes_applied": [],
            "warnings": []
        }"#;

        let summary = parse_doctor_json(json).expect("valid doctor json");
        assert!(summary.available);
        assert!(summary.ok);
        assert_eq!(summary.binaries_installed, 2);
        assert_eq!(summary.binaries_total, 2);
        assert!(summary.missing_binaries.is_empty());
        assert_eq!(summary.stale_process_count, 0);
        assert_eq!(summary.mcp_issue_count, 0);
        assert!(summary.warnings.is_empty());
        assert_eq!(summary.remediation_command, None);
    }

    #[test]
    fn parses_unhealthy_doctor_report_with_warnings_and_fix_command() {
        let json = r#"{
            "ok": false,
            "fix_requested": false,
            "binaries": [
                { "id": "devmap", "installed": true },
                { "id": "manvi", "installed": false }
            ],
            "stale_processes": [
                { "pid": 42, "binary_id": "waylode-mcp", "binary_path": "/bin/waylode-mcp", "command": "waylode-mcp", "started_epoch_secs": 1, "binary_mtime_epoch_secs": 2, "killed": false, "fix_detail": null }
            ],
            "mcp_duplicates": [
                { "host": "cursor", "config_path": "/tmp/mcp.json", "status": "missing_env", "detail": "missing WAYLODE_MCP_NO_DEVMAP=1" }
            ],
            "sandbox": { "available": true, "backend": "seatbelt", "detail": "ok" },
            "fixes_applied": [],
            "warnings": ["Missing binary: manvi", "Stale process pid=42"]
        }"#;

        let summary = parse_doctor_json(json).expect("valid unhealthy json");
        assert!(summary.available);
        assert!(!summary.ok);
        assert_eq!(summary.binaries_installed, 1);
        assert_eq!(summary.binaries_total, 2);
        assert_eq!(summary.missing_binaries, vec!["manvi".to_string()]);
        assert_eq!(summary.stale_process_count, 1);
        assert_eq!(summary.mcp_issue_count, 1);
        assert_eq!(summary.warnings.len(), 2);
        assert_eq!(
            summary.remediation_command.as_deref(),
            Some("waylode doctor --fix")
        );
    }

    #[test]
    fn rejects_empty_or_malformed_doctor_json() {
        assert!(parse_doctor_json("").is_err());
        assert!(parse_doctor_json("not json").is_err());
    }

    #[test]
    fn unavailable_summary_degrades_gracefully() {
        let summary = WaylodeDoctorSummary::unavailable("CLI missing");
        assert!(!summary.available);
        assert!(!summary.ok);
        assert_eq!(summary.warnings, vec!["CLI missing".to_string()]);
        assert_eq!(
            summary.remediation_command.as_deref(),
            Some("waylode doctor --fix")
        );
    }
}
