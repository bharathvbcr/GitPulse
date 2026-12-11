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
/// refused without explicit `acknowledged == true`.
pub fn codex_policy_for_mode(
    mode: &str,
    acknowledged: bool,
) -> Result<(CodexApprovalPolicy, CodexSandboxMode), String> {
    if mode == "bypass" && !acknowledged {
        return Err("Bypass mode requires explicit acknowledgement.".into());
    }
    if mode != "bypass" && acknowledged {
        return Err("Only bypass mode takes an acknowledgement.".into());
    }
    match mode {
        "inspect" => Ok((CodexApprovalPolicy::Never, CodexSandboxMode::ReadOnly)),
        "ask" => Ok((
            CodexApprovalPolicy::OnRequest,
            CodexSandboxMode::WorkspaceWrite,
        )),
        "plan" => Ok((CodexApprovalPolicy::Untrusted, CodexSandboxMode::ReadOnly)),
        "edit" => Ok((
            CodexApprovalPolicy::OnFailure,
            CodexSandboxMode::WorkspaceWrite,
        )),
        "preapproved" | "auto_review" => Ok((
            CodexApprovalPolicy::OnRequest,
            CodexSandboxMode::WorkspaceWrite,
        )),
        "bypass" => Ok((
            CodexApprovalPolicy::Never,
            CodexSandboxMode::DangerFullAccess,
        )),
        other => Err(format!("Unsupported permission mode for Codex: {other}")),
    }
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
            out.lines.push(super::wire::synthetic(
                "mavi_codex_usage",
                json!({
                    "cost_usd": cost,
                    "token_usage": params.get("tokenUsage").or_else(|| params.get("usage")).cloned().unwrap_or(Value::Null)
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
        _ => {}
    }

    out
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
            out.lines.push(
                json!({
                    "type": "control_request",
                    "request_id": req.request_id,
                    "request": {
                        "subtype": "can_use_tool",
                        "tool_name": tool_name,
                        "input": {
                            "title": req.params.tool_call.title,
                            "raw_input": req.params.tool_call.raw_input,
                            "options": req.params.options,
                        },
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
/// `interrupt`, `set_mode`, `stop`) to a Codex, ACP, or Manvi-supervised async driver task.
pub(crate) enum BackendControl {
    SendTurn {
        text: String,
    },
    Answer {
        request_id: String,
        decision: super::wire::Decision,
    },
    SetMode {
        request_id: String,
        wire_mode: &'static str,
    },
    Interrupt,
    Stop,
}

/// Spawns a background driver thread running a `CodexAppServerClient` session
/// and feeding translated Mavi `Msg` events back to `Session::process`.
pub(crate) fn spawn_codex_driver(
    config: CodexLaunchConfig,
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
            let client = match CodexAppServerClient::spawn(config) {
                Ok(c) => {
                    let _ = ready_tx.send(Ok(()));
                    Arc::new(c)
                }
                Err(err) => {
                    let msg = format!("Could not start Codex app-server: {err}");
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
            let thread_id = match thread_res {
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

            let active_turn_id: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
            let notif_client = Arc::clone(&client);
            let notif_tx = msg_tx.clone();
            let notif_turn = Arc::clone(&active_turn_id);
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
            });

            let appr_client = Arc::clone(&client);
            let appr_tx = msg_tx.clone();
            let appr_task = tokio::spawn(async move {
                while let Some(req) = appr_client.next_approval_request().await {
                    let line = translate_codex_approval(&req);
                    if appr_tx.send(super::session::Msg::Line(line)).is_err() {
                        return;
                    }
                }
            });

            let mut stopped = false;
            while let Some(cmd) = ctrl_rx.recv().await {
                match cmd {
                    BackendControl::SendTurn { text } => {
                        match client.turn_start(&thread_id, &text, None).await {
                            Ok(tid) => {
                                *active_turn_id.lock().unwrap_or_else(|p| p.into_inner()) =
                                    Some(tid);
                            }
                            Err(err) => {
                                let _ = msg_tx.send(super::session::Msg::Stderr(err.to_string()));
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
                    BackendControl::SetMode { .. } => {}
                    BackendControl::Stop => {
                        stopped = true;
                        break;
                    }
                }
            }

            notif_task.abort();
            appr_task.abort();
            client.shutdown().await;
            let _ = msg_tx.send(super::session::Msg::Exit((
                if stopped { "stopped" } else { "ended" }.to_string(),
                stopped,
            )));
        });
    })
    .map_err(|e| e.to_string())?;
    ready_rx
        .recv()
        .map_err(|_| "Codex driver exited before reporting startup status.".to_string())?
}

/// Spawns a background driver thread running an [`AcpClient`] session and
/// feeding translated Mavi `Msg` events back to `Session::process`.
pub(crate) fn spawn_acp_driver(
    config: AcpLaunchConfig,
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
            let client = match AcpClient::spawn(config, None) {
                Ok(c) => {
                    let _ = ready_tx.send(Ok(()));
                    Arc::new(c)
                }
                Err(err) => {
                    let msg = err.to_string();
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
            let sess = match client.new_session(cwd, Vec::new()).await {
                Ok(s) => s,
                Err(err) => {
                    let _ = msg_tx.send(super::session::Msg::Stderr(err.to_string()));
                    client.shutdown().await;
                    let _ = msg_tx.send(super::session::Msg::Exit((err.to_string(), false)));
                    return;
                }
            };
            let session_id = sess.session_id;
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

            let ev_client = Arc::clone(&client);
            let ev_tx = msg_tx.clone();
            let ev_task = tokio::spawn(async move {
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
            });

            let mut stopped = false;
            while let Some(cmd) = ctrl_rx.recv().await {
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
                    BackendControl::Interrupt => {
                        let _ = client.cancel(&session_id).await;
                    }
                    BackendControl::SetMode { .. } => {}
                    BackendControl::Stop => {
                        stopped = true;
                        break;
                    }
                }
            }

            ev_task.abort();
            client.shutdown().await;
            let _ = msg_tx.send(super::session::Msg::Exit((
                if stopped { "stopped" } else { "ended" }.to_string(),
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
        assert_eq!(
            codex_policy_for_mode("ask", false).unwrap(),
            (
                CodexApprovalPolicy::OnRequest,
                CodexSandboxMode::WorkspaceWrite
            )
        );
        assert_eq!(
            codex_policy_for_mode("plan", false).unwrap(),
            (CodexApprovalPolicy::Untrusted, CodexSandboxMode::ReadOnly)
        );
        assert_eq!(
            codex_policy_for_mode("edit", false).unwrap(),
            (
                CodexApprovalPolicy::OnFailure,
                CodexSandboxMode::WorkspaceWrite
            )
        );
        assert!(codex_policy_for_mode("bypass", false).is_err());
        assert!(codex_policy_for_mode("ask", true).is_err());
        assert_eq!(
            codex_policy_for_mode("bypass", true).unwrap(),
            (
                CodexApprovalPolicy::Never,
                CodexSandboxMode::DangerFullAccess
            )
        );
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
    }

    #[test]
    fn translates_manvi_mavi_events_for_approvals_streaming_and_supervisor_telemetry() {
        let delta = ManviMaviEvent {
            seq: 1,
            kind: "assistant".into(),
            text: Some("Working on it".into()),
            ..Default::default()
        };
        let lines = translate_manvi_mavi_event(&delta);
        assert_eq!(lines.len(), 1);
        let parsed: Value = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(parsed["type"], "stream_event");
        assert_eq!(parsed["event"]["delta"]["text"], "Working on it");

        let approval = ManviMaviEvent {
            seq: 2,
            kind: "approval".into(),
            approval_id: Some("appr-9".into()),
            tool_name: Some("Bash".into()),
            command: Some("cargo test".into()),
            ..Default::default()
        };
        let appr_lines = translate_manvi_mavi_event(&approval);
        let prep = wire::prepare(appr_lines[0].clone());
        assert_eq!(
            prep.signal,
            Signal::PermissionRequest {
                request_id: "appr-9".into()
            }
        );

        let result = ManviMaviEvent {
            seq: 3,
            kind: "result".into(),
            cost_usd: 0.42,
            stalled: true,
            no_progress_steps: 3,
            budget_exceeded: true,
            is_error: true,
            text: Some("E_BUDGET_EXCEEDED".into()),
            ..Default::default()
        };
        let res_lines = translate_manvi_mavi_event(&result);
        assert_eq!(res_lines.len(), 2);
        let res_val: Value = serde_json::from_str(&res_lines[0]).unwrap();
        assert_eq!(res_val["type"], "result");
        assert_eq!(res_val["total_cost_usd"], 0.42);
        assert_eq!(res_val["is_error"], true);
        let sup_val: Value = serde_json::from_str(&res_lines[1]).unwrap();
        assert_eq!(sup_val["type"], "mavi_supervisor");
        assert_eq!(sup_val["stalled"], true);
        assert_eq!(sup_val["budget_exceeded"], true);
    }
}

/// Configuration for a local Mavi session hosted through Manvi's `work.mavi.*`
/// progress-aware execution supervisor.
#[derive(Debug, Clone)]
pub(crate) struct ManviMaviLaunchConfig {
    pub provider: String,
    pub cwd: String,
    pub permission_mode: String,
    pub model: Option<String>,
    pub resume: Option<String>,
    pub max_turns: Option<u32>,
    pub max_budget_usd: Option<f64>,
    pub stall_limit: Option<u32>,
    pub budget_group: Option<String>,
}

/// Wire event returned by Manvi's `work.mavi.poll`.
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct ManviMaviEvent {
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub tool_id: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub input: Option<Value>,
    #[serde(default)]
    pub output: Option<String>,
    #[serde(default)]
    pub is_error: bool,
    #[serde(default)]
    pub approval_id: Option<String>,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub stalled: bool,
    #[serde(default)]
    pub no_progress_steps: u32,
    #[serde(default)]
    pub repeated: bool,
    #[serde(default)]
    pub truncated_by_steps: bool,
    #[serde(default)]
    pub budget_exceeded: bool,
}

/// Translates one event from Manvi's `work.mavi.poll` into Mavi NDJSON lines
/// so `Session::process` preserves inline permission prompts, turn diff
/// fingerprints, and supervisor stall/repeat/budget telemetry.
pub fn translate_manvi_mavi_event(ev: &ManviMaviEvent) -> Vec<String> {
    let mut lines = Vec::new();
    match ev.kind.as_str() {
        "assistant" | "delta" => {
            if let Some(text) = ev.text.as_deref().filter(|s| !s.is_empty()) {
                lines.push(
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
        "thinking" => {
            if let Some(text) = ev.text.as_deref().filter(|s| !s.is_empty()) {
                lines.push(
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
        "tool_start" => {
            let tool_name = ev.tool_name.as_deref().unwrap_or("Tool");
            let tool_id = ev.tool_id.as_deref().unwrap_or("tool");
            let input = ev.input.clone().unwrap_or_else(|| {
                ev.command
                    .as_deref()
                    .map(|cmd| json!({ "command": cmd }))
                    .unwrap_or_else(|| json!({}))
            });
            lines.push(
                json!({
                    "type": "assistant",
                    "message": {
                        "role": "assistant",
                        "content": [{
                            "type": "tool_use",
                            "id": tool_id,
                            "name": tool_name,
                            "input": input
                        }]
                    }
                })
                .to_string(),
            );
        }
        "tool_end" => {
            let tool_id = ev.tool_id.as_deref().unwrap_or("tool");
            let content = ev.output.as_deref().unwrap_or_default();
            lines.push(
                json!({
                    "type": "user",
                    "message": {
                        "role": "user",
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": tool_id,
                            "is_error": ev.is_error,
                            "content": content
                        }]
                    }
                })
                .to_string(),
            );
        }
        "approval" => {
            let req_id = ev
                .approval_id
                .as_deref()
                .or(ev.tool_id.as_deref())
                .unwrap_or("manvi-approval");
            let tool_name = ev.tool_name.as_deref().unwrap_or("Bash");
            let input = ev.input.clone().unwrap_or_else(|| {
                json!({
                    "command": ev.command.as_deref().unwrap_or_default(),
                })
            });
            lines.push(
                json!({
                    "type": "control_request",
                    "request_id": req_id,
                    "request": {
                        "subtype": "can_use_tool",
                        "tool_name": tool_name,
                        "input": input,
                        "tool_use_id": req_id,
                    }
                })
                .to_string(),
            );
        }
        "result" => {
            lines.push(
                json!({
                    "type": "result",
                    "subtype": if ev.is_error { "error" } else { "success" },
                    "is_error": ev.is_error,
                    "total_cost_usd": ev.cost_usd,
                    "result": ev.text.as_deref().unwrap_or_default(),
                })
                .to_string(),
            );
            if ev.stalled || ev.repeated || ev.budget_exceeded || ev.truncated_by_steps {
                lines.push(super::wire::synthetic(
                    "mavi_supervisor",
                    json!({
                        "stalled": ev.stalled,
                        "no_progress_steps": ev.no_progress_steps,
                        "repeated": ev.repeated,
                        "truncated_by_steps": ev.truncated_by_steps,
                        "budget_exceeded": ev.budget_exceeded,
                        "cost_usd": ev.cost_usd,
                    }),
                ));
            }
        }
        "error" => {
            if let Some(text) = ev.text.as_deref().filter(|s| !s.is_empty()) {
                lines.push(super::wire::synthetic(
                    "mavi_stderr",
                    json!({ "text": text }),
                ));
            }
        }
        _ => {}
    }
    lines
}

/// Spawns a background driver thread hosting a local Mavi session through
/// Manvi's `work.mavi.*` progress-aware execution supervisor with sub-100ms
/// streaming long-poll.
pub(crate) fn spawn_manvi_driver(
    config: ManviMaviLaunchConfig,
    msg_tx: std::sync::mpsc::Sender<super::session::Msg>,
    mut ctrl_rx: tokio::sync::mpsc::UnboundedReceiver<BackendControl>,
) -> Result<(), String> {
    use crate::harness::protocol::{
        OP_MAVI_ANSWER, OP_MAVI_INTERRUPT, OP_MAVI_POLL, OP_MAVI_SEND, OP_MAVI_START, OP_MAVI_STOP,
    };
    use crate::harness::sidecar;
    use std::time::Duration;

    let mut start_params = json!({
        "provider": config.provider,
        "cwd": config.cwd,
        "permission_mode": config.permission_mode,
    });
    if let Some(model) = config.model.as_deref().filter(|s| !s.is_empty()) {
        start_params["model"] = json!(model);
    }
    if let Some(resume) = config.resume.as_deref().filter(|s| !s.is_empty()) {
        start_params["resume"] = json!(resume);
    }
    if let Some(n) = config.max_turns.filter(|n| *n > 0) {
        start_params["max_turns"] = json!(n);
    }
    if let Some(b) = config.max_budget_usd.filter(|b| b.is_finite() && *b > 0.0) {
        start_params["max_budget_usd"] = json!(b);
    }
    if let Some(n) = config.stall_limit.filter(|n| *n > 0) {
        start_params["stall_limit"] = json!(n);
    }
    if let Some(g) = config.budget_group.as_deref().filter(|s| !s.is_empty()) {
        start_params["budget_group"] = json!(g);
    }

    let started = sidecar::call(
        OP_MAVI_START,
        Some(start_params),
        sidecar::MANAGED_PREPARE_TIMEOUT,
    )
    .map_err(|e| e.message())?;
    let session_id = started
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Manvi work.mavi.start returned no session_id".to_string())?
        .to_owned();
    let provider = config.provider.clone();
    let model = config.model.clone();

    crate::supervisor::spawn_one_of_many("mavi-manvi", "mavi", move || {
        let _ = msg_tx.send(super::session::Msg::Line(
            json!({
                "type": "system",
                "subtype": "init",
                "session_id": session_id,
                "backend": provider,
                "model": model,
                "supervised_by": "manvi",
            })
            .to_string(),
        ));

        let mut after_seq: u64 = 0;
        let mut stopped = false;
        let mut exit_reason = "ended".to_string();

        loop {
            // Drain all pending control messages without blocking before polling.
            while let Ok(ctrl) = ctrl_rx.try_recv() {
                match ctrl {
                    BackendControl::SendTurn { text } => {
                        let params = json!({
                            "session_id": session_id,
                            "prompt": text,
                        });
                        if let Err(err) = sidecar::call(
                            OP_MAVI_SEND,
                            Some(params),
                            sidecar::MANAGED_CONTINUE_TIMEOUT,
                        ) {
                            let _ = msg_tx.send(super::session::Msg::Stderr(err.message()));
                        }
                    }
                    BackendControl::Answer {
                        request_id,
                        decision,
                    } => {
                        let dec = match decision {
                            super::wire::Decision::Allow => "allow",
                            super::wire::Decision::Deny => "deny",
                        };
                        let params = json!({
                            "session_id": session_id,
                            "request_id": request_id,
                            "decision": dec,
                        });
                        if let Err(err) = sidecar::call(
                            OP_MAVI_ANSWER,
                            Some(params),
                            sidecar::DEFAULT_CALL_TIMEOUT,
                        ) {
                            let _ = msg_tx.send(super::session::Msg::Stderr(err.message()));
                        }
                    }
                    BackendControl::SetMode {
                        request_id,
                        wire_mode,
                    } => {
                        // Acknowledge live mode switch so Session::set_mode_with_timeout
                        // resolves cleanly with the updated MaviSummary.
                        let _ = msg_tx.send(super::session::Msg::Line(
                            json!({
                                "type": "control_response",
                                "response": {
                                    "subtype": "success",
                                    "request_id": request_id,
                                    "response": { "mode": wire_mode },
                                }
                            })
                            .to_string(),
                        ));
                    }
                    BackendControl::Interrupt => {
                        let params = json!({ "session_id": session_id });
                        if let Err(err) = sidecar::call(
                            OP_MAVI_INTERRUPT,
                            Some(params),
                            sidecar::DEFAULT_CALL_TIMEOUT,
                        ) {
                            let _ = msg_tx.send(super::session::Msg::Stderr(err.message()));
                        }
                    }
                    BackendControl::Stop => {
                        stopped = true;
                        exit_reason = "stopped".to_string();
                        let _ = sidecar::call(
                            OP_MAVI_STOP,
                            Some(json!({ "session_id": session_id })),
                            sidecar::MANAGED_STOP_TIMEOUT,
                        );
                        break;
                    }
                }
            }
            if stopped {
                break;
            }

            // Sub-100ms long-poll keeps streaming latency under 100ms while
            // staying responsive to control messages.
            let poll_params = json!({
                "session_id": session_id,
                "after_seq": after_seq,
                "timeout_ms": 80,
            });
            match sidecar::call(OP_MAVI_POLL, Some(poll_params), Duration::from_secs(5)) {
                Ok(val) => {
                    if let Some(events) = val.get("events").and_then(Value::as_array) {
                        for raw in events {
                            if let Ok(ev) = serde_json::from_value::<ManviMaviEvent>(raw.clone()) {
                                if ev.seq > after_seq {
                                    after_seq = ev.seq;
                                }
                                for line in translate_manvi_mavi_event(&ev) {
                                    if msg_tx.send(super::session::Msg::Line(line)).is_err() {
                                        stopped = true;
                                        break;
                                    }
                                }
                            }
                            if stopped {
                                break;
                            }
                        }
                    }
                    if val.get("ended").and_then(Value::as_bool).unwrap_or(false) {
                        if let Some(reason) = val.get("exit_error").and_then(Value::as_str) {
                            if !reason.is_empty() {
                                exit_reason = reason.to_string();
                            }
                        }
                        break;
                    }
                }
                Err(err) => {
                    exit_reason = err.message();
                    let _ = msg_tx.send(super::session::Msg::Stderr(exit_reason.clone()));
                    break;
                }
            }
        }

        let _ = msg_tx.send(super::session::Msg::Exit((exit_reason, stopped)));
    })
    .map_err(|e| e.to_string())?;
    Ok(())
}
