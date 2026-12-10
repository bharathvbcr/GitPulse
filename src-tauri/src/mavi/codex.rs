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
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashSet;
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

/// Kind of streaming content block tracked by [`StreamTracker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamBlockKind {
    Text,
    Thinking,
}

/// One unified-diff hunk shaped like Claude Code's `tool_use_result.structuredPatch`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StructuredPatchHunk {
    pub old_start: usize,
    pub old_lines: usize,
    pub new_start: usize,
    pub new_lines: usize,
    pub lines: Vec<String>,
}

/// Stateful stream-block tracker that normalizes Codex and ACP incremental
/// deltas into Claude Code's `stream_event` lifecycle (`message_start` ->
/// `content_block_start` -> indexed `content_block_delta` -> `content_block_stop`
/// -> final `assistant` message) so `src/lib/mavi/reduce.ts` renders live tokens
/// and preserves final prose in the replay ring without modification.
#[derive(Debug)]
pub struct StreamTracker {
    prefix: &'static str,
    next_message_seq: u64,
    message_id: Option<String>,
    next_block_index: usize,
    active_block: Option<(usize, StreamBlockKind)>,
    active_buffer: String,
    completed_blocks: Vec<(StreamBlockKind, String)>,
    turn_seq: u64,
    emitted_diff_paths: HashSet<String>,
}

impl StreamTracker {
    pub fn new(prefix: &'static str) -> Self {
        Self {
            prefix,
            next_message_seq: 0,
            message_id: None,
            next_block_index: 0,
            active_block: None,
            active_buffer: String::new(),
            completed_blocks: Vec::new(),
            turn_seq: 0,
            emitted_diff_paths: HashSet::new(),
        }
    }

    fn alloc_message_id(&mut self) -> String {
        self.next_message_seq += 1;
        format!("{}-msg-{}", self.prefix, self.next_message_seq)
    }

    fn ensure_message(&mut self, out: &mut Vec<String>) {
        if self.message_id.is_some() {
            return;
        }
        let id = self.alloc_message_id();
        self.message_id = Some(id.clone());
        self.next_block_index = 0;
        self.active_block = None;
        self.active_buffer.clear();
        self.completed_blocks.clear();
        out.push(
            json!({
                "type": "stream_event",
                "event": {
                    "type": "message_start",
                    "message": { "id": id }
                }
            })
            .to_string(),
        );
    }

    fn close_active_block(&mut self, out: &mut Vec<String>) {
        let Some((index, kind)) = self.active_block.take() else {
            return;
        };
        out.push(
            json!({
                "type": "stream_event",
                "event": {
                    "type": "content_block_stop",
                    "index": index
                }
            })
            .to_string(),
        );
        let text = std::mem::take(&mut self.active_buffer);
        self.completed_blocks.push((kind, text));
    }

    /// Appends a streaming text or thinking delta, opening `message_start` and
    /// `content_block_start` with a monotonic `index` as needed.
    pub fn push_delta(&mut self, kind: StreamBlockKind, text: &str, out: &mut Vec<String>) {
        if text.is_empty() {
            return;
        }
        self.ensure_message(out);
        if self.active_block.is_some_and(|(_, active)| active != kind) {
            self.close_active_block(out);
        }
        let index = match self.active_block {
            Some((idx, _)) => idx,
            None => {
                let idx = self.next_block_index;
                self.next_block_index += 1;
                self.active_block = Some((idx, kind));
                self.active_buffer.clear();
                let content_block = match kind {
                    StreamBlockKind::Text => json!({ "type": "text", "text": "" }),
                    StreamBlockKind::Thinking => json!({ "type": "thinking", "thinking": "" }),
                };
                out.push(
                    json!({
                        "type": "stream_event",
                        "event": {
                            "type": "content_block_start",
                            "index": idx,
                            "content_block": content_block
                        }
                    })
                    .to_string(),
                );
                idx
            }
        };
        let delta = match kind {
            StreamBlockKind::Text => json!({ "type": "text_delta", "text": text }),
            StreamBlockKind::Thinking => json!({ "type": "thinking_delta", "thinking": text }),
        };
        out.push(
            json!({
                "type": "stream_event",
                "event": {
                    "type": "content_block_delta",
                    "index": index,
                    "delta": delta
                }
            })
            .to_string(),
        );
        self.active_buffer.push_str(text);
    }

