//! Codex (`codex app-server`) and ACP backend bridges for Mavi.
//!
//! Translates `CodexAppServerClient` structured turns, tool-call approvals,
//! diff updates, and cost/token notifications — as well as `AcpClient`
//! `session/update` and `session/request_permission` events — into Mavi's
//! standard NDJSON timeline and `wire::Pending` approval model.

use crate::acp::protocol::{
    AcpPermissionDecision, ContentBlock, SessionUpdate, SessionUpdateNotification, StopReason,
};
use crate::acp::{AcpClient, AcpEvent, AcpLaunchConfig};
use crate::remote::codex_app_server::{
    CodexAppServerClient, CodexApprovalPolicy, CodexApprovalRequest, CodexLaunchConfig,
    CodexNotification, CodexSandboxMode,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use waylode_protocol::wire::ApprovalDecisionKind;

/// Maps a Mavi permission mode onto immutable Codex host-owned policy settings.
///
/// Mirrors `workbench::terminal_command::apply_permission_mode`: `bypass` is
/// refused without explicit `acknowledged == true`, and is always refused under
/// any non-`Native` isolation posture so `DangerFullAccess` is never granted
/// when `Contained` or `Container` isolation is active.
pub fn codex_policy_for_mode(
    mode: &str,
    acknowledged: bool,
    posture: crate::isolation::policy::IsolationPosture,
) -> Result<(CodexApprovalPolicy, CodexSandboxMode), String> {
    use crate::isolation::policy::IsolationPosture;

    let mode = mode.trim();
    if mode == "bypass" && posture != IsolationPosture::Native {
        return Err(format!(
            "Bypass mode and DangerFullAccess are prohibited under '{}' runtime isolation posture.",
            posture.as_str()
        ));
    }
    if mode == "bypass" && !acknowledged {
        return Err("Bypass mode requires explicit acknowledgement.".into());
    }
    if mode != "bypass" && acknowledged {
        return Err("Only bypass mode takes an acknowledgement.".into());
    }
    let (approval, sandbox) = match mode {
        "inspect" => (CodexApprovalPolicy::Never, CodexSandboxMode::ReadOnly),
        "ask" => (
            CodexApprovalPolicy::OnRequest,
            CodexSandboxMode::WorkspaceWrite,
        ),
        "plan" => (CodexApprovalPolicy::Untrusted, CodexSandboxMode::ReadOnly),
        "edit" => (
            CodexApprovalPolicy::OnFailure,
            CodexSandboxMode::WorkspaceWrite,
        ),
        "preapproved" | "auto_review" => (
            CodexApprovalPolicy::OnRequest,
            CodexSandboxMode::WorkspaceWrite,
        ),
        "bypass" => (
            CodexApprovalPolicy::Never,
            CodexSandboxMode::DangerFullAccess,
        ),
        other => return Err(format!("Unsupported permission mode for Codex: {other}")),
    };
    if posture != IsolationPosture::Native && sandbox == CodexSandboxMode::DangerFullAccess {
        return Err(format!(
            "Codex DangerFullAccess sandbox is prohibited under '{}' runtime isolation posture.",
            posture.as_str()
        ));
    }
    Ok((approval, sandbox))
}

/// Maps Mavi's `allow`/`deny` decision onto Codex's P0-4 decision surface.
pub(crate) fn codex_decision_from_mavi(decision: super::wire::Decision) -> ApprovalDecisionKind {
    match decision {
        super::wire::Decision::Allow => ApprovalDecisionKind::AllowOnce,
        super::wire::Decision::Deny => ApprovalDecisionKind::Deny,
    }
}

/// Result of translating one Codex notification into Mavi timeline lines and
/// metadata.
#[derive(Debug, Default, PartialEq)]
pub struct TranslatedCodexNotification {
    /// Serialized Mavi NDJSON lines ready for `Msg::Line`.
    pub lines: Vec<String>,
    /// Newly observed `turn_id` when a turn starts.
    pub started_turn_id: Option<String>,
    /// File paths touched in this notification (relative or absolute).
    pub touched_paths: Vec<String>,
    /// Observed cumulative or per-turn USD cost, if reported.
    pub cost_usd: Option<f64>,
}

/// Translates a `CodexNotification` from `codex app-server` into Mavi's
/// timeline event vocabulary.
pub fn translate_codex_notification(notif: &CodexNotification) -> TranslatedCodexNotification {
    let mut out = TranslatedCodexNotification::default();
    let params = &notif.params;

    match notif.method.as_str() {
        "turn/started" => {
            let turn_id = params
                .get("turnId")
                .or_else(|| params.get("turn_id"))
                .or_else(|| params.pointer("/turn/id"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            out.started_turn_id = turn_id.clone();
            out.lines.push(super::wire::synthetic(
                "mavi_codex_turn_started",
                json!({ "turn_id": turn_id }),
            ));
        }
        "item/agentMessage/delta" | "agentMessage/delta" | "codex/event/agent_message_delta" => {
            if let Some(delta) = extract_delta_text(params) {
                out.lines.push(
                    json!({
                        "type": "stream_event",
                        "event": {
                            "type": "content_block_delta",
                            "delta": { "type": "text_delta", "text": delta }
                        }
                    })
                    .to_string(),
                );
            }
        }
        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
            if let Some(delta) = extract_delta_text(params) {
                out.lines.push(
                    json!({
                        "type": "stream_event",
                        "event": {
                            "type": "content_block_delta",
                            "delta": { "type": "thinking_delta", "thinking": delta }
                        }
                    })
                    .to_string(),
                );
            }
        }
        "item/started" | "item/completed" => {
            let item = params.get("item").unwrap_or(params);
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or_default();
            let completed = notif.method == "item/completed";

            match item_type {
                "agentMessage" | "agent_message" => {
                    if completed {
                        if let Some(text) = extract_item_text(item) {
                            out.lines.push(
                                json!({
                                    "type": "assistant",
                                    "message": {
                                        "role": "assistant",
                                        "content": [{ "type": "text", "text": text }]
                                    }
                                })
                                .to_string(),
                            );
                        }
                    }
                }
                "commandExecution" | "command_execution" => {
                    let item_id = item.get("id").and_then(Value::as_str).unwrap_or("cmd");
                    let command = item
                        .get("command")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if !completed {
                        out.lines.push(
                            json!({
                                "type": "assistant",
                                "message": {
                                    "role": "assistant",
                                    "content": [{
                                        "type": "tool_use",
                                        "id": item_id,
                                        "name": "Bash",
                                        "input": { "command": command }
                                    }]
                                }
                            })
                            .to_string(),
                        );
                    } else {
                        let output = item
                            .get("aggregatedOutput")
                            .or_else(|| item.get("stdout"))
                            .or_else(|| item.get("output"))
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let exit_code = item.get("exitCode").and_then(Value::as_i64);
                        let is_error = exit_code.is_some_and(|c| c != 0);
                        out.lines.push(
                            json!({
                                "type": "user",
                                "message": {
                                    "role": "user",
                                    "content": [{
                                        "type": "tool_result",
                                        "tool_use_id": item_id,
                                        "is_error": is_error,
                                        "content": output
                                    }]
                                },
                                "tool_use_result": {
                                    "stdout": output,
                                    "exitCode": exit_code
                                }
                            })
                            .to_string(),
                        );
                    }
                }
                "fileChange" | "file_change" => {
                    let paths = extract_file_change_paths(item);
                    for p in &paths {
                        if !out.touched_paths.contains(p) {
                            out.touched_paths.push(p.clone());
                        }
                    }
                    let item_id = item.get("id").and_then(Value::as_str).unwrap_or("edit");
                    if completed {
                        if let Some(first) = paths.first() {
                            out.lines.push(
                                json!({
                                    "type": "assistant",
                                    "message": {
                                        "role": "assistant",
                                        "content": [{
                                            "type": "tool_use",
                                            "id": item_id,
                                            "name": "Edit",
                                            "input": { "file_path": first, "files": paths }
                                        }]
                                    }
                                })
                                .to_string(),
                            );
                        }
                        if let Some(diff) = item.get("diff").and_then(Value::as_str) {
                            out.lines.push(super::wire::synthetic(
                                "mavi_codex_diff",
                                json!({ "files": paths, "diff": diff }),
                            ));
                        }
                    }
                }
                "mcpToolCall" | "mcp_tool_call" => {
                    let item_id = item.get("id").and_then(Value::as_str).unwrap_or("mcp");
                    let tool = item
                        .get("tool")
                        .or_else(|| item.get("name"))
                        .and_then(Value::as_str)
                        .unwrap_or("mcp_tool");
                    if !completed {
                        out.lines.push(
                            json!({
                                "type": "assistant",
                                "message": {
                                    "role": "assistant",
                                    "content": [{
                                        "type": "tool_use",
                                        "id": item_id,
                                        "name": tool,
                                        "input": item.get("arguments").cloned().unwrap_or_else(|| json!({}))
                                    }]
                                }
                            })
                            .to_string(),
                        );
                    } else {
                        let content = item
                            .get("result")
                            .map(|v| v.to_string())
                            .unwrap_or_default();
                        out.lines.push(
                            json!({
                                "type": "user",
                                "message": {
                                    "role": "user",
                                    "content": [{
                                        "type": "tool_result",
                                        "tool_use_id": item_id,
                                        "content": content
                                    }]
                                }
                            })
                            .to_string(),
                        );
                    }
                }
                _ => {}
            }
        }
        "turn/diff/updated" => {
            let paths = extract_file_change_paths(params);
            out.touched_paths.extend(paths.clone());
            let diff = params
                .get("diff")
                .and_then(Value::as_str)
                .unwrap_or_default();
            out.lines.push(super::wire::synthetic(
                "mavi_codex_diff",
                json!({ "files": paths, "diff": diff }),
            ));
        }
        "thread/tokenUsage/updated" => {
            let cost = extract_cost_usd(params);
            out.cost_usd = cost;
            let mut token_usage = params
                .get("tokenUsage")
                .or_else(|| params.get("usage"))
                .cloned()
                .unwrap_or(Value::Null);
            if let Some(window) = params
                .get("modelContextWindow")
                .or_else(|| params.get("model_context_window"))
                .or_else(|| params.get("contextWindow"))
                .or_else(|| params.get("context_window"))
                .and_then(Value::as_u64)
            {
                if let Some(obj) = token_usage.as_object_mut() {
                    obj.entry("modelContextWindow".to_owned())
                        .or_insert_with(|| json!(window));
                }
            }
            out.lines.push(super::wire::synthetic(
                "mavi_codex_usage",
                json!({
                    "cost_usd": cost,
                    "token_usage": token_usage
                }),
            ));
        }
        "turn/completed" => {
            let status = params
                .get("status")
                .or_else(|| params.pointer("/turn/status"))
                .and_then(Value::as_str)
                .unwrap_or("completed");
            let is_error = matches!(status, "failed" | "interrupted" | "cancelled");
            let subtype = if is_error { status } else { "success" };
            let cost = extract_cost_usd(params);
            out.cost_usd = cost;
            if status == "failed" {
                if let Some(rl_line) = codex_rate_limit_line(params) {
                    out.lines.push(rl_line);
                }
            }
            let mut result_obj = json!({
                "type": "result",
                "subtype": subtype,
                "is_error": is_error,
                "backend": "codex",
            });
            if let Some(c) = cost {
                result_obj["total_cost_usd"] = json!(c);
            }
            out.lines.push(result_obj.to_string());
        }
        "error"
        | "turn/error"
        | "codex/event/error"
        | "codex/event/rate_limit"
        | "rate_limit"
        | "account/rateLimits/updated" => {
            if let Some(rl_line) = codex_rate_limit_line(params) {
                out.lines.push(rl_line);
            }
        }
        _ => {}
    }

    out
}

/// Returns a normalized `rate_limit_event` JSON line when a Codex notification
/// or error payload indicates a usage-limit, rate-limit, or quota-exceeded block.
pub(crate) fn codex_rate_limit_line(params: &Value) -> Option<String> {
    let err_obj = params
        .get("error")
        .or_else(|| params.pointer("/turn/error"))
        .or_else(|| params.get("rateLimits"))
        .or_else(|| params.get("rate_limits"))
        .unwrap_or(params);

    let code = err_obj
        .get("codexErrorInfo")
        .or_else(|| err_obj.get("codex_error_info"))
        .or_else(|| err_obj.get("code"))
        .or_else(|| err_obj.get("type"))
        .or_else(|| params.get("code"))
        .and_then(|v| {
            v.as_str()
                .or_else(|| v.get("type").and_then(Value::as_str))
                .or_else(|| v.get("code").and_then(Value::as_str))
        })
        .unwrap_or_default();

    let message = err_obj
        .get("message")
        .or_else(|| params.get("message"))
        .and_then(Value::as_str)
        .or_else(|| err_obj.as_str())
        .unwrap_or_default();

    let http_status = err_obj
        .get("httpStatusCode")
        .or_else(|| err_obj.get("status"))
        .or_else(|| params.get("httpStatusCode"))
        .and_then(Value::as_u64);

    let lower_code = code.to_ascii_lowercase();
    let lower_msg = message.to_ascii_lowercase();

    let is_rate_limit = http_status == Some(429)
        || matches!(
            lower_code.as_str(),
            "usagelimitexceeded"
                | "usage_limit_exceeded"
                | "ratelimitexceeded"
                | "rate_limit_exceeded"
                | "toomanyrequests"
                | "too_many_requests"
                | "quotaexceeded"
                | "quota_exceeded"
                | "rejected"
        )
        || lower_code.contains("rate_limit")
        || lower_code.contains("ratelimit")
        || lower_code.contains("usage_limit")
        || lower_code.contains("usagelimit")
        || lower_msg.contains("rate limit")
        || lower_msg.contains("rate-limit")
        || lower_msg.contains("usage limit")
        || lower_msg.contains("quota exceeded")
        || lower_msg.contains("too many requests")
        || lower_msg.contains("429");

    if !is_rate_limit {
        return None;
    }

    let mut info = serde_json::Map::new();
    info.insert("status".into(), Value::String("rejected".into()));
    for key in [
        "resetsAt",
        "resets_at",
        "reset_at",
        "resetAt",
        "reset_at_ms",
        "resetAtMs",
    ] {
        if let Some(v) = err_obj.get(key).or_else(|| params.get(key)) {
            if let Some(ms) = super::wire::parse_timestamp_ms(v) {
                info.insert("reset_at_ms".into(), json!(ms));
                break;
            }
        }
    }
    for key in [
        "retry_after_ms",
        "retryAfterMs",
        "retry_after_seconds",
        "retryAfterSeconds",
        "retry_after",
        "retryAfter",
    ] {
        if let Some(v) = err_obj.get(key).or_else(|| params.get(key)) {
            info.insert(key.into(), v.clone());
            break;
        }
    }
    if !info.contains_key("retry_after_ms")
        && !info.contains_key("retryAfterMs")
        && !info.contains_key("retry_after")
        && !info.contains_key("retryAfter")
        && !info.contains_key("retry_after_seconds")
        && !info.contains_key("retryAfterSeconds")
    {
        if let Some(ms) = extract_retry_after_from_text(message) {
            info.insert("retry_after_ms".into(), json!(ms));
        }
    }
    if !message.trim().is_empty() {
        info.insert("message".into(), Value::String(message.trim().to_owned()));
    }

    Some(
        json!({
            "type": "rate_limit_event",
            "backend": "codex",
            "rate_limit_info": Value::Object(info),
        })
        .to_string(),
    )
}

/// Extracts a retry-after duration from human-readable rate-limit text like
/// `"Please try again in 45s"` or `"try again in 2 minutes"`.
fn extract_retry_after_from_text(text: &str) -> Option<u64> {
    let lower = text.to_ascii_lowercase();
    for needle in ["try again in ", "retry in ", "retry after ", "wait "] {
        if let Some(idx) = lower.find(needle) {
            let tail = &lower[idx + needle.len()..];
            let token: String = tail
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == ' ')
                .collect();
            let candidate = token
                .split_whitespace()
                .take(2)
                .collect::<Vec<_>>()
                .join("");
            if let Some(ms) = super::wire::parse_duration_str_ms(&candidate) {
                return Some(ms);
            }
            if let Some(first) = token.split_whitespace().next() {
                if let Some(ms) = super::wire::parse_duration_str_ms(first) {
                    return Some(ms);
                }
            }
        }
    }
    None
}

/// Translates a `CodexApprovalRequest` into Mavi's `control_request` (`can_use_tool`)
/// wire format so `wire::Pending` and the Mavi UI handle it uniformly.
pub fn translate_codex_approval(req: &CodexApprovalRequest) -> String {
    let tool_name = match req.method.as_str() {
        "item/fileChange/requestApproval" | "applyPatchApproval" => "Edit",
        _ => "Bash",
    };
    let parsed_params = serde_json::from_str::<Value>(&req.canonical_bytes).unwrap_or(Value::Null);
    let mut input = json!({
        "summary": req.summary,
        "method": req.method,
        "thread_id": req.thread_id,
        "turn_id": req.turn_id,
        "input_sha256": req.input_sha256,
    });
    if let Some(cmd) = parsed_params.get("command") {
        input["command"] = cmd.clone();
    }
    if let Some(reason) = parsed_params.get("reason") {
        input["reason"] = reason.clone();
    }
    if let Some(changes) = parsed_params.get("changes") {
        input["changes"] = changes.clone();
    }

    json!({
        "type": "control_request",
        "request_id": req.item_id,
        "request": {
            "subtype": "can_use_tool",
            "tool_name": tool_name,
            "input": input,
            "tool_use_id": req.item_id,
        }
    })
    .to_string()
}

/// Result of translating one ACP event into Mavi timeline lines.
#[derive(Debug, Default, PartialEq)]
pub struct TranslatedAcpEvent {
    pub lines: Vec<String>,
    pub touched_paths: Vec<String>,
}

/// Translates an [`AcpEvent`] (`session/update` or `session/request_permission`)
/// into Mavi's NDJSON timeline format.
pub fn translate_acp_event(event: &AcpEvent) -> TranslatedAcpEvent {
    let mut out = TranslatedAcpEvent::default();
    match event {
        AcpEvent::SessionUpdate(SessionUpdateNotification { update, .. }) => match update {
            SessionUpdate::AgentMessageChunk { content } => {
                if let Some(text) = content.as_text() {
                    out.lines.push(
                        json!({
                            "type": "stream_event",
                            "event": {
                                "type": "content_block_delta",
                                "delta": { "type": "text_delta", "text": text }
                            }
                        })
                        .to_string(),
                    );
                }
            }
            SessionUpdate::AgentThoughtChunk { content } => {
                if let Some(text) = content.as_text() {
                    out.lines.push(
                        json!({
                            "type": "stream_event",
                            "event": {
                                "type": "content_block_delta",
                                "delta": { "type": "thinking_delta", "thinking": text }
                            }
                        })
                        .to_string(),
                    );
                }
            }
            SessionUpdate::ToolCall {
                tool_call_id,
                title,
                kind,
                raw_input,
                locations,
                ..
            } => {
                for loc in locations {
                    if !out.touched_paths.contains(&loc.path) {
                        out.touched_paths.push(loc.path.clone());
                    }
                }
                let tool_name = match kind.as_deref() {
                    Some("edit") | Some("delete") | Some("move") => "Edit",
                    Some("execute") => "Bash",
                    Some("read") => "Read",
                    _ => title.as_str(),
                };
                out.lines.push(
                    json!({
                        "type": "assistant",
                        "message": {
                            "role": "assistant",
                            "content": [{
                                "type": "tool_use",
                                "id": tool_call_id,
                                "name": tool_name,
                                "input": raw_input.clone().unwrap_or_else(|| json!({ "title": title }))
                            }]
                        }
                    })
                    .to_string(),
                );
            }
            SessionUpdate::ToolCallUpdate {
                tool_call_id,
                status,
                raw_output,
                locations,
                ..
            } => {
                for loc in locations {
                    if !out.touched_paths.contains(&loc.path) {
                        out.touched_paths.push(loc.path.clone());
                    }
                }
                let is_error = status.as_deref() == Some("failed");
                let text = raw_output
                    .as_ref()
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                out.lines.push(
                    json!({
                        "type": "user",
                        "message": {
                            "role": "user",
                            "content": [{
                                "type": "tool_result",
                                "tool_use_id": tool_call_id,
                                "is_error": is_error,
                                "content": text
                            }]
                        }
                    })
                    .to_string(),
                );
            }
            SessionUpdate::Plan { entries } => {
                out.lines.push(super::wire::synthetic(
                    "mavi_acp_plan",
                    json!({ "entries": entries }),
                ));
            }
            _ => {}
        },
        AcpEvent::PermissionRequest(req) => {
            let tool_name = match req.params.tool_call.kind.as_deref() {
                Some("edit") | Some("delete") | Some("move") => "Edit",
                Some("execute") => "Bash",
                _ => req.params.tool_call.title.as_deref().unwrap_or("Tool"),
            };
            let mut input = json!({
                "title": req.params.tool_call.title,
                "raw_input": req.params.tool_call.raw_input,
                "options": req.params.options,
            });
            if req.params.tool_call.kind.as_deref() == Some("execute") {
                if let Some(command) =
                    extract_acp_execute_command(req.params.tool_call.raw_input.as_ref())
                {
                    input["command"] = Value::String(command);
                }
            }
            out.lines.push(
                json!({
                    "type": "control_request",
                    "request_id": req.request_id,
                    "request": {
                        "subtype": "can_use_tool",
                        "tool_name": tool_name,
                        "input": input,
                        "tool_use_id": req.request_id,
                    }
                })
                .to_string(),
            );
        }
        AcpEvent::StderrLine(line) => {
            out.lines.push(super::wire::synthetic(
                "mavi_stderr",
                json!({ "text": line }),
            ));
        }
        AcpEvent::DiagnosticLine(line) => {
            out.lines.push(line.clone());
        }
        AcpEvent::Closed => {}
    }
    out
}

/// Control messages sent from synchronous `Session` methods (`send`, `answer`,
/// `interrupt`, `set_mode`, `stop`) to a Codex or ACP async driver task.
pub(crate) enum BackendControl {
    SendTurn {
        text: String,
    },
    Answer {
        request_id: String,
        decision: super::wire::Decision,
    },
    SetMode {
        mode: String,
        acknowledged: bool,
        reply: std::sync::mpsc::SyncSender<Result<(), String>>,
    },
    Interrupt,
    Stop,
}

/// Transport for spawning a `codex app-server` backend.
#[derive(Debug, Clone)]
pub(crate) enum CodexTransport {
    Local,
    Ssh {
        host: String,
        dir: String,
        binary: String,
    },
}

/// Transport for spawning an ACP backend.
#[derive(Debug, Clone)]
pub(crate) enum AcpTransport {
    Local,
    Ssh {
        host: String,
        dir: String,
        binary: String,
        args: Vec<String>,
    },
}

pub(crate) fn build_ssh_backend_command(
    host: &str,
    dir: &str,
    binary: &str,
    args: &[String],
) -> Result<std::process::Command, String> {
    let (program, path) = super::resolve("ssh")?;
    let mut cmd = super::ssh_command(&program, path);
    cmd.args(super::ssh::ssh_args(
        host,
        &super::ssh::remote_command(dir, binary, args),
        false,
    ));
    Ok(cmd)
}

fn spawn_codex_client(
    config: &CodexLaunchConfig,
    transport: &CodexTransport,
) -> Result<Arc<CodexAppServerClient>, String> {
    let client = match transport {
        CodexTransport::Local => CodexAppServerClient::spawn(config.clone())
            .map_err(|err| format!("Could not start Codex app-server: {err}"))?,
        CodexTransport::Ssh { host, dir, binary } => {
            let cmd = build_ssh_backend_command(host, dir, binary, &config.args)?;
            CodexAppServerClient::spawn_command(config.clone(), cmd)
                .map_err(|err| format!("Could not start remote Codex app-server: {err}"))?
        }
    };
    Ok(Arc::new(client))
}

fn spawn_acp_client(
    config: &AcpLaunchConfig,
    transport: &AcpTransport,
) -> Result<Arc<AcpClient>, String> {
    let client = match transport {
        AcpTransport::Local => {
            AcpClient::spawn(config.clone(), None).map_err(|err| err.to_string())?
        }
        AcpTransport::Ssh {
            host,
            dir,
            binary,
            args,
        } => {
            let cmd = build_ssh_backend_command(host, dir, binary, args)?;
            AcpClient::spawn_command(config.clone(), cmd, None)
                .map_err(|err| format!("Could not start remote ACP agent: {err}"))?
        }
    };
    Ok(Arc::new(client))
}

fn attach_codex_tasks(
    client: &Arc<CodexAppServerClient>,
    msg_tx: &std::sync::mpsc::Sender<super::session::Msg>,
    active_turn_id: &Arc<Mutex<Option<String>>>,
    eof_tx: &tokio::sync::mpsc::UnboundedSender<u64>,
    gen: u64,
) -> (tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>) {
    let notif_client = Arc::clone(client);
    let notif_tx = msg_tx.clone();
    let notif_turn = Arc::clone(active_turn_id);
    let notif_eof = eof_tx.clone();
    let notif_task = tokio::spawn(async move {
        while let Some(notif) = notif_client.next_notification().await {
            let translated = translate_codex_notification(&notif);
            if let Some(tid) = translated.started_turn_id {
                *notif_turn.lock().unwrap_or_else(|p| p.into_inner()) = Some(tid);
            }
            if notif.method == "turn/completed" {
                *notif_turn.lock().unwrap_or_else(|p| p.into_inner()) = None;
            }
            for line in translated.lines {
                if notif_tx.send(super::session::Msg::Line(line)).is_err() {
                    return;
                }
            }
        }
        let _ = notif_eof.send(gen);
    });

    let appr_client = Arc::clone(client);
    let appr_tx = msg_tx.clone();
    let appr_task = tokio::spawn(async move {
        while let Some(req) = appr_client.next_approval_request().await {
            let line = translate_codex_approval(&req);
            if appr_tx.send(super::session::Msg::Line(line)).is_err() {
                return;
            }
        }
    });

    (notif_task, appr_task)
}

/// Spawns a background driver thread running a `CodexAppServerClient` session
/// and feeding translated Mavi `Msg` events back to `Session::process`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_codex_driver(
    mut config: CodexLaunchConfig,
    transport: CodexTransport,
    initial_mode: String,
    model: Option<String>,
    resume_thread_id: Option<String>,
    msg_tx: std::sync::mpsc::Sender<super::session::Msg>,
    mut ctrl_rx: tokio::sync::mpsc::UnboundedReceiver<BackendControl>,
) -> Result<(), String> {
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
    crate::supervisor::spawn_one_of_many("mavi-codex", "mavi", move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            let _ = ready_tx.send(Err("failed to build async runtime".into()));
            let _ = msg_tx.send(super::session::Msg::Exit((
                "failed to build async runtime".into(),
                false,
            )));
            return;
        };
        rt.block_on(async move {
            let mut client = match spawn_codex_client(&config, &transport) {
                Ok(c) => {
                    let _ = ready_tx.send(Ok(()));
                    c
                }
                Err(msg) => {
                    let _ = ready_tx.send(Err(msg.clone()));
                    let _ = msg_tx.send(super::session::Msg::Exit((msg, false)));
                    return;
                }
            };
            if let Err(err) = client.initialize().await {
                let _ = msg_tx.send(super::session::Msg::Stderr(err.to_string()));
                client.shutdown().await;
                let _ = msg_tx.send(super::session::Msg::Exit((err.to_string(), false)));
                return;
            }
            let thread_res = match resume_thread_id.as_deref() {
                Some(id) => client.thread_resume(id).await,
                None => client.thread_start_with_options(model.as_deref()).await,
            };
            let mut thread_id = match thread_res {
                Ok(id) => id,
                Err(err) => {
                    let _ = msg_tx.send(super::session::Msg::Stderr(err.to_string()));
                    client.shutdown().await;
                    let _ = msg_tx.send(super::session::Msg::Exit((err.to_string(), false)));
                    return;
                }
            };
            let _ = msg_tx.send(super::session::Msg::Line(
                json!({
                    "type": "system",
                    "subtype": "init",
                    "session_id": thread_id,
                    "backend": "codex",
                    "model": model,
                })
                .to_string(),
            ));

            let mut current_mode = initial_mode;
            let active_turn_id: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
            let (eof_tx, mut eof_rx) = tokio::sync::mpsc::unbounded_channel::<u64>();
            let mut gen = 1u64;
            let (mut notif_task, mut appr_task) =
                attach_codex_tasks(&client, &msg_tx, &active_turn_id, &eof_tx, gen);

            let mut stopped = false;
            let mut exit_reason: Option<String> = None;
            loop {
                tokio::select! {
                    cmd = ctrl_rx.recv() => {
                        let Some(cmd) = cmd else {
                            break;
                        };
                        match cmd {
                            BackendControl::SendTurn { text } => {
                                match client.turn_start(&thread_id, &text, None).await {
                                    Ok(tid) => {
                                        *active_turn_id.lock().unwrap_or_else(|p| p.into_inner()) =
                                            Some(tid);
                                    }
                                    Err(err) => {
                                        let err_text = err.to_string();
                                        let _ = msg_tx.send(super::session::Msg::Stderr(err_text.clone()));
                                        if let Some(rl_line) =
                                            codex_rate_limit_line(&json!({ "message": err_text }))
                                        {
                                            let _ = msg_tx.send(super::session::Msg::Line(rl_line));
                                        }
                                        let _ = msg_tx.send(super::session::Msg::Line(
                                            json!({
                                                "type": "result",
                                                "subtype": "failed",
                                                "is_error": true,
                                                "backend": "codex"
                                            })
                                            .to_string(),
                                        ));
                                    }
                                }
                            }
                            BackendControl::Answer {
                                request_id,
                                decision,
                            } => {
                                if let Err(err) = client
                                    .resolve_approval(&request_id, codex_decision_from_mavi(decision))
                                    .await
                                {
                                    let _ = msg_tx.send(super::session::Msg::Stderr(err.to_string()));
                                }
                            }
                            BackendControl::SetMode {
                                mode,
                                acknowledged,
                                reply,
                            } => {
                                if matches!(transport, CodexTransport::Ssh { .. }) {
                                    if let Err(err) = super::refuse_unattended_remote(&mode) {
                                        let _ = reply.send(Err(err));
                                        continue;
                                    }
                                }
                                // Re-read the effective posture so a floor that tightened
                                // since start still refuses bypass (fail closed on error).
                                let posture = match crate::isolation::effective::effective_isolation_policy_with_floor() {
                                    Ok(enforced) => enforced.policy.posture,
                                    Err(err) => {
                                        let _ = reply.send(Err(err));
                                        continue;
                                    }
                                };
                                let (approval_policy, sandbox_mode) =
                                    match codex_policy_for_mode(&mode, acknowledged, posture) {
                                        Ok(pair) => pair,
                                        Err(err) => {
                                            let _ = reply.send(Err(err));
                                            continue;
                                        }
                                    };
                                let mut next_config = config.clone();
                                next_config.approval_policy = approval_policy;
                                next_config.sandbox_mode = sandbox_mode;

                                // Controlled restart-and-resume with the new host-owned policy.
                                notif_task.abort();
                                appr_task.abort();
                                client.shutdown().await;
                                gen += 1;

                                let restarted = match spawn_codex_client(&next_config, &transport) {
                                    Ok(new_client) => {
                                        let init_res = new_client.initialize().await;
                                        match init_res {
                                            Ok(_) => match new_client.thread_resume(&thread_id).await {
                                                Ok(resumed_id) => Ok((new_client, resumed_id)),
                                                Err(err) => {
                                                    new_client.shutdown().await;
                                                    Err(format!(
                                                        "Could not resume Codex thread after mode switch: {err}"
                                                    ))
                                                }
                                            },
                                            Err(err) => {
                                                new_client.shutdown().await;
                                                Err(format!(
                                                    "Could not initialize Codex after mode switch: {err}"
                                                ))
                                            }
                                        }
                                    }
                                    Err(err) => Err(err),
                                };

                                match restarted {
                                    Ok((new_client, resumed_id)) => {
                                        config = next_config;
                                        current_mode = mode;
                                        thread_id = resumed_id;
                                        client = new_client;
                                        let tasks = attach_codex_tasks(
                                            &client,
                                            &msg_tx,
                                            &active_turn_id,
                                            &eof_tx,
                                            gen,
                                        );
                                        notif_task = tasks.0;
                                        appr_task = tasks.1;
                                        let _ = reply.send(Ok(()));
                                    }
                                    Err(err) => {
                                        let _ = reply.send(Err(err.clone()));
                                        exit_reason = Some(err);
                                        break;
                                    }
                                }
                            }
                            BackendControl::Interrupt => {
                                let turn_id = active_turn_id
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner())
                                    .clone()
                                    .unwrap_or_default();
                                if !turn_id.is_empty() {
                                    if let Err(err) = client.turn_interrupt(&thread_id, &turn_id).await {
                                        let _ = msg_tx.send(super::session::Msg::Stderr(err.to_string()));
                                    }
                                }
                            }
                            BackendControl::Stop => {
                                stopped = true;
                                break;
                            }
                        }
                    }
                    eof_gen = eof_rx.recv() => {
                        let Some(eof_gen) = eof_gen else {
                            break;
                        };
                        if eof_gen != gen {
                            continue;
                        }
                        if !matches!(transport, CodexTransport::Ssh { .. }) {
                            break;
                        }
                        let exit_code = client.try_exit_code();
                        let tail = client.stderr_tail();
                        if !super::ssh::is_transient_ssh_disconnect(exit_code, &tail) {
                            break;
                        }
                        notif_task.abort();
                        appr_task.abort();
                        client.shutdown().await;

                        let mut reconnected = false;
                        let max = super::ssh::SSH_RECONNECT_DELAYS.len();
                        for (idx, delay) in super::ssh::SSH_RECONNECT_DELAYS.iter().enumerate() {
                            let attempt = idx + 1;
                            let _ = msg_tx.send(super::session::Msg::Reconnecting { attempt, max });
                            tokio::select! {
                                _ = tokio::time::sleep(*delay) => {}
                                cmd = ctrl_rx.recv() => {
                                    if matches!(cmd, None | Some(BackendControl::Stop)) {
                                        stopped = true;
                                        break;
                                    }
                                }
                            }
                            if stopped {
                                break;
                            }
                            if let Err(err) = super::refuse_unattended_remote(&current_mode) {
                                exit_reason = Some(err);
                                break;
                            }
                            gen += 1;
                            match spawn_codex_client(&config, &transport) {
                                Ok(new_client) => {
                                    if new_client.initialize().await.is_ok() {
                                        if let Ok(resumed_id) = new_client.thread_resume(&thread_id).await {
                                            thread_id = resumed_id;
                                            client = new_client;
                                            let tasks = attach_codex_tasks(
                                                &client,
                                                &msg_tx,
                                                &active_turn_id,
                                                &eof_tx,
                                                gen,
                                            );
                                            notif_task = tasks.0;
                                            appr_task = tasks.1;
                                            let _ = msg_tx.send(super::session::Msg::Reconnected { attempt });
                                            reconnected = true;
                                            break;
                                        }
                                    }
                                    new_client.shutdown().await;
                                }
                                Err(err) => {
                                    log::warn!(target: "mavi", "Codex SSH reconnect attempt {attempt} failed: {err}");
                                }
                            }
                        }
                        if !reconnected {
                            break;
                        }
                    }
                }
            }

            notif_task.abort();
            appr_task.abort();
            client.shutdown().await;
            let _ = msg_tx.send(super::session::Msg::Exit((
                exit_reason.unwrap_or_else(|| if stopped { "stopped" } else { "ended" }.to_string()),
                stopped,
            )));
        });
    })
    .map_err(|e| e.to_string())?;
    ready_rx
        .recv()
        .map_err(|_| "Codex driver exited before reporting startup status.".to_string())?
}

