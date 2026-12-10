//! Codex (`codex app-server`) and ACP backend bridges for Mavi.
//!
//! Translates `CodexAppServerClient` structured turns, tool-call approvals,
//! diff updates, and cost/token notifications — as well as `AcpClient`
//! `session/update` and `session/request_permission` events — into Mavi's
//! standard NDJSON timeline and `wire::Pending` approval model.

use super::wire::{canonical_event, CanonicalEvent};
use crate::acp::protocol::{
    AcpPermissionDecision, ContentBlock, SessionUpdate, SessionUpdateNotification, StopReason,
};
use crate::acp::{AcpClient, AcpEvent, AcpLaunchConfig};
use crate::remote::codex_app_server::{
    CodexAppServerClient, CodexApprovalPolicy, CodexApprovalRequest, CodexLaunchConfig,
    CodexNotification, CodexSandboxMode,
};
use base64::Engine as _;
use serde_json::{json, Value};
use std::path::Path;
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
/// canonical timeline event vocabulary (`mavi_event`, `v: 1`).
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
            out.lines.push(canonical_event(&CanonicalEvent::TurnStart {
                turn_id,
                backend: Some("codex".into()),
            }));
        }
        "item/agentMessage/delta" | "agentMessage/delta" | "codex/event/agent_message_delta" => {
            if let Some(delta) = extract_delta_text(params) {
                out.lines.push(canonical_event(&CanonicalEvent::TextDelta {
                    text: delta.to_owned(),
                    message_id: None,
                    block_index: None,
                    parent_tool_use_id: None,
                    final_block: false,
                }));
            }
        }
        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
            if let Some(delta) = extract_delta_text(params) {
                out.lines
                    .push(canonical_event(&CanonicalEvent::ThinkingDelta {
                        thinking: delta.to_owned(),
                        message_id: None,
                        block_index: None,
                        parent_tool_use_id: None,
                        final_block: false,
                    }));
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
                            let message_id = item
                                .get("id")
                                .and_then(Value::as_str)
                                .map(str::to_owned);
                            out.lines.push(canonical_event(&CanonicalEvent::TextDelta {
                                text,
                                message_id,
                                block_index: Some(0),
                                parent_tool_use_id: None,
                                final_block: true,
                            }));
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
                        out.lines.push(canonical_event(&CanonicalEvent::ToolStart {
                            tool_id: item_id.to_owned(),
                            name: "Bash".into(),
                            input: json!({ "command": command }),
                            parent_tool_use_id: None,
                        }));
                    } else {
                        let output = item
                            .get("aggregatedOutput")
                            .or_else(|| item.get("stdout"))
                            .or_else(|| item.get("output"))
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let exit_code = item.get("exitCode").and_then(Value::as_i64);
                        let is_error = exit_code.is_some_and(|c| c != 0);
                        out.lines.push(canonical_event(&CanonicalEvent::ToolEnd {
                            tool_id: item_id.to_owned(),
                            is_error,
                            output: output.to_owned(),
                            hunks: None,
                            background_task_id: None,
                        }));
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
                        let raw_diff = item.get("diff").and_then(Value::as_str);
                        let parsed_diffs = raw_diff
                            .map(|diff| super::wire::parse_unified_diff_by_file(diff, &paths))
                            .unwrap_or_default();
                        for (path, _) in &parsed_diffs {
                            if !out.touched_paths.contains(path) {
                                out.touched_paths.push(path.clone());
                            }
                        }
                        if let Some(first) = out.touched_paths.first() {
                            out.lines.push(canonical_event(&CanonicalEvent::ToolStart {
                                tool_id: item_id.to_owned(),
                                name: "Edit".into(),
                                input: json!({ "file_path": first, "files": out.touched_paths }),
                                parent_tool_use_id: None,
                            }));
                        }
                        if let Some(diff) = raw_diff {
                            if parsed_diffs.is_empty() {
                                if let Some(first) = out.touched_paths.first() {
                                    out.lines.push(canonical_event(&CanonicalEvent::ToolDiff {
                                        tool_id: Some(item_id.to_owned()),
                                        path: first.clone(),
                                        hunks: Vec::new(),
                                        unified_diff: Some(diff.to_owned()),
                                    }));
                                }
                            } else {
                                for (path, hunks) in &parsed_diffs {
                                    out.lines.push(canonical_event(&CanonicalEvent::ToolDiff {
                                        tool_id: Some(item_id.to_owned()),
                                        path: path.clone(),
                                        hunks: hunks.clone(),
                                        unified_diff: Some(diff.to_owned()),
                                    }));
                                }
                            }
                        }
                        let first_hunks = parsed_diffs
                            .first()
                            .filter(|(_, h)| !h.is_empty())
                            .map(|(_, h)| h.clone());
                        out.lines.push(canonical_event(&CanonicalEvent::ToolEnd {
                            tool_id: item_id.to_owned(),
                            is_error: false,
                            output: String::new(),
                            hunks: first_hunks,
                            background_task_id: None,
                        }));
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
                        out.lines.push(canonical_event(&CanonicalEvent::ToolStart {
                            tool_id: item_id.to_owned(),
                            name: tool.to_owned(),
                            input: item.get("arguments").cloned().unwrap_or_else(|| json!({})),
                            parent_tool_use_id: None,
                        }));
                    } else {
                        let content = item
                            .get("result")
                            .map(|v| v.to_string())
                            .unwrap_or_default();
                        let is_error = item
                            .get("isError")
                            .or_else(|| item.get("is_error"))
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        out.lines.push(canonical_event(&CanonicalEvent::ToolEnd {
                            tool_id: item_id.to_owned(),
                            is_error,
                            output: content,
                            hunks: None,
                            background_task_id: None,
                        }));
                    }
                }
                _ => {}
            }
        }
        "turn/diff/updated" => {
            let paths = extract_file_change_paths(params);
            for p in &paths {
                if !out.touched_paths.contains(p) {
                    out.touched_paths.push(p.clone());
                }
            }
            let diff = params
                .get("diff")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let parsed = super::wire::parse_unified_diff_by_file(diff, &paths);
            for (path, _) in &parsed {
                if !out.touched_paths.contains(path) {
                    out.touched_paths.push(path.clone());
                }
            }
            if parsed.is_empty() {
                if let Some(first) = out.touched_paths.first() {
                    out.lines.push(canonical_event(&CanonicalEvent::ToolDiff {
                        tool_id: None,
                        path: first.clone(),
                        hunks: Vec::new(),
                        unified_diff: (!diff.is_empty()).then(|| diff.to_owned()),
                    }));
                }
            } else {
                for (path, hunks) in parsed {
                    out.lines.push(canonical_event(&CanonicalEvent::ToolDiff {
                        tool_id: None,
                        path,
                        hunks,
                        unified_diff: Some(diff.to_owned()),
                    }));
                }
            }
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
            out.lines.push(canonical_event(&CanonicalEvent::TurnEnd {
                subtype: subtype.to_owned(),
                is_error,
                duration_ms: None,
                total_cost_usd: cost,
                backend: Some("codex".into()),
                history: false,
            }));
        }
        _ => {}
    }

    out
}