    /// Closes any active streaming block and emits the final `assistant`
    /// message with matching `message.id` so live streamed blocks finalize in
    /// place and survive replay.
    pub fn flush_message(&mut self, out: &mut Vec<String>) {
        self.close_active_block(out);
        let Some(msg_id) = self.message_id.take() else {
            return;
        };
        self.next_block_index = 0;
        let content: Vec<Value> = self
            .completed_blocks
            .drain(..)
            .filter_map(|(kind, text)| match kind {
                StreamBlockKind::Text => {
                    (!text.is_empty()).then(|| json!({ "type": "text", "text": text }))
                }
                StreamBlockKind::Thinking => {
                    (!text.is_empty()).then(|| json!({ "type": "thinking", "thinking": text }))
                }
            })
            .collect();
        if !content.is_empty() {
            out.push(
                json!({
                    "type": "assistant",
                    "message": {
                        "id": msg_id,
                        "role": "assistant",
                        "content": content
                    }
                })
                .to_string(),
            );
        }
    }

    /// Finalizes a completed assistant text message (e.g. Codex `item/completed`
    /// `agentMessage`), reconciling with any streamed blocks so the prose is
    /// emitted once with the same `message.id`.
    pub fn finish_text_message(&mut self, final_text: Option<String>, out: &mut Vec<String>) {
        if self.message_id.is_some() {
            self.close_active_block(out);
            if let Some(text) = final_text {
                if let Some((_, last_text)) = self
                    .completed_blocks
                    .iter_mut()
                    .rev()
                    .find(|(kind, _)| *kind == StreamBlockKind::Text)
                {
                    *last_text = text;
                } else if !text.is_empty() {
                    self.completed_blocks.push((StreamBlockKind::Text, text));
                }
            }
            self.flush_message(out);
        } else if let Some(text) = final_text.filter(|t| !t.is_empty()) {
            let msg_id = self.alloc_message_id();
            out.push(
                json!({
                    "type": "assistant",
                    "message": {
                        "id": msg_id,
                        "role": "assistant",
                        "content": [{ "type": "text", "text": text }]
                    }
                })
                .to_string(),
            );
        }
    }

    pub fn begin_turn(&mut self) {
        self.turn_seq += 1;
        self.emitted_diff_paths.clear();
    }

    pub fn end_turn(&mut self, out: &mut Vec<String>) {
        self.flush_message(out);
        self.emitted_diff_paths.clear();
    }
}

/// Translates a `CodexNotification` from `codex app-server` into Mavi's
/// timeline event vocabulary using a fresh [`StreamTracker`].
pub fn translate_codex_notification(notif: &CodexNotification) -> TranslatedCodexNotification {
    let mut tracker = StreamTracker::new("codex");
    translate_codex_notification_with(&mut tracker, notif)
}