fn attach_acp_event_task(
    client: &Arc<AcpClient>,
    msg_tx: &std::sync::mpsc::Sender<super::session::Msg>,
    eof_tx: &tokio::sync::mpsc::UnboundedSender<u64>,
    gen: u64,
) -> tokio::task::JoinHandle<()> {
    let ev_client = Arc::clone(client);
    let ev_tx = msg_tx.clone();
    let ev_eof = eof_tx.clone();
    tokio::spawn(async move {
        while let Some(ev) = ev_client.next_event().await {
            let is_closed = matches!(ev, AcpEvent::Closed);
            let translated = translate_acp_event(&ev);
            for line in translated.lines {
                if ev_tx.send(super::session::Msg::Line(line)).is_err() {
                    return;
                }
            }
            if is_closed {
                break;
            }
        }
        let _ = ev_eof.send(gen);
    })
}

/// Spawns a background driver thread running an [`AcpClient`] session and
/// feeding translated Mavi `Msg` events back to `Session::process`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_acp_driver(
    config: AcpLaunchConfig,
    transport: AcpTransport,
    initial_mode: String,
    cwd: String,
    model: Option<String>,
    msg_tx: std::sync::mpsc::Sender<super::session::Msg>,
    mut ctrl_rx: tokio::sync::mpsc::UnboundedReceiver<BackendControl>,
) -> Result<(), String> {
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
    crate::supervisor::spawn_one_of_many("mavi-acp", "mavi", move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            let _ = ready_tx.send(Err("failed to build async runtime".into()));
            let _ = msg_tx.send(super::session::Msg::Exit((
                "failed to build async runtime".into(),
                false,
            )));
            return;
        };
        rt.block_on(async move {
            let mut client = match spawn_acp_client(&config, &transport) {
                Ok(c) => {
                    let _ = ready_tx.send(Ok(()));
                    c
                }
                Err(msg) => {
                    let _ = ready_tx.send(Err(msg.clone()));
                    let _ = msg_tx.send(super::session::Msg::Stderr(msg.clone()));
                    let _ = msg_tx.send(super::session::Msg::Exit((msg, false)));
                    return;
                }
            };
            if let Err(err) = client.initialize().await {
                let _ = msg_tx.send(super::session::Msg::Stderr(err.to_string()));
                client.shutdown().await;
                let _ = msg_tx.send(super::session::Msg::Exit((err.to_string(), false)));
                return;
            }
            // Imported MCP servers are local stdio commands from this machine's
            // tools.json; a remote (SSH) agent would try to spawn them on the
            // remote host, so only a local session receives them.
            let mcp_servers = match transport {
                AcpTransport::Local => crate::tool_config::imported_acp_mcp_servers(),
                AcpTransport::Ssh { .. } => Vec::new(),
            };
            let sess = match client.new_session(cwd.clone(), mcp_servers).await {
                Ok(s) => s,
                Err(err) => {
                    let _ = msg_tx.send(super::session::Msg::Stderr(err.to_string()));
                    client.shutdown().await;
                    let _ = msg_tx.send(super::session::Msg::Exit((err.to_string(), false)));
                    return;
                }
            };
            let mut session_id = sess.session_id;
            let _ = msg_tx.send(super::session::Msg::Line(
                json!({
                    "type": "system",
                    "subtype": "init",
                    "session_id": session_id,
                    "backend": "acp",
                    "model": model,
                })
                .to_string(),
            ));

            let mut current_mode = initial_mode;
            let (eof_tx, mut eof_rx) = tokio::sync::mpsc::unbounded_channel::<u64>();
            let mut gen = 1u64;
            let mut ev_task = attach_acp_event_task(&client, &msg_tx, &eof_tx, gen);

            let mut stopped = false;
            let mut exit_reason: Option<String> = None;
            loop {
                tokio::select! {
                    cmd = ctrl_rx.recv() => {
                        let Some(cmd) = cmd else {
                            break;
                        };
                        match cmd {
                            BackendControl::SendTurn { text } => {
                                let c = Arc::clone(&client);
                                let sid = session_id.clone();
                                let tx = msg_tx.clone();
                                tokio::spawn(async move {
                                    let line = match c.prompt(sid, vec![ContentBlock::text(text)]).await {
                                        Ok(res) => {
                                            let is_error = !matches!(res.stop_reason, StopReason::EndTurn);
                                            let subtype = match res.stop_reason {
                                                StopReason::EndTurn => "success",
                                                StopReason::Cancelled => "interrupted",
                                                _ => "failed",
                                            };
                                            let mut obj = json!({
                                                "type": "result",
                                                "subtype": subtype,
                                                "is_error": is_error,
                                                "backend": "acp",
                                            });
                                            if let Some(cost) = res.total_cost_usd {
                                                obj["total_cost_usd"] = json!(cost);
                                            }
                                            obj.to_string()
                                        }
                                        Err(err) => {
                                            let _ = tx.send(super::session::Msg::Stderr(err.to_string()));
                                            json!({
                                                "type": "result",
                                                "subtype": "failed",
                                                "is_error": true,
                                                "backend": "acp",
                                            })
                                            .to_string()
                                        }
                                    };
                                    let _ = tx.send(super::session::Msg::Line(line));
                                });
                            }
                            BackendControl::Answer {
                                request_id,
                                decision,
                            } => {
                                let acp_dec = match decision {
                                    super::wire::Decision::Allow => {
                                        let allow_opt = client
                                            .open_permissions()
                                            .into_iter()
                                            .find(|p| p.request_id == request_id)
                                            .and_then(|p| {
                                                p.params
                                                    .options
                                                    .into_iter()
                                                    .find(|o| {
                                                        matches!(
                                                            o.kind,
                                                            crate::acp::protocol::PermissionOptionKind::AllowOnce
                                                        )
                                                    })
                                                    .map(|o| o.option_id)
                                            });
                                        match allow_opt {
                                            Some(option_id) => AcpPermissionDecision::SelectOption { option_id },
                                            None => AcpPermissionDecision::Cancel,
                                        }
                                    }
                                    super::wire::Decision::Deny => AcpPermissionDecision::Deny,
                                };
                                if let Err(err) = client.resolve_permission(&request_id, acp_dec).await {
                                    let _ = msg_tx.send(super::session::Msg::Stderr(err.to_string()));
                                }
                            }
                            BackendControl::SetMode {
                                mode,
                                acknowledged: _,
                                reply,
                            } => {
                                if matches!(transport, AcpTransport::Ssh { .. }) {
                                    if let Err(err) = super::refuse_unattended_remote(&mode) {
                                        let _ = reply.send(Err(err));
                                        continue;
                                    }
                                }
                                ev_task.abort();
                                client.shutdown().await;
                                gen += 1;

                                let restarted = match spawn_acp_client(&config, &transport) {
                                    Ok(new_client) => match new_client.initialize().await {
                                        Ok(_) => match new_client.new_session(cwd.clone(), Vec::new()).await {
                                            Ok(new_sess) => Ok((new_client, new_sess.session_id)),
                                            Err(err) => {
                                                new_client.shutdown().await;
                                                Err(format!(
                                                    "Could not start ACP session after mode switch: {err}"
                                                ))
                                            }
                                        },
                                        Err(err) => {
                                            new_client.shutdown().await;
                                            Err(format!(
                                                "Could not initialize ACP agent after mode switch: {err}"
                                            ))
                                        }
                                    },
                                    Err(err) => Err(err),
                                };

                                match restarted {
                                    Ok((new_client, new_sid)) => {
                                        current_mode = mode;
                                        session_id = new_sid;
                                        client = new_client;
                                        ev_task = attach_acp_event_task(&client, &msg_tx, &eof_tx, gen);
                                        let _ = reply.send(Ok(()));
                                    }
                                    Err(err) => {
                                        let _ = reply.send(Err(err.clone()));
                                        exit_reason = Some(err);
                                        break;
                                    }
                                }
                            }
                            BackendControl::Interrupt => {
                                let _ = client.cancel(&session_id).await;
                            }
                            BackendControl::Stop => {
                                stopped = true;
                                break;
                            }
                        }
                    }
                    eof_gen = eof_rx.recv() => {
                        let Some(eof_gen) = eof_gen else {
                            break;
                        };
                        if eof_gen != gen {
                            continue;
                        }
                        if !matches!(transport, AcpTransport::Ssh { .. }) {
                            break;
                        }
                        let exit_code = client.try_exit_code();
                        let tail = client.stderr_tail();
                        if !super::ssh::is_transient_ssh_disconnect(exit_code, &tail) {
                            break;
                        }
                        ev_task.abort();
                        client.shutdown().await;

                        let mut reconnected = false;
                        let max = super::ssh::SSH_RECONNECT_DELAYS.len();
                        for (idx, delay) in super::ssh::SSH_RECONNECT_DELAYS.iter().enumerate() {
                            let attempt = idx + 1;
                            let _ = msg_tx.send(super::session::Msg::Reconnecting { attempt, max });
                            tokio::select! {
                                _ = tokio::time::sleep(*delay) => {}
                                cmd = ctrl_rx.recv() => {
                                    if matches!(cmd, None | Some(BackendControl::Stop)) {
                                        stopped = true;
                                        break;
                                    }
                                }
                            }
                            if stopped {
                                break;
                            }
                            if let Err(err) = super::refuse_unattended_remote(&current_mode) {
                                exit_reason = Some(err);
                                break;
                            }
                            gen += 1;
                            match spawn_acp_client(&config, &transport) {
                                Ok(new_client) => {
                                    if new_client.initialize().await.is_ok() {
                                        if let Ok(new_sess) = new_client.new_session(cwd.clone(), Vec::new()).await {
                                            session_id = new_sess.session_id;
                                            client = new_client;
                                            ev_task = attach_acp_event_task(&client, &msg_tx, &eof_tx, gen);
                                            let _ = msg_tx.send(super::session::Msg::Reconnected { attempt });
                                            reconnected = true;
                                            break;
                                        }
                                    }
                                    new_client.shutdown().await;
                                }
                                Err(err) => {
                                    log::warn!(target: "mavi", "ACP SSH reconnect attempt {attempt} failed: {err}");
                                }
                            }
                        }
                        if !reconnected {
                            break;
                        }
                    }
                }
            }

            ev_task.abort();
            client.shutdown().await;
            let _ = msg_tx.send(super::session::Msg::Exit((
                exit_reason.unwrap_or_else(|| if stopped { "stopped" } else { "ended" }.to_string()),
                stopped,
            )));
        });
    })
    .map_err(|e| e.to_string())?;
    ready_rx
        .recv()
        .map_err(|_| "ACP driver exited before reporting startup status.".to_string())?
}

