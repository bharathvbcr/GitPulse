// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Bounded DevMap MCP AST delegation for Study 009 (`devmap_semantic_conflicts`,
//! `devmap_diff_check`, `devmap_breaking_check`) via [`crate::devmap::serve::call_mcp_tool`].
//!
//! Keeps Waylode integration-only without embedding any tree-sitter C grammars.

use super::{require_runtime_flag, SemanticCollisionError};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

/// Minimum and maximum timeout bounds for delegated DevMap MCP AST checks.
pub const MIN_DEVMAP_MCP_TIMEOUT_MS: u64 = 50;
pub const MAX_DEVMAP_MCP_TIMEOUT_MS: u64 = 5_000;

/// Which DevMap MCP AST tool was invoked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DevmapAstCheckKind {
    SemanticConflicts,
    DiffCheck,
    BreakingCheck,
}

impl DevmapAstCheckKind {
    pub fn tool_name(self) -> &'static str {
        match self {
            Self::SemanticConflicts => "devmap_semantic_conflicts",
            Self::DiffCheck => "devmap_diff_check",
            Self::BreakingCheck => "devmap_breaking_check",
        }
    }
}

/// Result of a bounded DevMap MCP AST verification call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevmapAstVerification {
    pub tool_name: String,
    pub available: bool,
    pub timed_out: bool,
    pub findings_count: usize,
    pub breaking_detected: bool,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_payload: Option<serde_json::Value>,
}

fn clamp_timeout(timeout: Duration) -> Duration {
    let ms =
        (timeout.as_millis() as u64).clamp(MIN_DEVMAP_MCP_TIMEOUT_MS, MAX_DEVMAP_MCP_TIMEOUT_MS);
    Duration::from_millis(ms)
}

fn interpret_payload(tool_name: &str, payload: serde_json::Value) -> DevmapAstVerification {
    let conflicts_len = payload
        .get("conflicts")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let breaking_len = payload
        .get("breaking_changes")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let findings_len = payload
        .get("findings")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let issues_len = payload
        .get("issues")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let total = conflicts_len + breaking_len + findings_len + issues_len;
    let breaking_detected = breaking_len > 0
        || payload
            .get("has_breaking_changes")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        || payload
            .get("breaking")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
    let summary = format!("{tool_name}: {total} finding(s), breaking_detected={breaking_detected}");
    DevmapAstVerification {
        tool_name: tool_name.to_string(),
        available: true,
        timed_out: false,
        findings_count: total,
        breaking_detected,
        summary,
        raw_payload: Some(payload),
    }
}

fn invoke_bounded(
    repo: &Path,
    kind: DevmapAstCheckKind,
    arguments: serde_json::Value,
    timeout: Duration,
) -> Result<DevmapAstVerification, SemanticCollisionError> {
    require_runtime_flag()?;
    let tool_name = kind.tool_name();
    let bounded = clamp_timeout(timeout);
    match crate::devmap::serve::call_mcp_tool(repo, tool_name, arguments, bounded) {
        Ok(payload) => Ok(interpret_payload(tool_name, payload)),
        Err(err) => {
            let msg = err.message().to_string();
            let timed_out = msg.contains("timed out");
            Ok(DevmapAstVerification {
                tool_name: tool_name.to_string(),
                available: false,
                timed_out,
                findings_count: 0,
                breaking_detected: false,
                summary: format!("{tool_name} unavailable: {msg}"),
                raw_payload: None,
            })
        }
    }
}

/// Delegates `devmap_semantic_conflicts` over stdio MCP with a strict wall-clock cap.
pub fn call_devmap_semantic_conflicts(
    repo: &Path,
    targets: &[String],
    base_ref: Option<&str>,
    timeout: Duration,
) -> Result<DevmapAstVerification, SemanticCollisionError> {
    let mut args = serde_json::json!({
        "repo_path": repo.to_string_lossy(),
        "targets": targets,
    });
    if let Some(base) = base_ref.map(str::trim).filter(|s| !s.is_empty()) {
        args["base_ref"] = serde_json::Value::String(base.to_string());
    }
    invoke_bounded(repo, DevmapAstCheckKind::SemanticConflicts, args, timeout)
}

/// Delegates `devmap_diff_check` over stdio MCP with a strict wall-clock cap.
pub fn call_devmap_diff_check(
    repo: &Path,
    base_ref: &str,
    head_ref: Option<&str>,
    timeout: Duration,
) -> Result<DevmapAstVerification, SemanticCollisionError> {
    let mut args = serde_json::json!({
        "repo_path": repo.to_string_lossy(),
        "base_ref": base_ref.trim(),
    });
    if let Some(head) = head_ref.map(str::trim).filter(|s| !s.is_empty()) {
        args["head_ref"] = serde_json::Value::String(head.to_string());
    }
    invoke_bounded(repo, DevmapAstCheckKind::DiffCheck, args, timeout)
}

/// Delegates `devmap_breaking_check` over stdio MCP with a strict wall-clock cap.
pub fn call_devmap_breaking_check(
    repo: &Path,
    base_ref: &str,
    head_ref: Option<&str>,
    timeout: Duration,
) -> Result<DevmapAstVerification, SemanticCollisionError> {
    let mut args = serde_json::json!({
        "repo_path": repo.to_string_lossy(),
        "base_ref": base_ref.trim(),
    });
    if let Some(head) = head_ref.map(str::trim).filter(|s| !s.is_empty()) {
        args["head_ref"] = serde_json::Value::String(head.to_string());
    }
    invoke_bounded(repo, DevmapAstCheckKind::BreakingCheck, args, timeout)
}