/// Translates a `CodexApprovalRequest` into Mavi's canonical `approval_request`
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
    let reason = parsed_params
        .get("reason")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(r) = parsed_params.get("reason") {
        input["reason"] = r.clone();
    }
    if let Some(changes) = parsed_params.get("changes") {
        input["changes"] = changes.clone();
    }

    canonical_event(&CanonicalEvent::ApprovalRequest {
        request_id: req.item_id.clone(),
        tool_id: req.item_id.clone(),
        tool_name: tool_name.into(),
        input,
        reason,
    })
}

/// Result of translating one ACP event into Mavi timeline lines.
#[derive(Debug, Default, PartialEq)]
pub struct TranslatedAcpEvent {
    pub lines: Vec<String>,
    pub touched_paths: Vec<String>,
}

/// Translates an [`AcpEvent`] (`session/update` or `session/request_permission`)
/// into Mavi's canonical NDJSON timeline format (`mavi_event`, `v: 1`).
pub fn translate_acp_event(event: &AcpEvent) -> TranslatedAcpEvent {
    let mut out = TranslatedAcpEvent::default();
    match event {
        AcpEvent::SessionUpdate(SessionUpdateNotification { update, .. }) => match update {
            SessionUpdate::AgentMessageChunk { content } => {
                if let Some(text) = content.as_text() {
                    out.lines.push(canonical_event(&CanonicalEvent::TextDelta {
                        text: text.to_owned(),
                        message_id: None,
                        block_index: None,
                        parent_tool_use_id: None,
                        final_block: false,
                    }));
                }
            }
            SessionUpdate::AgentThoughtChunk { content } => {
                if let Some(text) = content.as_text() {
                    out.lines
                        .push(canonical_event(&CanonicalEvent::ThinkingDelta {
                            thinking: text.to_owned(),
                            message_id: None,
                            block_index: None,
                            parent_tool_use_id: None,
                            final_block: false,
                        }));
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
                out.lines.push(canonical_event(&CanonicalEvent::ToolStart {
                    tool_id: tool_call_id.clone(),
                    name: tool_name.to_owned(),
                    input: raw_input
                        .clone()
                        .unwrap_or_else(|| json!({ "title": title })),
                    parent_tool_use_id: None,
                }));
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
                out.lines.push(canonical_event(&CanonicalEvent::ToolEnd {
                    tool_id: tool_call_id.clone(),
                    is_error,
                    output: text,
                    hunks: None,
                    background_task_id: None,
                }));
            }
            SessionUpdate::Plan { entries } => {
                out.lines
                    .push(canonical_event(&CanonicalEvent::PlanUpdate {
                        entries: entries.clone(),
                    }));
            }
            _ => {}
        },
        AcpEvent::PermissionRequest(req) => {
            let tool_name = match req.params.tool_call.kind.as_deref() {
                Some("edit") | Some("delete") | Some("move") => "Edit",
                Some("execute") => "Bash",
                _ => req.params.tool_call.title.as_deref().unwrap_or("Tool"),
            };
            out.lines
                .push(canonical_event(&CanonicalEvent::ApprovalRequest {
                    request_id: req.request_id.clone(),
                    tool_id: req.params.tool_call.tool_call_id.clone(),
                    tool_name: tool_name.to_owned(),
                    input: json!({
                        "title": req.params.tool_call.title,
                        "raw_input": req.params.tool_call.raw_input,
                        "options": req.params.options,
                    }),
                    reason: req.params.tool_call.title.clone(),
                }));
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
/// `interrupt`, `stop`, `set_mode`) to a Codex or ACP async driver task.
pub(crate) enum BackendControl {
    SendTurn {
        text: String,
        attachments: Vec<super::wire::MaviAttachmentInput>,
    },
    Answer {
        request_id: String,
        decision: super::wire::Decision,
    },
    RestartWithMode {
        approval_policy: CodexApprovalPolicy,
        sandbox_mode: CodexSandboxMode,
        reply: std::sync::mpsc::SyncSender<Result<(), String>>,
    },
    Interrupt,
    Stop,
}

/// Converts a user prompt and validated attachments into ACP [`ContentBlock`]s.
pub fn build_acp_content_blocks(
    text: &str,
    attachments: &[super::wire::MaviAttachmentInput],
    local_root: Option<&Path>,
) -> Result<Vec<ContentBlock>, String> {
    let mut blocks = Vec::new();
    for att in attachments {
        if att.kind == "image" {
            let mime = att
                .mime_type
                .clone()
                .unwrap_or_else(|| "image/png".to_string());
            let uri = if let Some(b64) = att.data_base64.as_deref() {
                format!("data:{mime};base64,{b64}")
            } else if let Some(path) = att.path.as_deref() {
                let p = Path::new(path);
                let resolved = if p.is_absolute() {
                    p.to_path_buf()
                } else if let Some(root) = local_root {
                    root.join(p)
                } else {
                    p.to_path_buf()
                };
                if let Ok(bytes) = std::fs::read(&resolved) {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
                    format!("data:{mime};base64,{b64}")
                } else {
                    format!("file://{}", resolved.display())
                }
            } else {
                continue;
            };
            blocks.push(ContentBlock::Image {
                mime_type: Some(mime),
                uri: Some(uri),
            });
        } else {
            let uri = att.path.as_deref().map(|p| {
                let path = Path::new(p);
                let resolved = if path.is_absolute() {
                    path.to_path_buf()
                } else if let Some(root) = local_root {
                    root.join(path)
                } else {
                    path.to_path_buf()
                };
                format!("file://{}", resolved.display())
            });
            blocks.push(ContentBlock::Resource {
                resource: json!({
                    "uri": uri.unwrap_or_else(|| format!("attachment://{}", att.name)),
                    "name": att.name,
                    "mimeType": att.mime_type,
                }),
            });
        }
    }
    if !text.is_empty() || blocks.is_empty() {
        blocks.push(ContentBlock::text(text.to_string()));
    }
    Ok(blocks)
}

fn spawn_codex_listeners(
    client: &Arc<CodexAppServerClient>,
    msg_tx: &std::sync::mpsc::Sender<super::session::Msg>,
    active_turn_id: &Arc<Mutex<Option<String>>>,
) -> (tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>) {
    let notif_client = Arc::clone(client);
    let notif_tx = msg_tx.clone();
    let notif_turn = Arc::clone(active_turn_id);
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
pub(crate) fn spawn_codex_driver(
    mut config: CodexLaunchConfig,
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
            let mut client = match CodexAppServerClient::spawn(config.clone()) {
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
            let (mut notif_task, mut appr_task) =
                spawn_codex_listeners(&client, &msg_tx, &active_turn_id);

            let mut stopped = false;
            while let Some(cmd) = ctrl_rx.recv().await {
                match cmd {
                    BackendControl::SendTurn { text, .. } => {
                        match client.turn_start(&thread_id, &text, None).await {
                            Ok(tid) => {
                                *active_turn_id.lock().unwrap_or_else(|p| p.into_inner()) =
                                    Some(tid);
                            }
                            Err(err) => {
                                let _ = msg_tx.send(super::session::Msg::Stderr(err.to_string()));
                                let _ = msg_tx.send(super::session::Msg::Line(canonical_event(
                                    &CanonicalEvent::TurnEnd {
                                        subtype: "failed".into(),
                                        is_error: true,
                                        duration_ms: None,
                                        total_cost_usd: None,
                                        backend: Some("codex".into()),
                                        history: false,
                                    },
                                )));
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
                    BackendControl::RestartWithMode {
                        approval_policy,
                        sandbox_mode,
                        reply,
                    } => {
                        notif_task.abort();
                        appr_task.abort();
                        client.shutdown().await;

                        config.approval_policy = approval_policy;
                        config.sandbox_mode = sandbox_mode;

                        let next_client = match CodexAppServerClient::spawn(config.clone()) {
                            Ok(c) => Arc::new(c),
                            Err(err) => {
                                let msg = format!("Could not restart Codex app-server: {err}");
                                let _ = reply.send(Err(msg.clone()));
                                let _ = msg_tx.send(super::session::Msg::Exit((msg, false)));
                                return;
                            }
                        };
                        if let Err(err) = next_client.initialize().await {
                            let msg = format!("Could not initialize restarted Codex app-server: {err}");
                            next_client.shutdown().await;
                            let _ = reply.send(Err(msg.clone()));
                            let _ = msg_tx.send(super::session::Msg::Exit((msg, false)));
                            return;
                        }
                        if let Err(err) = next_client.thread_resume(&thread_id).await {
                            let msg = format!("Could not resume Codex thread after mode change: {err}");
                            next_client.shutdown().await;
                            let _ = reply.send(Err(msg.clone()));
                            let _ = msg_tx.send(super::session::Msg::Exit((msg, false)));
                            return;
                        }
                        *active_turn_id.lock().unwrap_or_else(|p| p.into_inner()) = None;
                        client = next_client;
                        let (nt, at) = spawn_codex_listeners(&client, &msg_tx, &active_turn_id);
                        notif_task = nt;
                        appr_task = at;
                        let _ = reply.send(Ok(()));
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

#[derive(Default)]
struct AcpStreamBuffer {
    text: String,
    thinking: String,
    block_seq: u32,
}

impl AcpStreamBuffer {
    fn flush(&mut self, tx: &std::sync::mpsc::Sender<super::session::Msg>) {
        if !self.thinking.is_empty() {
            let thinking = std::mem::take(&mut self.thinking);
            let idx = self.block_seq;
            self.block_seq = self.block_seq.saturating_add(1);
            let _ = tx.send(super::session::Msg::Line(canonical_event(
                &CanonicalEvent::ThinkingDelta {
                    thinking,
                    message_id: None,
                    block_index: Some(idx),
                    parent_tool_use_id: None,
                    final_block: true,
                },
            )));
        }
        if !self.text.is_empty() {
            let text = std::mem::take(&mut self.text);
            let idx = self.block_seq;
            self.block_seq = self.block_seq.saturating_add(1);
            let _ = tx.send(super::session::Msg::Line(canonical_event(
                &CanonicalEvent::TextDelta {
                    text,
                    message_id: None,
                    block_index: Some(idx),
                    parent_tool_use_id: None,
                    final_block: true,
                },
            )));
        }
    }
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
            let sess = match client.new_session(cwd.clone(), Vec::new()).await {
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

            let stream_buf = Arc::new(Mutex::new(AcpStreamBuffer::default()));
            let ev_client = Arc::clone(&client);
            let ev_tx = msg_tx.clone();
            let ev_buf = Arc::clone(&stream_buf);
            let ev_task = tokio::spawn(async move {
                while let Some(ev) = ev_client.next_event().await {
                    let is_closed = matches!(ev, AcpEvent::Closed);
                    if let AcpEvent::SessionUpdate(SessionUpdateNotification { update, .. }) = &ev {
                        match update {
                            SessionUpdate::AgentMessageChunk { content } => {
                                if let Some(text) = content.as_text() {
                                    ev_buf.lock().unwrap_or_else(|p| p.into_inner()).text.push_str(text);
                                }
                            }
                            SessionUpdate::AgentThoughtChunk { content } => {
                                if let Some(text) = content.as_text() {
                                    ev_buf.lock().unwrap_or_else(|p| p.into_inner()).thinking.push_str(text);
                                }
                            }
                            SessionUpdate::ToolCall { .. } => {
                                ev_buf.lock().unwrap_or_else(|p| p.into_inner()).flush(&ev_tx);
                            }
                            _ => {}
                        }
                    }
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
                    BackendControl::SendTurn { text, attachments } => {
                        let c = Arc::clone(&client);
                        let sid = session_id.clone();
                        let tx = msg_tx.clone();
                        let buf = Arc::clone(&stream_buf);
                        let root_path = std::path::PathBuf::from(&cwd);
                        tokio::spawn(async move {
                            let _ = tx.send(super::session::Msg::Line(canonical_event(
                                &CanonicalEvent::TurnStart {
                                    turn_id: None,
                                    backend: Some("acp".into()),
                                },
                            )));
                            let blocks = match build_acp_content_blocks(
                                &text,
                                &attachments,
                                Some(&root_path),
                            ) {
                                Ok(b) => b,
                                Err(err) => {
                                    let _ = tx.send(super::session::Msg::Stderr(err));
                                    let _ = tx.send(super::session::Msg::Line(canonical_event(
                                        &CanonicalEvent::TurnEnd {
                                            subtype: "failed".into(),
                                            is_error: true,
                                            duration_ms: None,
                                            total_cost_usd: None,
                                            backend: Some("acp".into()),
                                            history: false,
                                        },
                                    )));
                                    return;
                                }
                            };
                            let line = match c.prompt(sid, blocks).await {
                                Ok(res) => {
                                    buf.lock().unwrap_or_else(|p| p.into_inner()).flush(&tx);
                                    let is_error = !matches!(res.stop_reason, StopReason::EndTurn);
                                    let subtype = match res.stop_reason {
                                        StopReason::EndTurn => "success",
                                        StopReason::Cancelled => "interrupted",
                                        _ => "failed",
                                    };
                                    canonical_event(&CanonicalEvent::TurnEnd {
                                        subtype: subtype.into(),
                                        is_error,
                                        duration_ms: None,
                                        total_cost_usd: res.total_cost_usd,
                                        backend: Some("acp".into()),
                                        history: false,
                                    })
                                }
                                Err(err) => {
                                    buf.lock().unwrap_or_else(|p| p.into_inner()).flush(&tx);
                                    let _ = tx.send(super::session::Msg::Stderr(err.to_string()));
                                    canonical_event(&CanonicalEvent::TurnEnd {
                                        subtype: "failed".into(),
                                        is_error: true,
                                        duration_ms: None,
                                        total_cost_usd: None,
                                        backend: Some("acp".into()),
                                        history: false,
                                    })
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
                    BackendControl::RestartWithMode { reply, .. } => {
                        let _ = reply.send(Err(
                            "ACP sessions do not support mid-session permission mode changes."
                                .into(),
                        ));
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
        assert!(!prep_delta.keep, "non-final deltas remain live-only");
        let delta_val = prep_delta.value.unwrap();
        assert_eq!(delta_val["type"], "mavi_event");
        assert_eq!(delta_val["v"], wire::CANONICAL_EVENT_VERSION);
        assert_eq!(delta_val["kind"], "text_delta");
        assert_eq!(delta_val["text"], "Hello ");
        assert_eq!(delta_val["final_block"], false);

        let diff = translate_codex_notification(&CodexNotification {
            method: "item/completed".into(),
            params: json!({
                "item": {
                    "id": "fc-1",
                    "type": "fileChange",
                    "changes": [{ "path": "src/auth.rs", "kind": "modify" }],
                    "diff": "@@ -1,1 +1,1 @@\n-old\n+new"
                }
            }),
        });
        assert_eq!(diff.touched_paths, vec!["src/auth.rs"]);
        assert_eq!(diff.lines.len(), 3);
        let edit_line: Value = serde_json::from_str(&diff.lines[0]).unwrap();
        assert_eq!(edit_line["type"], "mavi_event");
        assert_eq!(edit_line["kind"], "tool_start");
        assert_eq!(edit_line["name"], "Edit");
        assert_eq!(edit_line["input"]["file_path"], "src/auth.rs");

        let diff_line: Value = serde_json::from_str(&diff.lines[1]).unwrap();
        assert_eq!(diff_line["kind"], "tool_diff");
        assert_eq!(diff_line["path"], "src/auth.rs");
        assert_eq!(diff_line["hunks"].as_array().unwrap().len(), 1);
        assert_eq!(diff_line["hunks"][0]["lines"][0], "-old");

        let end_line: Value = serde_json::from_str(&diff.lines[2]).unwrap();
        assert_eq!(end_line["kind"], "tool_end");
        assert_eq!(end_line["tool_id"], "fc-1");

        let completed = translate_codex_notification(&CodexNotification {
            method: "turn/completed".into(),
            params: json!({ "status": "completed", "totalCostUsd": 0.125 }),
        });
        assert_eq!(completed.cost_usd, Some(0.125));
        let prep_done = wire::prepare(completed.lines[0].clone());
        assert_eq!(prep_done.signal, Signal::TurnEnded);
        let done_val = prep_done.value.unwrap();
        assert_eq!(done_val["kind"], "turn_end");
        assert_eq!(done_val["total_cost_usd"], 0.125);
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
    fn translates_acp_updates_plan_and_permission_requests() {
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
        assert_eq!(v["type"], "mavi_event");
        assert_eq!(v["kind"], "tool_start");
        assert_eq!(v["name"], "Edit");

        let plan_ev = AcpEvent::SessionUpdate(SessionUpdateNotification {
            session_id: "s-1".into(),
            update: SessionUpdate::Plan {
                entries: vec![json!({ "content": "Run tests", "status": "in_progress" })],
            },
        });
        let plan_out = translate_acp_event(&plan_ev);
        let plan_val: Value = serde_json::from_str(&plan_out.lines[0]).unwrap();
        assert_eq!(plan_val["kind"], "plan_update");
        assert_eq!(plan_val["entries"][0]["content"], "Run tests");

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
    fn builds_acp_content_blocks_for_images_files_and_text() {
        let blocks = build_acp_content_blocks(
            "Inspect this",
            &[
                wire::MaviAttachmentInput {
                    path: None,
                    name: "shot.png".into(),
                    kind: "image".into(),
                    mime_type: Some("image/png".into()),
                    data_base64: Some("AQID".into()),
                    size_bytes: Some(3),
                },
                wire::MaviAttachmentInput {
                    path: Some("src/main.rs".into()),
                    name: "main.rs".into(),
                    kind: "file".into(),
                    mime_type: Some("text/plain".into()),
                    data_base64: None,
                    size_bytes: Some(12),
                },
            ],
            Some(Path::new("/tmp/repo")),
        )
        .unwrap();
        assert_eq!(blocks.len(), 3);
        assert!(matches!(
            &blocks[0],
            ContentBlock::Image {
                mime_type: Some(m),
                uri: Some(u),
            } if m == "image/png" && u == "data:image/png;base64,AQID"
        ));
        assert!(matches!(
            &blocks[1],
            ContentBlock::Resource { resource }
            if resource["uri"] == "file:///tmp/repo/src/main.rs" && resource["name"] == "main.rs"
        ));
        assert_eq!(blocks[2].as_text(), Some("Inspect this"));
    }
}