fn extract_delta_text(params: &Value) -> Option<&str> {
    params
        .get("delta")
        .and_then(Value::as_str)
        .or_else(|| params.pointer("/delta/text").and_then(Value::as_str))
        .or_else(|| params.get("text").and_then(Value::as_str))
}

fn extract_item_text(item: &Value) -> Option<String> {
    if let Some(s) = item.get("text").and_then(Value::as_str) {
        return Some(s.to_string());
    }
    let parts = item.get("content").and_then(Value::as_array)?;
    let joined: String = parts
        .iter()
        .filter_map(|p| p.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("");
    (!joined.is_empty()).then_some(joined)
}

fn extract_file_change_paths(value: &Value) -> Vec<String> {
    let mut paths = Vec::new();
    for key in ["changes", "files"] {
        if let Some(arr) = value.get(key).and_then(Value::as_array) {
            for entry in arr {
                if let Some(p) = entry
                    .get("path")
                    .or_else(|| entry.get("file_path"))
                    .or_else(|| entry.get("filePath"))
                    .and_then(Value::as_str)
                {
                    if !p.is_empty() && !paths.contains(&p.to_string()) {
                        paths.push(p.to_string());
                    }
                }
            }
        }
    }
    if let Some(p) = value
        .get("path")
        .or_else(|| value.get("file_path"))
        .or_else(|| value.get("filePath"))
        .and_then(Value::as_str)
    {
        if !p.is_empty() && !paths.contains(&p.to_string()) {
            paths.push(p.to_string());
        }
    }
    paths
}

fn extract_acp_execute_command(raw_input: Option<&Value>) -> Option<String> {
    let raw = raw_input?;
    if let Some(s) = raw.as_str() {
        return (!s.trim().is_empty()).then(|| s.to_owned());
    }
    let obj = raw.as_object()?;
    for key in ["command", "cmd", "shell_command", "script"] {
        let Some(val) = obj.get(key) else { continue };
        if let Some(s) = val.as_str() {
            if !s.trim().is_empty() {
                if let Some(args) = obj.get("args").and_then(Value::as_array) {
                    let arg_strs: Vec<&str> = args.iter().filter_map(Value::as_str).collect();
                    if !arg_strs.is_empty() && arg_strs.len() == args.len() {
                        return Some(format!("{s} {}", arg_strs.join(" ")));
                    }
                }
                return Some(s.to_owned());
            }
        }
        if let Some(arr) = val.as_array() {
            let parts: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
            if !parts.is_empty() && parts.len() == arr.len() {
                return Some(parts.join(" "));
            }
        }
    }
    None
}

fn extract_cost_usd(value: &Value) -> Option<f64> {
    value
        .get("totalCostUsd")
        .or_else(|| value.get("total_cost_usd"))
        .or_else(|| value.get("costUsd"))
        .or_else(|| value.get("cost_usd"))
        .or_else(|| value.pointer("/tokenUsage/totalCostUsd"))
        .or_else(|| value.pointer("/usage/total_cost_usd"))
        .and_then(Value::as_f64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::protocol::{
        PermissionOption, PermissionOptionKind, PermissionToolCall, RequestPermissionParams,
    };
    use crate::acp::AcpPendingPermission;
    use crate::mavi::wire::{self, Signal};

    #[test]
    fn codex_policy_mapping_enforces_bypass_acknowledgement() {
        use crate::isolation::policy::IsolationPosture;

        assert_eq!(
            codex_policy_for_mode("ask", false, IsolationPosture::Native).unwrap(),
            (
                CodexApprovalPolicy::OnRequest,
                CodexSandboxMode::WorkspaceWrite
            )
        );
        assert_eq!(
            codex_policy_for_mode("plan", false, IsolationPosture::Native).unwrap(),
            (CodexApprovalPolicy::Untrusted, CodexSandboxMode::ReadOnly)
        );
        assert_eq!(
            codex_policy_for_mode("edit", false, IsolationPosture::Native).unwrap(),
            (
                CodexApprovalPolicy::OnFailure,
                CodexSandboxMode::WorkspaceWrite
            )
        );
        assert!(codex_policy_for_mode("bypass", false, IsolationPosture::Native).is_err());
        assert!(codex_policy_for_mode("ask", true, IsolationPosture::Native).is_err());
        assert_eq!(
            codex_policy_for_mode("bypass", true, IsolationPosture::Native).unwrap(),
            (
                CodexApprovalPolicy::Never,
                CodexSandboxMode::DangerFullAccess
            )
        );
    }

    #[test]
    fn codex_policy_rejects_bypass_and_danger_full_access_under_non_native_posture() {
        use crate::isolation::policy::IsolationPosture;

        for posture in [IsolationPosture::Contained, IsolationPosture::Container] {
            for acknowledged in [false, true] {
                let err = codex_policy_for_mode("bypass", acknowledged, posture)
                    .expect_err("bypass must be rejected under non-Native posture");
                assert!(err.contains("prohibited"), "{posture:?}: {err}");
            }
            for mode in [
                "inspect",
                "ask",
                "plan",
                "edit",
                "preapproved",
                "auto_review",
            ] {
                let (_, sandbox) = codex_policy_for_mode(mode, false, posture)
                    .unwrap_or_else(|e| panic!("{mode} under {posture:?} should succeed: {e}"));
                assert!(
                    matches!(
                        sandbox,
                        CodexSandboxMode::ReadOnly | CodexSandboxMode::WorkspaceWrite
                    ),
                    "expected ReadOnly or WorkspaceWrite for {mode} under {posture:?}, got {sandbox:?}"
                );
            }
        }
    }

    #[test]
    fn translates_codex_turn_delta_diff_cost_and_completion_into_mavi_events() {
        let delta = translate_codex_notification(&CodexNotification {
            method: "item/agentMessage/delta".into(),
            params: json!({ "delta": "Hello " }),
        });
        let prep_delta = wire::prepare(delta.lines[0].clone());
        assert!(!prep_delta.keep, "deltas remain live-only");
        assert_eq!(
            prep_delta.value.unwrap()["event"]["delta"]["text"],
            "Hello "
        );

        let diff = translate_codex_notification(&CodexNotification {
            method: "item/completed".into(),
            params: json!({
                "item": {
                    "id": "fc-1",
                    "type": "fileChange",
                    "changes": [{ "path": "src/auth.rs", "kind": "modify" }],
                    "diff": "@@ -1 +1 @@\n-old\n+new"
                }
            }),
        });
        assert_eq!(diff.touched_paths, vec!["src/auth.rs"]);
        assert_eq!(diff.lines.len(), 2);
        let edit_line: Value = serde_json::from_str(&diff.lines[0]).unwrap();
        assert_eq!(edit_line["message"]["content"][0]["name"], "Edit");
        assert_eq!(
            edit_line["message"]["content"][0]["input"]["file_path"],
            "src/auth.rs"
        );

        let completed = translate_codex_notification(&CodexNotification {
            method: "turn/completed".into(),
            params: json!({ "status": "completed", "totalCostUsd": 0.125 }),
        });
        assert_eq!(completed.cost_usd, Some(0.125));
        let prep_done = wire::prepare(completed.lines[0].clone());
        assert_eq!(prep_done.signal, Signal::TurnEnded);
        assert_eq!(prep_done.value.unwrap()["total_cost_usd"], 0.125);
    }

    #[test]
    fn translates_codex_approval_into_pending_control_request() {
        let req = CodexApprovalRequest {
            rpc_id: json!(7),
            item_id: "item-cmd-7".into(),
            thread_id: "thr-1".into(),
            turn_id: "turn-1".into(),
            method: "item/commandExecution/requestApproval".into(),
            summary: "cargo test".into(),
            canonical_bytes: r#"{"command":"cargo test","reason":"Run tests"}"#.into(),
            input_sha256: "abc123".into(),
        };
        let line = translate_codex_approval(&req);
        let prep = wire::prepare(line);
        assert_eq!(
            prep.signal,
            Signal::PermissionRequest {
                request_id: "item-cmd-7".into()
            }
        );
        let mut pending = wire::Pending::default();
        assert!(pending.record("item-cmd-7", prep.raw.as_ref().unwrap()));
        let (tool, input) = pending.peek("item-cmd-7").unwrap();
        assert_eq!(tool, "Bash");
        assert_eq!(input["command"], "cargo test");
    }

    #[test]
    fn translates_acp_updates_and_permission_requests() {
        let update_ev = AcpEvent::SessionUpdate(SessionUpdateNotification {
            session_id: "s-1".into(),
            update: SessionUpdate::ToolCall {
                tool_call_id: "tc-9".into(),
                title: "Edit config".into(),
                kind: Some("edit".into()),
                status: Some("in_progress".into()),
                raw_input: Some(json!({ "file_path": "src/lib.rs" })),
                locations: vec![crate::acp::protocol::ToolCallLocation {
                    path: "src/lib.rs".into(),
                    line: Some(10),
                }],
            },
        });
        let translated = translate_acp_event(&update_ev);
        assert_eq!(translated.touched_paths, vec!["src/lib.rs"]);
        let v: Value = serde_json::from_str(&translated.lines[0]).unwrap();
        assert_eq!(v["message"]["content"][0]["name"], "Edit");

        let perm_ev = AcpEvent::PermissionRequest(AcpPendingPermission {
            request_id: "tc-9".into(),
            rpc_id: json!(42),
            params: RequestPermissionParams {
                session_id: "s-1".into(),
                tool_call: PermissionToolCall {
                    tool_call_id: "tc-9".into(),
                    title: Some("Run cargo test".into()),
                    kind: Some("execute".into()),
                    raw_input: Some(json!({ "cmd": "cargo test" })),
                    locations: vec![],
                },
                options: vec![PermissionOption {
                    option_id: "allow-once".into(),
                    name: "Allow once".into(),
                    kind: PermissionOptionKind::AllowOnce,
                }],
            },
        });
        let perm_out = translate_acp_event(&perm_ev);
        let prep = wire::prepare(perm_out.lines[0].clone());
        assert_eq!(
            prep.signal,
            Signal::PermissionRequest {
                request_id: "tc-9".into()
            }
        );
        let perm_val = prep.value.expect("permission line parses");
        assert_eq!(perm_val["request"]["tool_name"], "Bash");
        assert_eq!(perm_val["request"]["input"]["command"], "cargo test");

        // Also verify `command`, argv array, and plain string shapes.
        assert_eq!(
            extract_acp_execute_command(Some(&json!({ "command": "git status" }))).as_deref(),
            Some("git status")
        );
        assert_eq!(
            extract_acp_execute_command(Some(&json!({ "command": ["cargo", "test", "--lib"] })))
                .as_deref(),
            Some("cargo test --lib")
        );
        assert_eq!(
            extract_acp_execute_command(Some(&json!("echo hi"))).as_deref(),
            Some("echo hi")
        );
    }

    #[test]
    fn translates_codex_usage_limit_failures_into_rate_limit_event() {
        let notif = CodexNotification {
            method: "turn/completed".into(),
            params: json!({
                "status": "failed",
                "error": {
                    "codexErrorInfo": "usageLimitExceeded",
                    "message": "Usage limit exceeded. Please try again in 2m.",
                    "resetsAt": 1795890600
                }
            }),
        };
        let out = translate_codex_notification(&notif);
        assert_eq!(out.lines.len(), 2);
        let prep = wire::prepare(out.lines[0].clone());
        match prep.signal {
            Signal::RateLimited {
                reset_at_ms,
                retry_after_ms,
                status,
                message,
            } => {
                assert_eq!(reset_at_ms, Some(1_795_890_600_000));
                assert_eq!(retry_after_ms, Some(120_000));
                assert_eq!(status.as_deref(), Some("rejected"));
                assert!(message.unwrap().contains("Usage limit exceeded"));
            }
            other => panic!("expected RateLimited, got {other:?}"),
        }
        let result_val: Value = serde_json::from_str(&out.lines[1]).unwrap();
        assert_eq!(result_val["type"], "result");
        assert_eq!(result_val["is_error"], true);

        // Non-rate-limit errors must not emit rate_limit_event.
        let normal_err = CodexNotification {
            method: "error".into(),
            params: json!({ "message": "Syntax error in prompt" }),
        };
        assert!(translate_codex_notification(&normal_err).lines.is_empty());
    }

    #[test]
    fn ssh_backend_command_confines_environment_and_quotes_remote_script() {
        let std_cmd =
            build_ssh_backend_command("devbox", "~/code/app", "codex", &["app-server".into()])
                .unwrap();
        assert!(
            std_cmd.get_program().to_string_lossy().ends_with("ssh"),
            "expected ssh binary, got {:?}",
            std_cmd.get_program()
        );
        let args: Vec<String> = std_cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let sep = args
            .iter()
            .position(|a| a == "--")
            .expect("must pass -- before host");
        assert_eq!(args.get(sep + 1).map(String::as_str), Some("devbox"));
        let remote_script = args.get(sep + 2).expect("must pass remote script");
        assert!(remote_script.contains("codex"));
        assert!(remote_script.contains("app-server"));
        for (key, _) in std_cmd.get_envs() {
            let k = key.to_string_lossy();
            assert!(
                crate::mavi::ssh::kept_env_names().any(|name| name == k.as_ref()),
                "unexpected env var leaked to ssh backend spawn: {k}"
            );
        }
    }

    #[test]
    fn translates_codex_token_usage_preserving_tokens_and_context_window() {
        let usage = translate_codex_notification(&CodexNotification {
            method: "thread/tokenUsage/updated".into(),
            params: json!({
                "totalCostUsd": 0.42,
                "modelContextWindow": 200_000,
                "tokenUsage": {
                    "last": {
                        "inputTokens": 48_000,
                        "cachedInputTokens": 12_000,
                        "outputTokens": 650,
                        "totalTokens": 60_650
                    }
                }
            }),
        });
        assert_eq!(usage.cost_usd, Some(0.42));
        assert_eq!(usage.lines.len(), 1);
        let parsed: Value = serde_json::from_str(&usage.lines[0]).unwrap();
        assert_eq!(parsed["type"], "mavi_codex_usage");
        assert_eq!(parsed["cost_usd"], 0.42);
        assert_eq!(parsed["token_usage"]["modelContextWindow"], 200_000);
        assert_eq!(parsed["token_usage"]["last"]["totalTokens"], 60_650);
    }
}