/// Stateful translation of a `CodexNotification` using `tracker` so deltas share
/// a `message_start` and monotonic `content_block` indices across notifications.
pub fn translate_codex_notification_with(
    tracker: &mut StreamTracker,
    notif: &CodexNotification,
) -> TranslatedCodexNotification {
    let mut out = TranslatedCodexNotification::default();
    let params = &notif.params;

    match notif.method.as_str() {
        "turn/started" => {
            tracker.begin_turn();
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
                tracker.push_delta(StreamBlockKind::Text, delta, &mut out.lines);
            }
        }
        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
            if let Some(delta) = extract_delta_text(params) {
                tracker.push_delta(StreamBlockKind::Thinking, delta, &mut out.lines);
            }
        }
        "item/started" | "item/completed" => {
            let item = params.get("item").unwrap_or(params);
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or_default();
            let completed = notif.method == "item/completed";

            match item_type {
                "agentMessage" | "agent_message" => {
                    if completed {
                        tracker.finish_text_message(extract_item_text(item), &mut out.lines);
                    }
                }
                "commandExecution" | "command_execution" => {
                    let item_id = item.get("id").and_then(Value::as_str).unwrap_or("cmd");
                    let command = item
                        .get("command")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if !completed {
                        tracker.flush_message(&mut out.lines);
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
                    let mut paths = extract_file_change_paths(item);
                    let item_id = item.get("id").and_then(Value::as_str).unwrap_or("edit");
                    if completed {
                        tracker.flush_message(&mut out.lines);
                        let patches = extract_file_change_patches(item, &paths);
                        for (p, _) in &patches {
                            if !paths.contains(p) {
                                paths.push(p.clone());
                            }
                        }
                        if !patches.is_empty() {
                            let multi = patches.len() > 1;
                            for (idx, (path, hunks)) in patches.iter().enumerate() {
                                let tool_id = if multi {
                                    format!("{item_id}:{idx}")
                                } else {
                                    item_id.to_owned()
                                };
                                emit_file_edit_pair(&tool_id, path, hunks, &mut out.lines);
                                tracker.emitted_diff_paths.insert(path.clone());
                            }
                        } else if !paths.is_empty() {
                            let multi = paths.len() > 1;
                            for (idx, path) in paths.iter().enumerate() {
                                let tool_id = if multi {
                                    format!("{item_id}:{idx}")
                                } else {
                                    item_id.to_owned()
                                };
                                emit_file_edit_pair(&tool_id, path, &[], &mut out.lines);
                                tracker.emitted_diff_paths.insert(path.clone());
                            }
                        }
                    }
                    for p in &paths {
                        if !out.touched_paths.contains(p) {
                            out.touched_paths.push(p.clone());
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
                        tracker.flush_message(&mut out.lines);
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
            let mut paths = extract_file_change_paths(params);
            let diff = params
                .get("diff")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let patches = parse_unified_diff_patches(diff, &paths);
            for (p, _) in &patches {
                if !paths.contains(p) {
                    paths.push(p.clone());
                }
            }
            for p in &paths {
                if !out.touched_paths.contains(p) {
                    out.touched_paths.push(p.clone());
                }
            }
            if !patches.is_empty() {
                tracker.flush_message(&mut out.lines);
                for (path, hunks) in &patches {
                    if tracker.emitted_diff_paths.contains(path) {
                        continue;
                    }
                    let tool_id = format!("codex-diff:{}:{path}", tracker.turn_seq);
                    emit_file_edit_pair(&tool_id, path, hunks, &mut out.lines);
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
            tracker.end_turn(&mut out.lines);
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
/// into Mavi's NDJSON timeline format using a fresh [`StreamTracker`].
pub fn translate_acp_event(event: &AcpEvent) -> TranslatedAcpEvent {
    let mut tracker = StreamTracker::new("acp");
    translate_acp_event_with(&mut tracker, event)
}

/// Stateful translation of an [`AcpEvent`] using `tracker` so incremental chunks
/// emit `message_start`, `content_block_start` with monotonic `index`, indexed
/// `content_block_delta`, `content_block_stop`, and final `assistant` messages.
pub fn translate_acp_event_with(
    tracker: &mut StreamTracker,
    event: &AcpEvent,
) -> TranslatedAcpEvent {
    let mut out = TranslatedAcpEvent::default();
    match event {
        AcpEvent::SessionUpdate(SessionUpdateNotification { update, .. }) => match update {
            SessionUpdate::AgentMessageChunk { content } => {
                if let Some(text) = content.as_text() {
                    tracker.push_delta(StreamBlockKind::Text, text, &mut out.lines);
                }
            }
            SessionUpdate::AgentThoughtChunk { content } => {
                if let Some(text) = content.as_text() {
                    tracker.push_delta(StreamBlockKind::Thinking, text, &mut out.lines);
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
                tracker.flush_message(&mut out.lines);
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
        AcpEvent::Closed => {
            tracker.flush_message(&mut out.lines);
        }
    }
    out
}

/// Control messages sent from synchronous `Session` methods (`send`, `answer`,
/// `interrupt`, `stop`) to a Codex or ACP async driver task.
pub(crate) enum BackendControl {
    SendTurn {
        text: String,
    },
    Answer {
        request_id: String,
        decision: super::wire::Decision,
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
                let mut stream_tracker = StreamTracker::new("codex");
                while let Some(notif) = notif_client.next_notification().await {
                    let translated = translate_codex_notification_with(&mut stream_tracker, &notif);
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

            let stream_tracker = Arc::new(Mutex::new(StreamTracker::new("acp")));
            let ev_client = Arc::clone(&client);
            let ev_tx = msg_tx.clone();
            let ev_tracker = Arc::clone(&stream_tracker);
            let ev_task = tokio::spawn(async move {
                while let Some(ev) = ev_client.next_event().await {
                    let is_closed = matches!(ev, AcpEvent::Closed);
                    let translated = {
                        let mut tracker = ev_tracker.lock().unwrap_or_else(|p| p.into_inner());
                        translate_acp_event_with(&mut tracker, &ev)
                    };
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
                        let turn_tracker = Arc::clone(&stream_tracker);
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
                            let mut flushed = Vec::new();
                            {
                                let mut tracker =
                                    turn_tracker.lock().unwrap_or_else(|p| p.into_inner());
                                tracker.end_turn(&mut flushed);
                            }
                            for flushed_line in flushed {
                                let _ = tx.send(super::session::Msg::Line(flushed_line));
                            }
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

fn emit_file_edit_pair(
    tool_use_id: &str,
    file_path: &str,
    hunks: &[StructuredPatchHunk],
    out: &mut Vec<String>,
) {
    out.push(
        json!({
            "type": "assistant",
            "message": {
                "role": "assistant",
                "content": [{
                    "type": "tool_use",
                    "id": tool_use_id,
                    "name": "Edit",
                    "input": { "file_path": file_path }
                }]
            }
        })
        .to_string(),
    );
    let mut user_line = json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{
                "type": "tool_result",
                "tool_use_id": tool_use_id,
                "is_error": false,
                "content": format!("Updated {file_path}")
            }]
        }
    });
    if !hunks.is_empty() {
        user_line["tool_use_result"] = json!({
            "structuredPatch": hunks
        });
    }
    out.push(user_line.to_string());
}

fn strip_diff_path_prefix(raw: &str) -> Option<String> {
    let trimmed = raw
        .split('\t')
        .next()
        .unwrap_or(raw)
        .trim()
        .trim_matches('"');
    if trimmed.is_empty() || trimmed == "/dev/null" {
        return None;
    }
    let stripped = trimmed
        .strip_prefix("a/")
        .or_else(|| trimmed.strip_prefix("b/"))
        .unwrap_or(trimmed);
    (!stripped.is_empty()).then(|| stripped.to_owned())
}

fn parse_hunk_range(token: &str) -> Option<(usize, usize)> {
    let body = token
        .strip_prefix('-')
        .or_else(|| token.strip_prefix('+'))?;
    if let Some((start, count)) = body.split_once(',') {
        Some((start.parse().ok()?, count.parse().ok()?))
    } else {
        Some((body.parse().ok()?, 1))
    }
}

fn parse_hunk_header(line: &str) -> Option<(usize, usize, usize, usize)> {
    let rest = line.strip_prefix("@@ ")?;
    let end = rest.find(" @@")?;
    let header = &rest[..end];
    let mut parts = header.split_whitespace();
    let old_tok = parts.next()?;
    let new_tok = parts.next()?;
    if !old_tok.starts_with('-') || !new_tok.starts_with('+') {
        return None;
    }
    let (old_start, old_lines) = parse_hunk_range(old_tok)?;
    let (new_start, new_lines) = parse_hunk_range(new_tok)?;
    Some((old_start, old_lines, new_start, new_lines))
}

/// Parses a unified diff (multi-file `diff --git` / `---`/`+++`, single-file,
/// or bare `@@` hunks) into `(file_path, Vec<StructuredPatchHunk>)` entries.
pub fn parse_unified_diff_patches(
    diff: &str,
    fallback_paths: &[String],
) -> Vec<(String, Vec<StructuredPatchHunk>)> {
    let mut results: Vec<(String, Vec<StructuredPatchHunk>)> = Vec::new();
    let mut current_path: Option<String> = None;
    let mut pending_old_path: Option<String> = None;
    let mut current_hunks: Vec<StructuredPatchHunk> = Vec::new();
    let mut active_hunk: Option<(StructuredPatchHunk, usize, usize)> = None;

    let flush_hunk = |active: &mut Option<(StructuredPatchHunk, usize, usize)>,
                      hunks: &mut Vec<StructuredPatchHunk>| {
        if let Some((hunk, _, _)) = active.take() {
            hunks.push(hunk);
        }
    };

    let flush_file = |path: &mut Option<String>,
                      old_path: &mut Option<String>,
                      hunks: &mut Vec<StructuredPatchHunk>,
                      out: &mut Vec<(String, Vec<StructuredPatchHunk>)>,
                      fallbacks: &[String]| {
        if hunks.is_empty() {
            *path = None;
            *old_path = None;
            return;
        }
        let resolved = path
            .take()
            .or_else(|| old_path.take())
            .or_else(|| fallbacks.first().cloned());
        if let Some(p) = resolved {
            if let Some((_, existing)) = out.iter_mut().find(|(ep, _)| ep == &p) {
                existing.extend(std::mem::take(hunks));
            } else {
                out.push((p, std::mem::take(hunks)));
            }
        } else {
            hunks.clear();
        }
        *old_path = None;
    };

    for raw_line in diff.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if let Some(rest) = line.strip_prefix("diff --git ") {
            flush_hunk(&mut active_hunk, &mut current_hunks);
            flush_file(
                &mut current_path,
                &mut pending_old_path,
                &mut current_hunks,
                &mut results,
                fallback_paths,
            );
            let mut parts = rest.split_whitespace();
            let a_part = parts.next().and_then(strip_diff_path_prefix);
            let b_part = parts.next().and_then(strip_diff_path_prefix);
            pending_old_path = a_part;
            current_path = b_part;
            continue;
        }
        if let Some(rest) = line.strip_prefix("--- ") {
            if active_hunk.is_none() || !current_hunks.is_empty() {
                flush_hunk(&mut active_hunk, &mut current_hunks);
                if !current_hunks.is_empty() {
                    flush_file(
                        &mut current_path,
                        &mut pending_old_path,
                        &mut current_hunks,
                        &mut results,
                        fallback_paths,
                    );
                }
            }
            pending_old_path = strip_diff_path_prefix(rest);
            continue;
        }
        if let Some(rest) = line.strip_prefix("+++ ") {
            if let Some(p) = strip_diff_path_prefix(rest) {
                current_path = Some(p);
            } else if current_path.is_none() {
                current_path = pending_old_path.clone();
            }
            continue;
        }
        if let Some((old_start, old_lines, new_start, new_lines)) = parse_hunk_header(line) {
            flush_hunk(&mut active_hunk, &mut current_hunks);
            active_hunk = Some((
                StructuredPatchHunk {
                    old_start,
                    old_lines,
                    new_start,
                    new_lines,
                    lines: Vec::new(),
                },
                0,
                0,
            ));
            continue;
        }
        if let Some((hunk, old_seen, new_seen)) = active_hunk.as_mut() {
            if line.starts_with("\\ No newline at end of file") {
                continue;
            }
            if let Some(first) = line.chars().next() {
                match first {
                    ' ' => {
                        hunk.lines.push(line.to_owned());
                        *old_seen += 1;
                        *new_seen += 1;
                    }
                    '-' => {
                        hunk.lines.push(line.to_owned());
                        *old_seen += 1;
                    }
                    '+' => {
                        hunk.lines.push(line.to_owned());
                        *new_seen += 1;
                    }
                    _ => {
                        flush_hunk(&mut active_hunk, &mut current_hunks);
                    }
                }
            } else if *old_seen < hunk.old_lines || *new_seen < hunk.new_lines {
                hunk.lines.push(" ".to_owned());
                *old_seen += 1;
                *new_seen += 1;
            }
        }
    }

    flush_hunk(&mut active_hunk, &mut current_hunks);
    flush_file(
        &mut current_path,
        &mut pending_old_path,
        &mut current_hunks,
        &mut results,
        fallback_paths,
    );
    results
}

fn extract_file_change_patches(
    item: &Value,
    fallback_paths: &[String],
) -> Vec<(String, Vec<StructuredPatchHunk>)> {
    if let Some(diff) = item.get("diff").and_then(Value::as_str) {
        let parsed = parse_unified_diff_patches(diff, fallback_paths);
        if !parsed.is_empty() {
            return parsed;
        }
    }
    let mut out = Vec::new();
    for key in ["changes", "files"] {
        if let Some(arr) = item.get(key).and_then(Value::as_array) {
            for entry in arr {
                let path = entry
                    .get("path")
                    .or_else(|| entry.get("file_path"))
                    .or_else(|| entry.get("filePath"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                if let Some(diff) = entry.get("diff").and_then(Value::as_str) {
                    let fb: Vec<String> = path.into_iter().collect();
                    out.extend(parse_unified_diff_patches(diff, &fb));
                }
            }
        }
    }
    out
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
        let mut tracker = StreamTracker::new("codex");
        let delta = translate_codex_notification_with(
            &mut tracker,
            &CodexNotification {
                method: "item/agentMessage/delta".into(),
                params: json!({ "delta": "Hello " }),
            },
        );
        // Opens message_start, content_block_start (index 0), and indexed content_block_delta.
        assert_eq!(delta.lines.len(), 3);
        let msg_start = wire::prepare(delta.lines[0].clone());
        assert!(!msg_start.keep);
        assert_eq!(
            msg_start.value.as_ref().unwrap()["event"]["type"],
            "message_start"
        );
        let msg_id = msg_start.value.as_ref().unwrap()["event"]["message"]["id"]
            .as_str()
            .unwrap()
            .to_owned();

        let blk_start = wire::prepare(delta.lines[1].clone());
        assert!(!blk_start.keep);
        assert_eq!(
            blk_start.value.as_ref().unwrap()["event"]["type"],
            "content_block_start"
        );
        assert_eq!(blk_start.value.as_ref().unwrap()["event"]["index"], 0);

        let prep_delta = wire::prepare(delta.lines[2].clone());
        assert!(!prep_delta.keep, "deltas remain live-only");
        assert_eq!(prep_delta.value.as_ref().unwrap()["event"]["index"], 0);
        assert_eq!(
            prep_delta.value.unwrap()["event"]["delta"]["text"],
            "Hello "
        );

        let delta2 = translate_codex_notification_with(
            &mut tracker,
            &CodexNotification {
                method: "item/agentMessage/delta".into(),
                params: json!({ "delta": "world" }),
            },
        );
        assert_eq!(delta2.lines.len(), 1);
        let v2: Value = serde_json::from_str(&delta2.lines[0]).unwrap();
        assert_eq!(v2["event"]["type"], "content_block_delta");
        assert_eq!(v2["event"]["index"], 0);
        assert_eq!(v2["event"]["delta"]["text"], "world");

        let diff = translate_codex_notification_with(
            &mut tracker,
            &CodexNotification {
                method: "item/completed".into(),
                params: json!({
                    "item": {
                        "id": "fc-1",
                        "type": "fileChange",
                        "changes": [{ "path": "src/auth.rs", "kind": "modify" }],
                        "diff": "@@ -1 +1 @@\n-old\n+new"
                    }
                }),
            },
        );
        assert_eq!(diff.touched_paths, vec!["src/auth.rs"]);
        // Flushes open prose block (content_block_stop + assistant), then emits paired tool_use + tool_result.
        assert_eq!(diff.lines.len(), 4);
        let stop_line: Value = serde_json::from_str(&diff.lines[0]).unwrap();
        assert_eq!(stop_line["event"]["type"], "content_block_stop");
        assert_eq!(stop_line["event"]["index"], 0);

        let final_assistant: Value = serde_json::from_str(&diff.lines[1]).unwrap();
        assert_eq!(final_assistant["type"], "assistant");
        assert_eq!(final_assistant["message"]["id"], msg_id);
        assert_eq!(
            final_assistant["message"]["content"][0]["text"],
            "Hello world"
        );

        let edit_line: Value = serde_json::from_str(&diff.lines[2]).unwrap();
        assert_eq!(edit_line["message"]["content"][0]["type"], "tool_use");
        assert_eq!(edit_line["message"]["content"][0]["id"], "fc-1");
        assert_eq!(edit_line["message"]["content"][0]["name"], "Edit");
        assert_eq!(
            edit_line["message"]["content"][0]["input"]["file_path"],
            "src/auth.rs"
        );

        let result_line: Value = serde_json::from_str(&diff.lines[3]).unwrap();
        assert_eq!(result_line["type"], "user");
        assert_eq!(result_line["message"]["content"][0]["type"], "tool_result");
        assert_eq!(result_line["message"]["content"][0]["tool_use_id"], "fc-1");
        assert_eq!(result_line["message"]["content"][0]["is_error"], false);
        assert_eq!(
            result_line["tool_use_result"]["structuredPatch"],
            json!([{
                "oldStart": 1,
                "oldLines": 1,
                "newStart": 1,
                "newLines": 1,
                "lines": ["-old", "+new"]
            }])
        );

        let completed = translate_codex_notification_with(
            &mut tracker,
            &CodexNotification {
                method: "turn/completed".into(),
                params: json!({ "status": "completed", "totalCostUsd": 0.125 }),
            },
        );
        assert_eq!(completed.cost_usd, Some(0.125));
        let prep_done = wire::prepare(completed.lines[0].clone());
        assert_eq!(prep_done.signal, Signal::TurnEnded);
        assert_eq!(prep_done.value.unwrap()["total_cost_usd"], 0.125);
    }

    #[test]
    fn codex_stream_tracker_handles_thinking_to_text_and_turn_completion_flush() {
        let mut tracker = StreamTracker::new("codex");
        let mut all_lines = Vec::new();
        all_lines.extend(
            translate_codex_notification_with(
                &mut tracker,
                &CodexNotification {
                    method: "item/reasoning/summaryTextDelta".into(),
                    params: json!({ "delta": "Checking files..." }),
                },
            )
            .lines,
        );
        all_lines.extend(
            translate_codex_notification_with(
                &mut tracker,
                &CodexNotification {
                    method: "item/agentMessage/delta".into(),
                    params: json!({ "delta": "Done." }),
                },
            )
            .lines,
        );
        all_lines.extend(
            translate_codex_notification_with(
                &mut tracker,
                &CodexNotification {
                    method: "turn/completed".into(),
                    params: json!({ "status": "completed" }),
                },
            )
            .lines,
        );

        let parsed: Vec<Value> = all_lines
            .iter()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        // message_start, block 0 start (thinking), block 0 delta, block 0 stop,
        // block 1 start (text), block 1 delta, block 1 stop, final assistant, result.
        assert_eq!(parsed.len(), 9);
        assert_eq!(parsed[0]["event"]["type"], "message_start");
        assert_eq!(parsed[1]["event"]["type"], "content_block_start");
        assert_eq!(parsed[1]["event"]["index"], 0);
        assert_eq!(parsed[1]["event"]["content_block"]["type"], "thinking");
        assert_eq!(parsed[2]["event"]["index"], 0);
        assert_eq!(parsed[2]["event"]["delta"]["type"], "thinking_delta");
        assert_eq!(parsed[3]["event"]["type"], "content_block_stop");
        assert_eq!(parsed[3]["event"]["index"], 0);
        assert_eq!(parsed[4]["event"]["type"], "content_block_start");
        assert_eq!(parsed[4]["event"]["index"], 1);
        assert_eq!(parsed[4]["event"]["content_block"]["type"], "text");
        assert_eq!(parsed[5]["event"]["index"], 1);
        assert_eq!(parsed[5]["event"]["delta"]["type"], "text_delta");
        assert_eq!(parsed[6]["event"]["type"], "content_block_stop");
        assert_eq!(parsed[6]["event"]["index"], 1);
        assert_eq!(parsed[7]["type"], "assistant");
        assert_eq!(
            parsed[7]["message"]["id"],
            parsed[0]["event"]["message"]["id"]
        );
        assert_eq!(parsed[7]["message"]["content"][0]["type"], "thinking");
        assert_eq!(
            parsed[7]["message"]["content"][0]["thinking"],
            "Checking files..."
        );
        assert_eq!(parsed[7]["message"]["content"][1]["type"], "text");
        assert_eq!(parsed[7]["message"]["content"][1]["text"], "Done.");
        assert_eq!(parsed[8]["type"], "result");
    }

    #[test]
    fn acp_stream_tracker_emits_indexed_deltas_and_final_assistant_before_result() {
        let mut tracker = StreamTracker::new("acp");
        let mut all_lines = Vec::new();
        all_lines.extend(
            translate_acp_event_with(
                &mut tracker,
                &AcpEvent::SessionUpdate(SessionUpdateNotification {
                    session_id: "acp-sess-1".into(),
                    update: SessionUpdate::AgentThoughtChunk {
                        content: ContentBlock::text("Planning "),
                    },
                }),
            )
            .lines,
        );
        all_lines.extend(
            translate_acp_event_with(
                &mut tracker,
                &AcpEvent::SessionUpdate(SessionUpdateNotification {
                    session_id: "acp-sess-1".into(),
                    update: SessionUpdate::AgentMessageChunk {
                        content: ContentBlock::text("Here is "),
                    },
                }),
            )
            .lines,
        );
        all_lines.extend(
            translate_acp_event_with(
                &mut tracker,
                &AcpEvent::SessionUpdate(SessionUpdateNotification {
                    session_id: "acp-sess-1".into(),
                    update: SessionUpdate::AgentMessageChunk {
                        content: ContentBlock::text("the fix."),
                    },
                }),
            )
            .lines,
        );
        tracker.end_turn(&mut all_lines);

        let parsed: Vec<Value> = all_lines
            .iter()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(parsed.len(), 9);
        assert_eq!(parsed[0]["event"]["type"], "message_start");
        assert_eq!(parsed[1]["event"]["index"], 0);
        assert_eq!(parsed[1]["event"]["content_block"]["type"], "thinking");
        assert_eq!(parsed[2]["event"]["index"], 0);
        assert_eq!(parsed[3]["event"]["type"], "content_block_stop");
        assert_eq!(parsed[3]["event"]["index"], 0);
        assert_eq!(parsed[4]["event"]["index"], 1);
        assert_eq!(parsed[4]["event"]["content_block"]["type"], "text");
        assert_eq!(parsed[5]["event"]["index"], 1);
        assert_eq!(parsed[5]["event"]["delta"]["text"], "Here is ");
        assert_eq!(parsed[6]["event"]["index"], 1);
        assert_eq!(parsed[6]["event"]["delta"]["text"], "the fix.");
        assert_eq!(parsed[7]["event"]["type"], "content_block_stop");
        assert_eq!(parsed[7]["event"]["index"], 1);
        assert_eq!(parsed[8]["type"], "assistant");
        assert_eq!(
            parsed[8]["message"]["id"],
            parsed[0]["event"]["message"]["id"]
        );
        assert_eq!(parsed[8]["message"]["content"][0]["thinking"], "Planning ");
        assert_eq!(
            parsed[8]["message"]["content"][1]["text"],
            "Here is the fix."
        );
    }

    #[test]
    fn parses_multi_file_codex_unified_diff_into_paired_structured_patches() {
        let diff = concat!(
            "diff --git a/src/a.rs b/src/a.rs\n",
            "--- a/src/a.rs\n",
            "+++ b/src/a.rs\n",
            "@@ -1,2 +1,3 @@\n",
            " fn a() {}\n",
            "-let x = 1;\n",
            "+let x = 2;\n",
            "+let y = 3;\n",
            "diff --git a/src/b.rs b/src/b.rs\n",
            "--- /dev/null\n",
            "+++ b/src/b.rs\n",
            "@@ -0,0 +1,2 @@\n",
            "+pub fn b() {}\n",
            "+// ok\n"
        );
        let out = translate_codex_notification(&CodexNotification {
            method: "turn/diff/updated".into(),
            params: json!({ "diff": diff }),
        });
        assert_eq!(out.touched_paths, vec!["src/a.rs", "src/b.rs"]);
        assert_eq!(out.lines.len(), 4);

        let edit_a: Value = serde_json::from_str(&out.lines[0]).unwrap();
        let res_a: Value = serde_json::from_str(&out.lines[1]).unwrap();
        assert_eq!(edit_a["message"]["content"][0]["name"], "Edit");
        assert_eq!(
            edit_a["message"]["content"][0]["input"]["file_path"],
            "src/a.rs"
        );
        assert_eq!(
            edit_a["message"]["content"][0]["id"],
            res_a["message"]["content"][0]["tool_use_id"]
        );
        assert_eq!(
            res_a["tool_use_result"]["structuredPatch"][0]["oldLines"],
            2
        );
        assert_eq!(
            res_a["tool_use_result"]["structuredPatch"][0]["newLines"],
            3
        );

        let edit_b: Value = serde_json::from_str(&out.lines[2]).unwrap();
        let res_b: Value = serde_json::from_str(&out.lines[3]).unwrap();
        assert_eq!(
            edit_b["message"]["content"][0]["input"]["file_path"],
            "src/b.rs"
        );
        assert_eq!(
            edit_b["message"]["content"][0]["id"],
            res_b["message"]["content"][0]["tool_use_id"]
        );
        assert_eq!(
            res_b["tool_use_result"]["structuredPatch"][0]["lines"],
            json!(["+pub fn b() {}", "+// ok"])
        );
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
}
