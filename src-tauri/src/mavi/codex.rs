// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Codex (`codex app-server`) and ACP backend bridges for Mavi.
//!
//! Translates `CodexAppServerClient` structured turns, tool-call approvals,
//! diff updates, and cost/token notifications — as well as `AcpClient`
//! `session/update` and `session/request_permission` events — into Mavi's
//! standard NDJSON timeline and `wire::Pending` approval model.

use crate::acp::protocol::{
    AcpPermissionDecision, AcpPromptCapabilities, ContentBlock, SessionUpdate,
    SessionUpdateNotification, StopReason,
};
use crate::acp::{AcpClient, AcpError, AcpEvent, AcpLaunchConfig, AcpPendingPermission};
use crate::remote::codex_app_server::{
    CodexAppServerClient, CodexApprovalPolicy, CodexApprovalRequest, CodexError, CodexLaunchConfig,
    CodexNotification, CodexSandboxMode, CodexTurnInput, CodexTurnOverrides,
};
use serde_json::{json, Value};
use std::io::Read as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;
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
        // Read-only, as `terminal_command`'s table has it: with a writable
        // sandbox Codex edits files without asking anyone.
        "ask" => Ok((CodexApprovalPolicy::OnRequest, CodexSandboxMode::ReadOnly)),
        "plan" => Ok((CodexApprovalPolicy::Untrusted, CodexSandboxMode::ReadOnly)),
        // `"edit"` matches `workbench::terminal_command::policy` (`--ask-for-approval on-request`)
        // so approval requests pass through Mavi's approval gate and never relax below `"preapproved"`.
        "edit" | "preapproved" | "auto_review" => Ok((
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

/// [`codex_policy_for_mode`] for a thread on an ssh host. Waylode's command gate
/// does not run there, so wherever the sandbox lets Codex write, it asks before
/// each edit and before every command it does not already trust.
pub(crate) fn codex_policy_over_ssh(
    mode: &str,
    acknowledged: bool,
) -> Result<(CodexApprovalPolicy, CodexSandboxMode), String> {
    let (approval, sandbox) = codex_policy_for_mode(mode, acknowledged)?;
    Ok(match sandbox {
        CodexSandboxMode::ReadOnly => (approval, sandbox),
        CodexSandboxMode::WorkspaceWrite | CodexSandboxMode::DangerFullAccess => {
            (CodexApprovalPolicy::Untrusted, sandbox)
        }
    })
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

/// Normalizes Codex and ACP incremental deltas into Claude Code's
/// `stream_event` lifecycle (`message_start`, `content_block_start`, indexed
/// `content_block_delta`, `content_block_stop`, then a final `assistant`
/// message with the same id). The timeline reducer resolves a delta by its
/// block `index` under the current message, so a bare delta is dropped; and
/// deltas are live-only, so only the final message survives a replay.
#[derive(Debug)]
pub struct StreamTracker {
    prefix: &'static str,
    next_message_seq: u64,
    message_id: Option<String>,
    next_block_index: usize,
    active_block: Option<(usize, StreamBlockKind)>,
    active_buffer: String,
    completed_blocks: Vec<(StreamBlockKind, String)>,
    /// The two usage windows Codex last reported: percent used and when each
    /// resets, in Unix seconds.
    usage_windows: [Option<(f64, u64)>; 2],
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
            usage_windows: [None; 2],
        }
    }

    /// Takes in an `account/rateLimits/updated`. A window it leaves out keeps
    /// what was last said of it.
    fn note_usage(&mut self, params: &Value) {
        for (window, name) in self.usage_windows.iter_mut().zip(["primary", "secondary"]) {
            let told = params.pointer(&format!("/rateLimits/{name}"));
            let Some(told) = told.filter(|told| !told.is_null()) else {
                continue;
            };
            let used = told.get("usedPercent").and_then(Value::as_f64);
            let resets = told.get("resetsAt").and_then(Value::as_u64);
            *window = used.zip(resets);
        }
    }

    /// When the limit is over, in Unix seconds: the last of the used-up windows.
    fn limit_resets_at(&self) -> Option<u64> {
        self.usage_windows
            .iter()
            .flatten()
            .filter(|(used, _)| *used >= 100.0)
            .map(|(_, resets)| *resets)
            .max()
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
    /// a `content_block_start` with the next `index` as needed.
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

    /// Closes any open block and emits the final `assistant` message under the
    /// streamed message id, so the live blocks finish in place and the prose
    /// is kept for a replay. Does nothing when no message is being streamed.
    pub fn flush_message(&mut self, out: &mut Vec<String>) {
        self.close_active_block(out);
        let Some(msg_id) = self.message_id.take() else {
            return;
        };
        self.next_block_index = 0;
        let content: Vec<Value> = self
            .completed_blocks
            .drain(..)
            .filter(|(_, text)| !text.is_empty())
            .map(|(kind, text)| match kind {
                StreamBlockKind::Text => json!({ "type": "text", "text": text }),
                StreamBlockKind::Thinking => json!({ "type": "thinking", "thinking": text }),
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

    /// Finishes a completed assistant text message (Codex `item/completed`
    /// `agentMessage`). The complete text replaces what was streamed for it,
    /// so the prose is emitted once, under the streamed message id.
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
}

/// Translates a `CodexNotification` from `codex app-server` into Mavi's
/// timeline event vocabulary. `tracker` carries the message being streamed
/// from one notification to the next.
pub fn translate_codex_notification(
    tracker: &mut StreamTracker,
    notif: &CodexNotification,
) -> TranslatedCodexNotification {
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
                    let paths = extract_file_change_paths(item);
                    for p in &paths {
                        if !out.touched_paths.contains(p) {
                            out.touched_paths.push(p.clone());
                        }
                    }
                    let item_id = item.get("id").and_then(Value::as_str).unwrap_or("edit");
                    if completed {
                        tracker.flush_message(&mut out.lines);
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
                    } else if let Some(changes) = item.get("changes").filter(|c| !c.is_null()) {
                        // A request to make this change names only the item, so
                        // the page needs the change itself. No `file_path`: a
                        // file counts as touched once it is written.
                        tracker.flush_message(&mut out.lines);
                        out.lines.push(
                            json!({
                                "type": "assistant",
                                "message": {
                                    "role": "assistant",
                                    "content": [{
                                        "type": "tool_use",
                                        "id": item_id,
                                        "name": "Edit",
                                        "input": { "files": paths, "changes": changes }
                                    }]
                                }
                            })
                            .to_string(),
                        );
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
        "account/rateLimits/updated" => tracker.note_usage(params),
        "turn/completed" => {
            // Whatever is still streaming ends with the turn.
            tracker.flush_message(&mut out.lines);
            let status = params
                .get("status")
                .or_else(|| params.pointer("/turn/status"))
                .and_then(Value::as_str)
                .unwrap_or("completed");
            let is_error = matches!(status, "failed" | "interrupted" | "cancelled");
            let subtype = if is_error { status } else { "success" };
            let limited = status == "failed"
                && params
                    .pointer("/turn/error/codexErrorInfo")
                    .and_then(Value::as_str)
                    == Some("usageLimitExceeded");
            if let Some(resets_at) = tracker.limit_resets_at().filter(|_| limited) {
                out.lines.push(super::wire::synthetic(
                    "mavi_usage_limit",
                    json!({ "resets_at": resets_at }),
                ));
            }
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

/// The fields of a Codex approval that the page's copy carries, and those that
/// name the request or only offer other answers to it.
const READ_APPROVAL_FIELDS: [&str; 14] = [
    "command",
    "cwd",
    "reason",
    "changes",
    "fileChanges",
    "threadId",
    "turnId",
    "itemId",
    "approvalId",
    "startedAtMs",
    "commandActions",
    "parsedCmd",
    "availableDecisions",
    "proposedExecpolicyAmendment",
];

/// Translates a `CodexApprovalRequest` into Mavi's `control_request` (`can_use_tool`)
/// wire format so `wire::Pending` and the Mavi UI handle it uniformly.
pub fn translate_codex_approval(req: &CodexApprovalRequest) -> String {
    translate_codex_approval_with_warning(req, None)
}

/// The check of the edits a Codex thread asks to make against other agents'
/// claims. A thread that is not checked has none.
#[derive(Debug, Clone)]
pub(crate) struct ClaimCheck {
    /// The thread's own worktree.
    pub repo_root: std::path::PathBuf,
    /// Nobody answers, so an edit that is held, or not checked, is refused.
    pub unattended: bool,
    /// The race or campaign the thread is one of: what the rest of it claims
    /// does not count.
    pub run: Option<crate::engine::agent_bus::run_siblings::RunSiblings>,
}

/// Whether the request asks to change files.
fn asks_to_edit(req: &CodexApprovalRequest) -> bool {
    matches!(
        req.method.as_str(),
        "item/fileChange/requestApproval" | "applyPatchApproval"
    )
}

/// Extracts file paths from a Codex `item/fileChange/requestApproval` or
/// `applyPatchApproval` approval request.
fn extract_approval_file_paths(req: &CodexApprovalRequest) -> Vec<String> {
    let parsed = serde_json::from_str::<Value>(&req.canonical_bytes).unwrap_or(Value::Null);
    let mut paths = extract_file_change_paths(&parsed);
    if let Some(obj) = parsed
        .get("fileChanges")
        .or_else(|| parsed.get("changes"))
        .and_then(Value::as_object)
    {
        for key in obj.keys() {
            if !key.is_empty() && !paths.contains(key) {
                paths.push(key.clone());
            }
        }
    }
    if let Some(arr) = parsed.get("fileChanges").and_then(Value::as_array) {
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
    paths
}

/// Whether an ACP permission request asks to modify files.
fn acp_asks_to_edit(req: &AcpPendingPermission) -> bool {
    matches!(
        req.params.tool_call.kind.as_deref(),
        Some("edit" | "delete" | "move")
    )
}

/// Extracts candidate file paths from an ACP permission request (`locations`
/// and `raw_input`).
fn extract_acp_permission_paths(req: &AcpPendingPermission) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    for loc in &req.params.tool_call.locations {
        if !loc.path.is_empty() && !paths.contains(&loc.path) {
            paths.push(loc.path.clone());
        }
    }
    if let Some(raw) = &req.params.tool_call.raw_input {
        for p in extract_file_change_paths(raw) {
            if !p.is_empty() && !paths.contains(&p) {
                paths.push(p);
            }
        }
        if let Some(obj) = raw.as_object() {
            for key in ["path", "file_path", "filePath", "target_file"] {
                if let Some(p) = obj.get(key).and_then(Value::as_str) {
                    if !p.is_empty() && !paths.contains(&p.to_string()) {
                        paths.push(p.to_string());
                    }
                }
            }
            if let Some(changes) = obj
                .get("fileChanges")
                .or_else(|| obj.get("changes"))
                .and_then(Value::as_object)
            {
                for key in changes.keys() {
                    if !key.is_empty() && !paths.contains(key) {
                        paths.push(key.clone());
                    }
                }
            }
        }
    }
    paths
}

impl ClaimCheck {
    /// What to say about the edit `req` asks for: who else claims one of its
    /// files, or why that could not be told. `None` when nobody does, or when it
    /// asks for something else than an edit.
    pub(crate) fn objection(&self, req: &CodexApprovalRequest) -> Option<String> {
        if !asks_to_edit(req) {
            return None;
        }
        let paths = extract_approval_file_paths(req);
        if paths.is_empty() {
            return Some(
                "This edit was not checked against other agents' work: Codex did not name the files."
                    .to_owned(),
            );
        }
        self.format_holders(self.holders_for_paths(&paths, Some(req.thread_id.as_str())))
    }

    /// What to say about an ACP `session/request_permission` edit request: who
    /// else claims one of its files, or why that could not be told. `None` when
    /// nobody does, or when the request is not an edit/delete/move.
    pub(crate) fn acp_objection(&self, req: &AcpPendingPermission) -> Option<String> {
        if !acp_asks_to_edit(req) {
            return None;
        }
        let paths = extract_acp_permission_paths(req);
        if paths.is_empty() {
            return Some(
                "This edit was not checked against other agents' work: ACP agent did not name the files."
                    .to_owned(),
            );
        }
        self.format_holders(self.holders_for_paths(&paths, Some(req.params.session_id.as_str())))
    }

    /// Checks a list of paths reported by an ACP `session/update` tool call
    /// (for ACP servers that execute edits without sending an interactive
    /// `session/request_permission` prompt).
    pub(crate) fn acp_paths_objection(&self, paths: &[String], session_id: &str) -> Option<String> {
        if paths.is_empty() {
            return None;
        }
        match self.holders_for_paths(paths, Some(session_id)) {
            Ok(Some((path, holders))) => Some(format!(
                "Another agent claims {path}: {}.",
                holders.join(", ")
            )),
            Ok(None) | Err(_) => None,
        }
    }

    fn format_holders(
        &self,
        result: Result<Option<(String, Vec<String>)>, String>,
    ) -> Option<String> {
        match result {
            Ok(None) => None,
            Ok(Some((path, holders))) => Some(format!(
                "Another agent claims {path}: {}.",
                holders.join(", ")
            )),
            Err(why) => Some(format!(
                "This edit was not checked against other agents' work: {why}."
            )),
        }
    }

    /// The first file in `paths` that another agent claims, and who does.
    pub(crate) fn holders_for_paths(
        &self,
        paths: &[String],
        own_session_id: Option<&str>,
    ) -> Result<Option<(String, Vec<String>)>, String> {
        use crate::insights::{claims, same_path};

        let read = claims::read_unified(&self.repo_root, claims::now_ms())?;
        if read.untrusted {
            return Err("the repository is not trusted".to_owned());
        }
        // Windows may spell one of the two with its long-path prefix.
        let plain = |text: &str| text.strip_prefix(r"\\?\").unwrap_or(text).to_owned();
        let root = plain(&self.repo_root.to_string_lossy());
        for path in paths {
            let relative =
                super::worktree::relative_text(&root, &plain(path)).unwrap_or_else(|| path.clone());
            let wanted = claims::normalize_rel(&relative).unwrap_or(relative);
            let mut holders: Vec<String> = Vec::new();
            for claim in &read.rows {
                // The thread's own earlier edits are claims of this worktree.
                let own = same_path(&claim.worktree, &self.repo_root)
                    || own_session_id.is_some_and(|sid| claim.session_id.as_deref() == Some(sid))
                    || self
                        .run
                        .as_ref()
                        .is_some_and(|run| run.holds(&claim.worktree, None));
                if own || claim.path != wanted {
                    continue;
                }
                let holder = match (&claim.run_id, &claim.session_id) {
                    (Some(run), _) => format!("run {run}"),
                    (None, Some(session)) => format!("session {session}"),
                    (None, None) => claim.worktree.clone(),
                };
                if !holders.contains(&holder) {
                    holders.push(holder);
                }
            }
            if !holders.is_empty() {
                return Ok(Some((wanted, holders)));
            }
        }
        // A list with gaps cannot say that nobody claims the files.
        read.degraded().map_or(Ok(None), Err)
    }
}

/// Translates a `CodexApprovalRequest` into Mavi's `control_request` (`can_use_tool`)
/// wire format, optionally attaching a pre-edit collision warning.
pub fn translate_codex_approval_with_warning(
    req: &CodexApprovalRequest,
    collision_warning: Option<&str>,
) -> String {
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
    if let Some(cwd) = parsed_params.get("cwd") {
        input["cwd"] = cwd.clone();
    }
    if let Some(reason) = parsed_params.get("reason") {
        input["reason"] = reason.clone();
    }
    let mut lists = ["changes", "fileChanges"]
        .into_iter()
        .filter_map(|key| Some((key, parsed_params.get(key).filter(|v| !v.is_null())?)));
    if let Some((_, changes)) = lists.next() {
        input["changes"] = changes.clone();
    }
    let second_list = lists.next();
    if let Some(warning) = collision_warning {
        input["collision_warning"] = Value::String(warning.to_owned());
    }
    // Codex can ask for more than the fields above say (another folder to write
    // to, the network). A session rule covers no request with any of that.
    // The names keep that rule; the values are for the person who answers.
    let mut unread: serde_json::Map<String, Value> = parsed_params
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, value)| !value.is_null() && !READ_APPROVAL_FIELDS.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    if let Some((key, value)) = second_list {
        unread.insert(key.to_owned(), value.clone());
    }
    if !unread.is_empty() {
        input["unread"] = json!(unread.keys().collect::<Vec<_>>());
        input["unread_fields"] = Value::Object(unread);
    }

    json!({
        "type": "control_request",
        "request_id": req.item_id,
        "mavi_serial": req.serial,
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
/// into Mavi's NDJSON timeline format. `tracker` carries the message being
/// streamed from one event to the next; ACP sends chunks only, so the final
/// `assistant` message comes from the tracker (a tool call, the end of the
/// prompt or the stream closing flushes it).
pub fn translate_acp_event(tracker: &mut StreamTracker, event: &AcpEvent) -> TranslatedAcpEvent {
    translate_acp_event_with_warning(tracker, event, None)
}

/// Translates an [`AcpEvent`] into Mavi's NDJSON timeline format, optionally
/// attaching a pre-edit collision warning to `PermissionRequest` cards.
pub fn translate_acp_event_with_warning(
    tracker: &mut StreamTracker,
    event: &AcpEvent,
    collision_warning: Option<&str>,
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
            let mut input = json!({
                "title": req.params.tool_call.title,
                "raw_input": req.params.tool_call.raw_input,
                "options": req.params.options,
            });
            // An edit, a deletion and a move all reach the page as `Edit`.
            if let Some(kind) = &req.params.tool_call.kind {
                input["kind"] = json!(kind);
            }
            if !req.params.tool_call.locations.is_empty() {
                input["locations"] = json!(req.params.tool_call.locations);
            }
            if let Some(warning) = collision_warning {
                input["collision_warning"] = Value::String(warning.to_owned());
            }
            out.lines.push(
                json!({
                    "type": "control_request",
                    "request_id": req.request_id,
                    "mavi_serial": req.serial,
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
        // A stray line is checked like any other process output.
        // A permission request comes over the protocol: one only printed has
        // nothing behind it, and would replace the card of one that has.
        AcpEvent::DiagnosticLine(line) => {
            let printed_request = serde_json::from_str::<Value>(line).is_ok_and(|value| {
                matches!(
                    value.get("type").and_then(Value::as_str),
                    Some("control_request" | "control_cancel_request")
                )
            });
            if !printed_request {
                out.lines.extend(super::wire::from_process(line.clone()));
            }
        }
        AcpEvent::Closed => {
            tracker.flush_message(&mut out.lines);
        }
    }
    out
}

/// Control messages sent from synchronous `Session` methods (`send`, `set_mode`,
/// `set_model`, `answer`, `interrupt`, `stop`) to a Codex or ACP async driver task.
pub(crate) enum BackendControl {
    SendTurn {
        text: String,
        attachments: Vec<super::wire::PreparedAttachment>,
        /// Told whether the agent took the turn, when someone waits to know.
        taken: Option<std::sync::mpsc::Sender<Result<(), String>>>,
    },
    /// Appends user input to an in-flight turn (supported by Codex `turn/steer`).
    Steer {
        text: String,
        /// Reports whether the running turn accepted the steered input.
        taken: std::sync::mpsc::Sender<Result<(), String>>,
    },
    SetMode {
        mode: String,
        acknowledged: bool,
        reply: std::sync::mpsc::SyncSender<Result<String, String>>,
    },
    SetModel {
        model: Option<String>,
        reply: std::sync::mpsc::SyncSender<Result<Option<String>, String>>,
    },
    Answer {
        request_id: String,
        /// Which of the client's requests under that id is answered.
        serial: Option<u64>,
        decision: super::wire::Decision,
    },
    Interrupt,
    Stop,
}

/// Answers whoever waits to know whether a turn was taken.
fn tell_taken(
    taken: Option<std::sync::mpsc::Sender<Result<(), String>>>,
    outcome: Result<(), String>,
) {
    if let Some(taken) = taken {
        let _ = taken.send(outcome);
    }
}

/// How long an agent's last output is waited for once it has exited, and its
/// exit once it has closed its output.
const EXIT_DRAIN: Duration = Duration::from_millis(1500);
/// How often a driver looks whether its agent has exited.
const EXIT_POLL: Duration = Duration::from_millis(50);

/// Waits until the agent has exited by itself, and says how. The process is
/// asked, not only its output: a program it started can hold that open.
async fn agent_exit(
    poll: impl Fn() -> Option<std::io::Result<std::process::ExitStatus>>,
) -> (String, bool) {
    loop {
        match poll() {
            Some(Ok(status)) => return (super::session::describe_exit(status), status.success()),
            Some(Err(e)) => return (format!("could not be waited on: {e}"), false),
            None => tokio::time::sleep(EXIT_POLL).await,
        }
    }
}

/// [`agent_exit`] for an agent whose output has closed. One that still runs
/// can do nothing more for the thread; its driver stops it.
async fn exit_after_output(
    poll: impl Fn() -> Option<std::io::Result<std::process::ExitStatus>>,
) -> (String, bool) {
    tokio::time::timeout(EXIT_DRAIN, agent_exit(poll))
        .await
        .unwrap_or_else(|_| ("closed its output while still running".into(), false))
}

/// Passes on what an agent's ssh prints on stderr: the host's own words, such as
/// why it refused the start. The answer comes once all of it was read.
fn relay_stderr(
    stderr: Option<std::process::ChildStderr>,
    msg_tx: &std::sync::mpsc::Sender<super::session::Msg>,
) -> tokio::sync::oneshot::Receiver<()> {
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    if let Some(stderr) = stderr {
        let msg_tx = msg_tx.clone();
        let started = crate::supervisor::spawn_one_of_many("mavi-stderr", "mavi", move || {
            super::session::read_lines(stderr, |line| {
                let _ = msg_tx.send(super::session::Msg::Stderr(line));
            });
            let _ = done_tx.send(());
        });
        if let Err(why) = started {
            log::warn!(target: "mavi", "what the host says cannot be read: {why}");
        }
    }
    done_rx
}

/// Spawns a background driver thread running a `CodexAppServerClient` session
/// and feeding translated Mavi `Msg` events back to `Session::process`.
pub(crate) fn spawn_codex_driver(
    config: CodexLaunchConfig,
    model: Option<String>,
    resume_thread_id: Option<String>,
    claims: Option<ClaimCheck>,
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
            let is_ssh = config.confine_ssh_env;
            let mut active_approval_policy = config.approval_policy;
            // Set by a live mode switch. Until then the thread's own sandbox stands, with
            // the writable folders and network access of the person's Codex configuration.
            let mut switched_sandbox_mode: Option<CodexSandboxMode> = None;
            let mut active_person_reviews = config.person_reviews;
            let mut active_model = model.clone();
            let client = match CodexAppServerClient::spawn(config) {
                Ok(c) => {
                    if let Some(group) = c.pid() {
                        let _ = msg_tx.send(super::session::Msg::Group(group));
                    }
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
            let mut said = relay_stderr(client.take_stderr(), &msg_tx);
            if let Err(err) = client.initialize().await {
                let _ = msg_tx.send(super::session::Msg::Stderr(err.to_string()));
                client.shutdown().await;
                // It goes ahead of the end, which nothing is read after.
                let _ = tokio::time::timeout(EXIT_DRAIN, &mut said).await;
                let _ = msg_tx.send(super::session::Msg::Exit((err.to_string(), false)));
                return;
            }
            let thread_res = match resume_thread_id.as_deref() {
                Some(id) => {
                    client
                        .thread_resume_with_options(id, model.as_deref())
                        .await
                }
                None => client.thread_start_with_options(model.as_deref()).await,
            };
            let thread_id = match thread_res {
                Ok(id) => id,
                Err(err) => {
                    let _ = msg_tx.send(super::session::Msg::Stderr(err.to_string()));
                    client.shutdown().await;
                    let _ = tokio::time::timeout(EXIT_DRAIN, &mut said).await;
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
            let mut notif_task = tokio::spawn(async move {
                let mut stream_tracker = StreamTracker::new("codex");
                while let Some(notif) = notif_client.next_notification().await {
                    let translated = translate_codex_notification(&mut stream_tracker, &notif);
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
                    let objection = match claims.clone() {
                        None => None,
                        Some(check) => {
                            let asked = req.clone();
                            tokio::task::spawn_blocking(move || check.objection(&asked))
                                .await
                                .unwrap_or_else(|_| {
                                    Some("The check against other agents' work failed.".to_owned())
                                })
                        }
                    };
                    if let Some(why) = &objection {
                        let refused = claims.as_ref().is_some_and(|check| check.unattended);
                        let text = if refused {
                            format!("Waylode refused an edit, as nobody is here to answer: {why}")
                        } else {
                            why.clone()
                        };
                        let notice = super::wire::synthetic(
                            "mavi_notice",
                            json!({
                                "code": crate::launch_guard::COLLISION_BLOCKED_CODE,
                                "text": text,
                            }),
                        );
                        if refused {
                            if let Err(err) = appr_client
                                .resolve_approval(
                                    &req.item_id,
                                    req.serial,
                                    ApprovalDecisionKind::Deny,
                                )
                                .await
                            {
                                log::warn!(target: "mavi", "an edit was not refused: {err}");
                            }
                        }
                        if appr_tx.send(super::session::Msg::Line(notice)).is_err() {
                            return;
                        }
                        if refused {
                            continue;
                        }
                    }
                    let line = translate_codex_approval_with_warning(&req, objection.as_deref());
                    if appr_tx.send(super::session::Msg::Line(line)).is_err() {
                        return;
                    }
                }
            });

            let exit = loop {
                let cmd = tokio::select! {
                    cmd = ctrl_rx.recv() => cmd,
                    exit = agent_exit(|| client.poll_exit()) => {
                        // What it said last still goes ahead of its end.
                        let _ = tokio::time::timeout(EXIT_DRAIN, &mut notif_task).await;
                        break exit;
                    }
                    _ = &mut notif_task => {
                        break exit_after_output(|| client.poll_exit()).await;
                    }
                };
                let Some(cmd) = cmd else {
                    break ("ended".to_owned(), false);
                };
                match cmd {
                    BackendControl::SendTurn {
                        text,
                        attachments,
                        taken,
                    } => {
                        let inputs = build_codex_turn_inputs(text, &attachments);
                        let overrides = CodexTurnOverrides {
                            model: active_model.clone(),
                            approval_policy: Some(active_approval_policy),
                            sandbox_mode: switched_sandbox_mode,
                            person_reviews: Some(active_person_reviews),
                        };
                        match client
                            .turn_start_with_inputs(&thread_id, &inputs, Some(&overrides), None)
                            .await
                        {
                            Ok(tid) => {
                                *active_turn_id.lock().unwrap_or_else(|p| p.into_inner()) =
                                    Some(tid);
                                tell_taken(taken, Ok(()));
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
                                // Without an answer in time the turn may have
                                // begun all the same.
                                let outcome = match err {
                                    CodexError::RpcTimeout(_) => Ok(()),
                                    refused => Err(refused.to_string()),
                                };
                                tell_taken(taken, outcome);
                            }
                        }
                    }
                    BackendControl::Steer { text, taken } => {
                        let turn_id = active_turn_id
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .clone()
                            .unwrap_or_default();
                        if turn_id.is_empty() {
                            let _ = taken.send(Err("No active turn to steer.".into()));
                        } else {
                            let outcome = client
                                .turn_steer(&thread_id, &turn_id, &text)
                                .await
                                .map(drop)
                                .map_err(|err| err.to_string());
                            let _ = taken.send(outcome);
                        }
                    }
                    BackendControl::SetMode {
                        mode,
                        acknowledged,
                        reply,
                    } => {
                        let policy = if is_ssh {
                            codex_policy_over_ssh(&mode, acknowledged)
                        } else {
                            codex_policy_for_mode(&mode, acknowledged)
                        };
                        match policy {
                            Ok((approval, sandbox)) => {
                                active_approval_policy = approval;
                                switched_sandbox_mode = Some(sandbox);
                                active_person_reviews = !is_ssh && mode != "auto_review";
                                let _ = reply.send(Ok(mode));
                            }
                            Err(err) => {
                                let _ = reply.send(Err(err));
                            }
                        }
                    }
                    BackendControl::SetModel { model, reply } => {
                        active_model = model.clone();
                        let _ = reply.send(Ok(model));
                    }
                    BackendControl::Answer {
                        request_id,
                        serial,
                        decision,
                    } => {
                        // The client numbers from 1, so none resolves nothing.
                        if let Err(err) = client
                            .resolve_approval(
                                &request_id,
                                serial.unwrap_or_default(),
                                codex_decision_from_mavi(decision),
                            )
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
                    BackendControl::Stop => break ("stopped".to_owned(), true),
                }
            };

            notif_task.abort();
            appr_task.abort();
            client.shutdown().await;
            let _ = tokio::time::timeout(EXIT_DRAIN, &mut said).await;
            let _ = msg_tx.send(super::session::Msg::Exit(exit));
        });
    })
    .map_err(|e| e.to_string())?;
    ready_rx
        .recv()
        .map_err(|_| "Codex driver exited before reporting startup status.".to_string())?
}

/// Passes on what an ACP agent that did not start printed on stderr, such as why
/// its host refused it. Its queue stays open after the end, so this always takes
/// [`EXIT_DRAIN`].
async fn relay_failed_start(
    client: &AcpClient,
    msg_tx: &std::sync::mpsc::Sender<super::session::Msg>,
) {
    let _ = tokio::time::timeout(EXIT_DRAIN, async {
        while let Some(event) = client.next_event().await {
            if let AcpEvent::StderrLine(line) = event {
                let _ = msg_tx.send(super::session::Msg::Stderr(line));
            }
        }
    })
    .await;
}

/// Spawns a background driver thread running an [`AcpClient`] session and
/// feeding translated Mavi `Msg` events back to `Session::process`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_acp_driver(
    config: AcpLaunchConfig,
    cwd: String,
    model: Option<String>,
    resume_session_id: Option<String>,
    guidance: Option<String>,
    claims: Option<ClaimCheck>,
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
            // ACP has no field for it, so it goes ahead of the first message on new sessions.
            let mut guidance = guidance;
            let client = match AcpClient::spawn(config, None) {
                Ok(c) => {
                    if let Some(group) = c.pid() {
                        let _ = msg_tx.send(super::session::Msg::Group(group));
                    }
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
            let init = match client.initialize().await {
                Ok(res) => res,
                Err(err) => {
                    let _ = msg_tx.send(super::session::Msg::Stderr(err.to_string()));
                    client.shutdown().await;
                    relay_failed_start(&client, &msg_tx).await;
                    relay_failed_start(&client, &msg_tx).await;
                    let _ = msg_tx.send(super::session::Msg::Exit((err.to_string(), false)));
                    return;
                }
            };
            let agent_caps = init.parsed_capabilities();
            let (session_id, raw_modes, raw_models, raw_config_options) =
                if let Some(resume_id) = resume_session_id.as_deref() {
                    if !agent_caps.load_session {
                        let msg = "This ACP agent does not advertise loadSession and cannot resume conversations.".to_owned();
                        let _ = msg_tx.send(super::session::Msg::Stderr(msg.clone()));
                        client.shutdown().await;
                        relay_failed_start(&client, &msg_tx).await;
                        let _ = msg_tx.send(super::session::Msg::Exit((msg, false)));
                        return;
                    }
                    match client.load_session(resume_id, cwd.clone(), Vec::new()).await {
                        Ok(loaded) => {
                            guidance = None;
                            (
                                resume_id.to_owned(),
                                loaded.modes,
                                loaded.models,
                                loaded.config_options,
                            )
                        }
                        Err(err) => {
                            let _ = msg_tx.send(super::session::Msg::Stderr(err.to_string()));
                            client.shutdown().await;
                            relay_failed_start(&client, &msg_tx).await;
                            let _ = msg_tx.send(super::session::Msg::Exit((err.to_string(), false)));
                            return;
                        }
                    }
                } else {
                    match client.new_session(cwd.clone(), Vec::new()).await {
                        Ok(s) => (s.session_id, s.modes, s.models, s.config_options),
                        Err(err) => {
                            let _ = msg_tx.send(super::session::Msg::Stderr(err.to_string()));
                            client.shutdown().await;
                            relay_failed_start(&client, &msg_tx).await;
                            let _ = msg_tx.send(super::session::Msg::Exit((err.to_string(), false)));
                            return;
                        }
                    }
                };

            let (available_modes, _current_mode) = extract_acp_modes(raw_modes.as_ref());
            let (available_models, current_model, model_config_id) =
                extract_acp_models(raw_models.as_ref(), raw_config_options.as_ref());
            let effective_model = model.clone().or(current_model);
            // The modes a person can pick are Waylode's, so only those the agent
            // has under the same name can be switched to.
            let shared_modes: Vec<String> = available_modes
                .iter()
                .filter(|mode| crate::delegation::MODES.contains(&mode.as_str()))
                .cloned()
                .collect();
            let mavi_caps = super::session::MaviCapabilities {
                attachments: true,
                image_attachments: agent_caps.prompt_capabilities.image,
                live_mode: !shared_modes.is_empty(),
                live_model: raw_models.is_some() || model_config_id.is_some(),
                resume: agent_caps.load_session,
                available_models,
                available_modes,
            };
            let _ = msg_tx.send(super::session::Msg::Capabilities(mavi_caps));
            let _ = msg_tx.send(super::session::Msg::Line(
                json!({
                    "type": "system",
                    "subtype": "init",
                    "session_id": session_id,
                    "backend": "acp",
                    "model": effective_model,
                })
                .to_string(),
            ));

            // Shared with the prompt task below, which ends the message when
            // the prompt returns.
            let stream_tracker = Arc::new(Mutex::new(StreamTracker::new("acp")));
            let ev_client = Arc::clone(&client);
            let ev_tx = msg_tx.clone();
            let ev_tracker = Arc::clone(&stream_tracker);
            let ev_session_id = session_id.clone();
            let mut ev_task = tokio::spawn(async move {
                let mut warned_tool_calls = std::collections::HashSet::<String>::new();
                while let Some(ev) = ev_client.next_event().await {
                    let is_closed = matches!(ev, AcpEvent::Closed);
                    if let AcpEvent::PermissionRequest(ref req) = ev {
                        let objection = match claims.clone() {
                            None => None,
                            Some(check) => {
                                let asked = req.clone();
                                tokio::task::spawn_blocking(move || check.acp_objection(&asked))
                                    .await
                                    .unwrap_or_else(|_| {
                                        Some(
                                            "The check against other agents' work failed."
                                                .to_owned(),
                                        )
                                    })
                            }
                        };
                        if let Some(why) = &objection {
                            if !req.params.tool_call.tool_call_id.is_empty() {
                                warned_tool_calls.insert(req.params.tool_call.tool_call_id.clone());
                            }
                            let refused = claims.as_ref().is_some_and(|check| check.unattended);
                            let text = if refused {
                                format!(
                                    "Waylode refused an ACP edit, as nobody is here to answer: {why}"
                                )
                            } else {
                                why.clone()
                            };
                            let notice = super::wire::synthetic(
                                "mavi_notice",
                                json!({
                                    "code": crate::launch_guard::COLLISION_BLOCKED_CODE,
                                    "text": text,
                                }),
                            );
                            if refused {
                                if let Err(err) = ev_client
                                    .resolve_permission(
                                        &req.request_id,
                                        req.serial,
                                        AcpPermissionDecision::Deny,
                                    )
                                    .await
                                {
                                    log::warn!(
                                        target: "mavi",
                                        "an ACP edit was not refused: {err}"
                                    );
                                }
                            }
                            if ev_tx.send(super::session::Msg::Line(notice)).is_err() {
                                return;
                            }
                            if refused {
                                continue;
                            }
                        }
                        let translated = {
                            let mut tracker =
                                ev_tracker.lock().unwrap_or_else(|p| p.into_inner());
                            translate_acp_event_with_warning(&mut tracker, &ev, objection.as_deref())
                        };
                        for line in translated.lines {
                            if ev_tx.send(super::session::Msg::Line(line)).is_err() {
                                return;
                            }
                        }
                        continue;
                    }
                    let translated = {
                        let mut tracker = ev_tracker.lock().unwrap_or_else(|p| p.into_inner());
                        translate_acp_event(&mut tracker, &ev)
                    };
                    // If the ACP server emits an edit/delete/move ToolCall without
                    // an interactive PermissionRequest, surface a tab overlap notice.
                    if let Some(check) = claims.clone() {
                        if !translated.touched_paths.is_empty() {
                            let call_id = match &ev {
                                AcpEvent::SessionUpdate(SessionUpdateNotification {
                                    update:
                                        SessionUpdate::ToolCall {
                                            tool_call_id,
                                            kind,
                                            ..
                                        }
                                        | SessionUpdate::ToolCallUpdate {
                                            tool_call_id,
                                            kind,
                                            ..
                                        },
                                    ..
                                }) if matches!(
                                    kind.as_deref(),
                                    Some("edit" | "delete" | "move") | None
                                ) =>
                                {
                                    Some(tool_call_id.clone())
                                }
                                _ => None,
                            };
                            if let Some(call_id) = call_id {
                                if warned_tool_calls.insert(call_id) {
                                    let paths = translated.touched_paths.clone();
                                    let sid = ev_session_id.clone();
                                    let overlap = tokio::task::spawn_blocking(move || {
                                        check.acp_paths_objection(&paths, &sid)
                                    })
                                    .await
                                    .ok()
                                    .flatten();
                                    if let Some(why) = overlap {
                                        let notice = super::wire::synthetic(
                                            "mavi_notice",
                                            json!({
                                                "code": crate::launch_guard::COLLISION_BLOCKED_CODE,
                                                "text": why,
                                            }),
                                        );
                                        if ev_tx.send(super::session::Msg::Line(notice)).is_err() {
                                            return;
                                        }
                                    }
                                }
                            }
                        }
                    }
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

            let exit = loop {
                let cmd = tokio::select! {
                    cmd = ctrl_rx.recv() => cmd,
                    exit = agent_exit(|| client.poll_exit()) => {
                        // What it said last still goes ahead of its end.
                        let _ = tokio::time::timeout(EXIT_DRAIN, &mut ev_task).await;
                        break exit;
                    }
                    _ = &mut ev_task => {
                        break exit_after_output(|| client.poll_exit()).await;
                    }
                };
                let Some(cmd) = cmd else {
                    break ("ended".to_owned(), false);
                };
                match cmd {
                    BackendControl::SendTurn {
                        text,
                        attachments,
                        taken,
                    } => {
                        let prompt = match build_acp_prompt_blocks(
                            guidance.take(),
                            text,
                            &attachments,
                            &agent_caps.prompt_capabilities,
                        ) {
                            Ok(blocks) => blocks,
                            Err(why) => {
                                let _ = msg_tx.send(super::session::Msg::Stderr(why.clone()));
                                let _ = msg_tx.send(super::session::Msg::Line(
                                    json!({
                                        "type": "result",
                                        "subtype": "failed",
                                        "is_error": true,
                                        "backend": "acp",
                                    })
                                    .to_string(),
                                ));
                                tell_taken(taken, Err(why));
                                continue;
                            }
                        };
                        // Its answer comes only when the turn is over.
                        tell_taken(taken, Ok(()));
                        let c = Arc::clone(&client);
                        let sid = session_id.clone();
                        let tx = msg_tx.clone();
                        let turn_tracker = Arc::clone(&stream_tracker);
                        tokio::spawn(async move {
                            let answer = c.prompt(sid, prompt).await;
                            // The turn is over once its last text is in the
                            // thread, not when the answer overtakes it.
                            let _ = tokio::time::timeout(EXIT_DRAIN, async {
                                while c.events_waiting() > 0 {
                                    tokio::time::sleep(Duration::from_millis(1)).await;
                                }
                            })
                            .await;
                            let line = match answer {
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
                            // The final message goes ahead of the `result`
                            // that ends its turn.
                            let mut flushed = Vec::new();
                            turn_tracker
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .flush_message(&mut flushed);
                            for flushed_line in flushed {
                                let _ = tx.send(super::session::Msg::Line(flushed_line));
                            }
                            let _ = tx.send(super::session::Msg::Line(line));
                        });
                    }
                    BackendControl::Steer { taken, .. } => {
                        let _ = taken.send(Err(
                            "ACP agents accept input only between turns.".into(),
                        ));
                    }
                    BackendControl::SetMode {
                        mode,
                        acknowledged: _,
                        reply,
                    } if !shared_modes.contains(&mode) => {
                        let _ = reply.send(Err(format!(
                            "This ACP agent does not offer the permission mode {mode}."
                        )));
                    }
                    BackendControl::SetMode {
                        mode,
                        acknowledged: _,
                        reply,
                    } => match client.set_mode(&session_id, &mode).await {
                        Ok(_) => {
                            let _ = reply.send(Ok(mode));
                        }
                        Err(err) => {
                            let _ = reply.send(Err(err.to_string()));
                        }
                    },
                    BackendControl::SetModel { model, reply } => {
                        let Some(model_id) = model
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                        else {
                            let _ = reply.send(Err(
                                "This ACP agent requires selecting a specific model.".into(),
                            ));
                            continue;
                        };
                        let outcome = if let Some(cfg_id) = model_config_id.as_deref() {
                            client
                                .set_config_option(&session_id, cfg_id, &model_id)
                                .await
                        } else {
                            match client.set_model(&session_id, &model_id).await {
                                Ok(v) => Ok(v),
                                Err(AcpError::RpcError { code: -32601, .. }) => {
                                    client
                                        .set_config_option(&session_id, "model", &model_id)
                                        .await
                                }
                                Err(err) => Err(err),
                            }
                        };
                        match outcome {
                            Ok(_) => {
                                let _ = reply.send(Ok(Some(model_id)));
                            }
                            Err(err) => {
                                let _ = reply.send(Err(err.to_string()));
                            }
                        }
                    }
                    BackendControl::Answer {
                        request_id,
                        serial,
                        decision,
                    } => {
                        // The client numbers from 1, so none resolves nothing.
                        let serial = serial.unwrap_or_default();
                        let acp_dec = match decision {
                            super::wire::Decision::Allow => {
                                let allow_opt = client
                                    .open_permissions()
                                    .into_iter()
                                    .find(|p| p.request_id == request_id && p.serial == serial)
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
                        if let Err(err) = client.resolve_permission(&request_id, serial, acp_dec).await {
                            let _ = msg_tx.send(super::session::Msg::Stderr(err.to_string()));
                        }
                    }
                    BackendControl::Interrupt => {
                        let _ = client.cancel(&session_id).await;
                    }
                    BackendControl::Stop => break ("stopped".to_owned(), true),
                }
            };

            ev_task.abort();
            client.shutdown().await;
            let _ = msg_tx.send(super::session::Msg::Exit(exit));
        });
    })
    .map_err(|e| e.to_string())?;
    ready_rx
        .recv()
        .map_err(|_| "ACP driver exited before reporting startup status.".to_string())?
}

/// Builds Codex `turn/start` structured `input` items from normalized text and
/// validated attachments (`localImage` for local image files, inline base64
/// `image` data URLs for pasted or SSH images).
fn build_codex_turn_inputs(
    text: String,
    attachments: &[super::wire::PreparedAttachment],
) -> Vec<CodexTurnInput> {
    let mut inputs = Vec::with_capacity(1 + attachments.len());
    inputs.push(CodexTurnInput::Text { text });
    for att in attachments {
        if let super::wire::PreparedAttachment::Image {
            mime_type,
            data_base64,
            local_path,
            ..
        } = att
        {
            if let Some(path) = local_path {
                inputs.push(CodexTurnInput::LocalImage { path: path.clone() });
            } else {
                inputs.push(CodexTurnInput::ImageUrl {
                    url: format!("data:{mime_type};base64,{data_base64}"),
                });
            }
        }
    }
    inputs
}

/// Converts a filesystem path into a `file://` URI for ACP blocks.
fn path_to_file_uri(path: &str) -> String {
    if path.starts_with("file://") {
        return path.to_owned();
    }
    let normalized = path.replace('\\', "/");
    if normalized.starts_with('/') {
        format!("file://{normalized}")
    } else {
        format!("file:///{normalized}")
    }
}

/// Builds ACP `session/prompt` `ContentBlock` items gated by `promptCapabilities`.
///
/// Images are sent as `ContentBlock::Image` only when `prompt_caps.image` is true.
/// When `prompt_caps.image` is false, file-backed images degrade to the text path
/// reference already in `text`, while pasted-only images return a clear error.
/// Local text files up to `MAX_TEXT_BYTES` are embedded as `ContentBlock::Resource`
/// when `prompt_caps.embedded_context` is true.
fn build_acp_prompt_blocks(
    guidance: Option<String>,
    text: String,
    attachments: &[super::wire::PreparedAttachment],
    prompt_caps: &AcpPromptCapabilities,
) -> Result<Vec<ContentBlock>, String> {
    let mut blocks = Vec::with_capacity(2 + attachments.len());
    if let Some(g) = guidance {
        blocks.push(ContentBlock::text(g));
    }
    blocks.push(ContentBlock::text(text));
    for att in attachments {
        match att {
            super::wire::PreparedAttachment::Image {
                name,
                mime_type,
                data_base64,
                local_path,
            } => {
                if prompt_caps.image {
                    blocks.push(ContentBlock::Image {
                        data: Some(data_base64.clone()),
                        mime_type: Some(mime_type.clone()),
                        uri: local_path.as_deref().map(path_to_file_uri),
                    });
                } else if local_path.is_none() {
                    return Err(format!(
                        "This ACP agent does not advertise image attachment support ({name})."
                    ));
                }
            }
            super::wire::PreparedAttachment::File {
                path: Some(path),
                is_local: true,
                is_directory: false,
                mime_type,
                ..
            } if prompt_caps.embedded_context => {
                if let Ok(file) = std::fs::File::open(path) {
                    let max_bytes = 256 * 1024;
                    let mut buf = Vec::new();
                    if file
                        .take(max_bytes as u64 + 1)
                        .read_to_end(&mut buf)
                        .is_ok()
                        && buf.len() <= max_bytes
                    {
                        if let Ok(content) = String::from_utf8(buf) {
                            blocks.push(ContentBlock::Resource {
                                resource: json!({
                                    "uri": path_to_file_uri(path),
                                    "mimeType": mime_type.as_deref().unwrap_or("text/plain"),
                                    "text": content,
                                }),
                            });
                        }
                    }
                }
            }
            super::wire::PreparedAttachment::File { .. } => {}
        }
    }
    Ok(blocks)
}

/// Extracts available mode IDs and current mode ID from ACP `modes` payload.
fn extract_acp_modes(modes: Option<&Value>) -> (Vec<String>, Option<String>) {
    let Some(modes) = modes else {
        return (Vec::new(), None);
    };
    let current = modes
        .get("currentModeId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let mut available = Vec::new();
    let list = modes
        .get("availableModes")
        .and_then(Value::as_array)
        .or_else(|| modes.as_array());
    if let Some(items) = list {
        for item in items {
            if let Some(id) = item
                .as_str()
                .or_else(|| item.get("id").and_then(Value::as_str))
                .or_else(|| item.get("modeId").and_then(Value::as_str))
            {
                if !id.is_empty() && !available.iter().any(|existing| existing == id) {
                    available.push(id.to_owned());
                }
            }
        }
    }
    (available, current)
}

/// Extracts available model IDs, current model ID, and optional `configOptions`
/// ID (for `session/set_config_option`) from ACP `models` and `configOptions`.
fn extract_acp_models(
    models: Option<&Value>,
    config_options: Option<&Value>,
) -> (Vec<String>, Option<String>, Option<String>) {
    let mut available = Vec::new();
    let mut current = None;
    let mut model_config_id = None;

    if let Some(models) = models {
        current = models
            .get("currentModelId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let list = models
            .get("availableModels")
            .and_then(Value::as_array)
            .or_else(|| models.as_array());
        if let Some(items) = list {
            for item in items {
                if let Some(id) = item
                    .as_str()
                    .or_else(|| item.get("modelId").and_then(Value::as_str))
                    .or_else(|| item.get("id").and_then(Value::as_str))
                {
                    if !id.is_empty() && !available.iter().any(|existing| existing == id) {
                        available.push(id.to_owned());
                    }
                }
            }
        }
    }

    if let Some(options) = config_options.and_then(Value::as_array) {
        for opt in options {
            let is_model = opt
                .get("category")
                .and_then(Value::as_str)
                .is_some_and(|c| c == "model")
                || opt
                    .get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| id == "model");
            if !is_model {
                continue;
            }
            if let Some(cfg_id) = opt.get("id").and_then(Value::as_str) {
                model_config_id = Some(cfg_id.to_owned());
            }
            if current.is_none() {
                current = opt
                    .get("currentValue")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            if let Some(choices) = opt.get("options").and_then(Value::as_array) {
                for choice in choices {
                    if let Some(val) = choice
                        .as_str()
                        .or_else(|| choice.get("value").and_then(Value::as_str))
                        .or_else(|| choice.get("id").and_then(Value::as_str))
                    {
                        if !val.is_empty() && !available.iter().any(|existing| existing == val) {
                            available.push(val.to_owned());
                        }
                    }
                }
            }
        }
    }

    (available, current, model_config_id)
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

    /// `delegation` compares Codex modes without this module's table.
    #[test]
    fn delegation_takes_a_codex_mode_to_write_where_its_sandbox_does() {
        use crate::delegation::{allows_more, DelegateBackend, MODES};
        for mode in MODES.into_iter().filter(|mode| *mode != "bypass") {
            let (_, sandbox) = codex_policy_for_mode(mode, false).unwrap();
            assert_eq!(
                allows_more(DelegateBackend::Codex, mode, "ask"),
                sandbox != CodexSandboxMode::ReadOnly,
                "{mode}"
            );
        }
    }

    /// Delegation must never silently relax Codex's approval policy or sandbox
    /// when `allows_more` treats a child mode as within a parent mode.
    #[test]
    fn delegation_never_relaxes_codex_approval_policy_or_sandbox() {
        use crate::delegation::{allows_more, DelegateBackend, MODES};
        let non_bypass: Vec<&str> = MODES.into_iter().filter(|mode| *mode != "bypass").collect();
        for &parent in &non_bypass {
            let (parent_policy, parent_sandbox) = codex_policy_for_mode(parent, false).unwrap();
            for &child in &non_bypass {
                if allows_more(DelegateBackend::Codex, child, parent) {
                    continue;
                }
                let (child_policy, child_sandbox) = codex_policy_for_mode(child, false).unwrap();
                assert!(
                    !child_sandbox.is_relaxation_from(parent_sandbox),
                    "child {child} ({child_sandbox:?}) relaxes parent {parent} ({parent_sandbox:?})"
                );
                // `inspect` pairs `ReadOnly` with `Never` so Codex refuses
                // rather than asking to leave read-only; every other mode's
                // approval policy must be at least as strict as its parent's.
                if child != "inspect" {
                    assert!(
                        !child_policy.is_relaxation_from(parent_policy),
                        "child {child} ({child_policy:?}) relaxes parent {parent} ({parent_policy:?})"
                    );
                }
            }
        }
    }

    #[test]
    fn delegation_never_relaxes_codex_policy_or_sandbox() {
        use crate::delegation::{allows_more, DelegateBackend, MODES};
        for parent in MODES {
            let (parent_policy, parent_sandbox) =
                codex_policy_for_mode(parent, parent == "bypass").unwrap();
            for child in MODES {
                if allows_more(DelegateBackend::Codex, child, parent) {
                    continue;
                }
                let (child_policy, child_sandbox) =
                    codex_policy_for_mode(child, child == "bypass").unwrap();
                assert!(
                    !child_sandbox.is_relaxation_from(parent_sandbox),
                    "delegation permits Codex `{parent}` -> `{child}`, relaxing sandbox {parent_sandbox:?} -> {child_sandbox:?}"
                );
                // `"inspect"` intentionally pairs `Never` with `ReadOnly` so Codex
                // never prompts for write escalations.
                if child != "inspect" {
                    assert!(
                        !child_policy.is_relaxation_from(parent_policy),
                        "delegation permits Codex `{parent}` -> `{child}`, relaxing approval policy {parent_policy:?} -> {child_policy:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn codex_policy_mapping_enforces_bypass_acknowledgement() {
        assert_eq!(
            codex_policy_for_mode("ask", false).unwrap(),
            (CodexApprovalPolicy::OnRequest, CodexSandboxMode::ReadOnly)
        );
        assert_eq!(
            codex_policy_for_mode("plan", false).unwrap(),
            (CodexApprovalPolicy::Untrusted, CodexSandboxMode::ReadOnly)
        );
        assert_eq!(
            codex_policy_for_mode("edit", false).unwrap(),
            (
                CodexApprovalPolicy::OnRequest,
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
        let delta = translate_codex_notification(
            &mut tracker,
            &CodexNotification {
                method: "item/agentMessage/delta".into(),
                params: json!({ "delta": "Hello " }),
            },
        );
        // message_start, content_block_start, then the delta itself.
        assert_eq!(delta.lines.len(), 3);
        let prep_delta = wire::prepare(delta.lines[2].clone());
        assert!(!prep_delta.keep, "deltas remain live-only");
        assert_eq!(
            prep_delta.value.unwrap()["event"]["delta"]["text"],
            "Hello "
        );

        let diff = translate_codex_notification(
            &mut StreamTracker::new("codex"),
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
        assert_eq!(diff.lines.len(), 2);
        let edit_line: Value = serde_json::from_str(&diff.lines[0]).unwrap();
        assert_eq!(edit_line["message"]["content"][0]["name"], "Edit");
        assert_eq!(
            edit_line["message"]["content"][0]["input"]["file_path"],
            "src/auth.rs"
        );

        let completed = translate_codex_notification(
            &mut StreamTracker::new("codex"),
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

    fn codex(tracker: &mut StreamTracker, method: &str, params: Value) -> Vec<Value> {
        let notif = CodexNotification {
            method: method.into(),
            params,
        };
        translate_codex_notification(tracker, &notif)
            .lines
            .iter()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn acp_update(tracker: &mut StreamTracker, update: SessionUpdate) -> Vec<Value> {
        let ev = AcpEvent::SessionUpdate(SessionUpdateNotification {
            session_id: "s-1".into(),
            update,
        });
        translate_acp_event(tracker, &ev)
            .lines
            .iter()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[test]
    fn a_codex_limit_needs_its_error_code_and_a_used_up_window() {
        let failed = |info: Value| {
            json!({"turn": {"id": "t", "status": "failed", "error": {
                "message": "You've hit your usage limit.", "codexErrorInfo": info
            }}})
        };
        let limits = |lines: &[Value]| {
            lines
                .iter()
                .filter(|line| line["type"] == "mavi_usage_limit")
                .cloned()
                .collect::<Vec<_>>()
        };
        let exceeded = || failed(json!("usageLimitExceeded"));
        let mut tracker = StreamTracker::new("codex");
        // The code alone does not say when to go on.
        assert!(limits(&codex(&mut tracker, "turn/completed", exceeded())).is_empty());
        let told = codex(
            &mut tracker,
            "account/rateLimits/updated",
            json!({"rateLimits": {
                "primary": {"usedPercent": 100, "resetsAt": 1_800_000_000},
                "secondary": {"usedPercent": 40.5, "resetsAt": 1_900_000_000}
            }}),
        );
        assert!(told.is_empty());
        let lines = codex(&mut tracker, "turn/completed", exceeded());
        assert_eq!(limits(&lines)[0]["resets_at"], 1_800_000_000);
        assert_eq!(lines.last().unwrap()["type"], "result");
        // Another failure whose words mention a limit is not one.
        for info in [json!("serverOverloaded"), Value::Null] {
            assert!(limits(&codex(&mut tracker, "turn/completed", failed(info))).is_empty());
        }
        // Both windows used up: the later one decides. A window left out keeps.
        codex(
            &mut tracker,
            "account/rateLimits/updated",
            json!({"rateLimits": {"secondary": {"usedPercent": 100, "resetsAt": 1_900_000_000}}}),
        );
        let lines = codex(&mut tracker, "turn/completed", exceeded());
        assert_eq!(limits(&lines)[0]["resets_at"], 1_900_000_000);
    }

    #[test]
    fn codex_stream_opens_indexed_blocks_and_flushes_at_turn_end() {
        let mut tracker = StreamTracker::new("codex");
        let mut parsed = codex(
            &mut tracker,
            "item/reasoning/summaryTextDelta",
            json!({ "delta": "Checking files..." }),
        );
        parsed.extend(codex(
            &mut tracker,
            "item/agentMessage/delta",
            json!({ "delta": "Done." }),
        ));
        parsed.extend(codex(
            &mut tracker,
            "turn/completed",
            json!({ "status": "completed" }),
        ));

        // message_start, block 0 start/delta/stop (thinking), block 1
        // start/delta/stop (text), the final assistant message, the result.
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
        assert_eq!(
            parsed[7]["message"]["content"],
            json!([
                { "type": "thinking", "thinking": "Checking files..." },
                { "type": "text", "text": "Done." }
            ])
        );
        assert_eq!(parsed[8]["type"], "result");
    }

    #[test]
    fn codex_completed_message_reuses_the_streamed_id_and_is_emitted_once() {
        let mut tracker = StreamTracker::new("codex");
        let streamed = codex(
            &mut tracker,
            "item/agentMessage/delta",
            json!({ "delta": "Hel" }),
        );
        let done = codex(
            &mut tracker,
            "item/completed",
            json!({ "item": { "type": "agentMessage", "text": "Hello" } }),
        );
        assert_eq!(done.len(), 2);
        assert_eq!(done[0]["event"]["type"], "content_block_stop");
        assert_eq!(done[1]["type"], "assistant");
        assert_eq!(
            done[1]["message"]["id"],
            streamed[0]["event"]["message"]["id"]
        );
        assert_eq!(
            done[1]["message"]["content"],
            json!([{ "type": "text", "text": "Hello" }])
        );
        // Nothing is left to flush, so the turn end adds only its result.
        let end = codex(
            &mut tracker,
            "turn/completed",
            json!({ "status": "completed" }),
        );
        assert_eq!(end.len(), 1);
        assert_eq!(end[0]["type"], "result");

        // A message that was never streamed still arrives whole, and the next
        // streamed message gets an id of its own.
        let whole = codex(
            &mut tracker,
            "item/completed",
            json!({ "item": { "type": "agentMessage", "text": "Second" } }),
        );
        assert_eq!(whole.len(), 1);
        assert_eq!(whole[0]["message"]["content"][0]["text"], "Second");
        let next = codex(
            &mut tracker,
            "item/agentMessage/delta",
            json!({ "delta": "x" }),
        );
        let ids = [
            &done[1]["message"]["id"],
            &whole[0]["message"]["id"],
            &next[0]["event"]["message"]["id"],
        ];
        assert!(ids[0] != ids[1] && ids[1] != ids[2] && ids[0] != ids[2]);
    }

    #[test]
    fn codex_tool_start_closes_the_streamed_message_first() {
        let mut tracker = StreamTracker::new("codex");
        codex(
            &mut tracker,
            "item/agentMessage/delta",
            json!({ "delta": "Running tests." }),
        );
        let started = codex(
            &mut tracker,
            "item/started",
            json!({ "item": { "id": "cmd-1", "type": "commandExecution", "command": "ls" } }),
        );
        assert_eq!(started.len(), 3);
        assert_eq!(started[0]["event"]["type"], "content_block_stop");
        assert_eq!(
            started[1]["message"]["content"][0]["text"],
            "Running tests."
        );
        assert_eq!(started[2]["message"]["content"][0]["type"], "tool_use");
    }

    #[test]
    fn acp_chunks_become_indexed_deltas_and_a_final_assistant_message() {
        let mut tracker = StreamTracker::new("acp");
        let mut parsed = acp_update(
            &mut tracker,
            SessionUpdate::AgentThoughtChunk {
                content: ContentBlock::text("Planning "),
            },
        );
        for chunk in ["Here is ", "the fix."] {
            parsed.extend(acp_update(
                &mut tracker,
                SessionUpdate::AgentMessageChunk {
                    content: ContentBlock::text(chunk),
                },
            ));
        }
        // What the driver does when the prompt returns.
        let mut tail = Vec::new();
        tracker.flush_message(&mut tail);
        parsed.extend(
            tail.iter()
                .map(|l| serde_json::from_str::<Value>(l).unwrap()),
        );

        assert_eq!(parsed.len(), 9);
        assert_eq!(parsed[0]["event"]["type"], "message_start");
        assert_eq!(parsed[1]["event"]["index"], 0);
        assert_eq!(parsed[1]["event"]["content_block"]["type"], "thinking");
        assert_eq!(parsed[2]["event"]["index"], 0);
        assert_eq!(parsed[3]["event"]["type"], "content_block_stop");
        assert_eq!(parsed[4]["event"]["index"], 1);
        assert_eq!(parsed[4]["event"]["content_block"]["type"], "text");
        assert_eq!(parsed[5]["event"]["delta"]["text"], "Here is ");
        assert_eq!(parsed[6]["event"]["index"], 1);
        assert_eq!(parsed[6]["event"]["delta"]["text"], "the fix.");
        assert_eq!(parsed[7]["event"]["type"], "content_block_stop");
        assert_eq!(parsed[8]["type"], "assistant");
        assert_eq!(
            parsed[8]["message"]["id"],
            parsed[0]["event"]["message"]["id"]
        );
        assert_eq!(
            parsed[8]["message"]["content"],
            json!([
                { "type": "thinking", "thinking": "Planning " },
                { "type": "text", "text": "Here is the fix." }
            ])
        );
        let kept = wire::prepare(tail.last().unwrap().clone());
        assert!(kept.keep, "the final message survives a replay");

        // A second flush has nothing to say.
        let mut again = Vec::new();
        tracker.flush_message(&mut again);
        assert!(again.is_empty());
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
            canonical_bytes: r#"{"command":"cargo test","cwd":"/w/sub","reason":"Run tests"}"#
                .into(),
            input_sha256: "abc123".into(),
            serial: 1,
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
        assert_eq!(input["cwd"], "/w/sub");
        assert!(input.get("unread").is_none());

        // What the card has no field for is named, so no session rule covers it.
        let more = CodexApprovalRequest {
            canonical_bytes:
                r#"{"command":"cargo test","additionalPermissions":{"network":true},"reason":null}"#
                    .into(),
            ..req
        };
        let line: Value = serde_json::from_str(&translate_codex_approval(&more)).unwrap();
        assert_eq!(
            line["request"]["input"]["unread"],
            json!(["additionalPermissions"])
        );
    }

    #[test]
    fn a_codex_approval_carries_the_values_of_the_fields_it_names_as_unread() {
        let input = |method: &str, params: Value| {
            let line = translate_codex_approval(&CodexApprovalRequest {
                rpc_id: json!(7),
                item_id: "fc-1".into(),
                thread_id: "thr-1".into(),
                turn_id: "turn-1".into(),
                method: method.into(),
                summary: "Edit".into(),
                canonical_bytes: params.to_string(),
                input_sha256: "abc123".into(),
                serial: 1,
            });
            let line: Value = serde_json::from_str(&line).unwrap();
            line["request"]["input"].clone()
        };
        let edit = "item/fileChange/requestApproval";

        let asked = input(edit, json!({"grantRoot": "/elsewhere", "method": "other"}));
        assert_eq!(asked["unread"], json!(["grantRoot", "method"]));
        assert_eq!(
            asked["unread_fields"],
            json!({"grantRoot": "/elsewhere", "method": "other"})
        );
        // A field of the request never takes the place of the host's own.
        assert_eq!(asked["method"], edit);

        let listed = json!({"a.rs": {"type": "delete"}});
        let asked = input("applyPatchApproval", json!({"fileChanges": listed}));
        assert_eq!(asked["changes"], listed);
        assert!(asked.get("unread_fields").is_none());

        // An empty list does not hide the other one, and neither do two lists.
        let asked = input(edit, json!({"changes": null, "fileChanges": listed}));
        assert_eq!(asked["changes"], listed);
        let asked = input(
            edit,
            json!({"changes": [{"path": "b.rs"}], "fileChanges": listed}),
        );
        assert_eq!(asked["changes"], json!([{"path": "b.rs"}]));
        assert_eq!(asked["unread_fields"], json!({"fileChanges": listed}));
    }

    #[test]
    fn a_file_change_is_shown_with_its_changes_when_it_starts() {
        let changes =
            json!([{"path": "a.rs", "kind": {"type": "update"}, "diff": "@@ -1 +1 @@\n-a\n+b\n"}]);
        let item = json!({"item": {"id": "fc-1", "type": "fileChange", "changes": changes}});
        let mut tracker = StreamTracker::new("codex");
        let started = codex(&mut tracker, "item/started", item);
        assert_eq!(started.len(), 1);
        let call = &started[0]["message"]["content"][0];
        assert_eq!(call["type"], "tool_use");
        assert_eq!(call["id"], "fc-1");
        assert_eq!(call["name"], "Edit");
        assert_eq!(call["input"]["changes"], changes);
        // Nothing is written yet, so no file counts as touched.
        assert!(call["input"].get("file_path").is_none());

        let bare = json!({"item": {"id": "fc-2", "type": "fileChange"}});
        assert!(codex(&mut tracker, "item/started", bare).is_empty());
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
        let translated = translate_acp_event(&mut StreamTracker::new("acp"), &update_ev);
        assert_eq!(translated.touched_paths, vec!["src/lib.rs"]);
        let v: Value = serde_json::from_str(&translated.lines[0]).unwrap();
        assert_eq!(v["message"]["content"][0]["name"], "Edit");

        let perm_ev = AcpEvent::PermissionRequest(AcpPendingPermission {
            request_id: "tc-9".into(),
            rpc_id: json!(42),
            serial: 1,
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
        let perm_out = translate_acp_event(&mut StreamTracker::new("acp"), &perm_ev);
        let prep = wire::prepare(perm_out.lines[0].clone());
        assert_eq!(
            prep.signal,
            Signal::PermissionRequest {
                request_id: "tc-9".into()
            }
        );
        // A deletion reaches the page as `Edit` too; its kind tells them apart.
        let input = prep
            .raw
            .as_ref()
            .unwrap()
            .pointer("/request/input")
            .unwrap();
        assert_eq!(input["kind"], "execute");
    }

    /// The third way in: an ACP agent's stray output.
    #[test]
    fn an_acp_agents_stray_line_cannot_pass_for_waylodes() {
        let lines = |text: &str| {
            translate_acp_event(
                &mut StreamTracker::new("acp"),
                &AcpEvent::DiagnosticLine(text.to_owned()),
            )
            .lines
        };
        assert!(lines(r#"{"type":"mavi_answered","request_id":"q1"}"#).is_empty());
        assert_eq!(lines("starting up"), ["starting up"]);
        // A request only printed would replace the card of a real one.
        assert!(lines(r#"{"type":"control_request","request_id":"tc-9"}"#).is_empty());
    }

    #[test]
    fn an_edit_is_checked_against_everybody_but_the_thread_and_its_run() {
        use crate::engine::agent_bus::run_siblings::RunSiblings;
        use crate::insights::claims::{self, ClaimSource, FileClaim};
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().canonicalize().unwrap();
        crate::test_support::git_in(&repo, &["init", "-q"]);
        let claim = |session: &str, path: &str, worktree: std::path::PathBuf| {
            std::fs::create_dir_all(&worktree).unwrap();
            let now = claims::now_ms();
            let claim = FileClaim {
                source: ClaimSource::Observed,
                session_id: Some(session.to_string()),
                run_id: None,
                path: path.to_string(),
                worktree: worktree.to_string_lossy().into_owned(),
                ts_ms: now,
                cwd: None,
                claimed_symbols: vec![],
                file_symbols: std::collections::BTreeMap::new(),
            };
            claims::append_claim(
                &claims::store_path(&repo.join(".git")),
                &claim,
                claims::DEFAULT_CAP,
                claims::DEFAULT_TTL_MS,
                now,
            )
            .unwrap();
        };
        let races = repo.join(".gitpulse").join("races");
        claim("sess-other", "src/held.rs", repo.join("wt-other"));
        claim("sess-own", "src/mine.rs", repo.clone());
        claim("thr-self", "src/moved.rs", repo.join("wt-before"));
        claim(
            "sess-rival",
            "src/raced.rs",
            races.join("race-1-0").join("cand-2"),
        );

        let edit = |params: Value| CodexApprovalRequest {
            rpc_id: json!(7),
            item_id: "fc-1".into(),
            thread_id: "thr-self".into(),
            turn_id: "turn-1".into(),
            method: "item/fileChange/requestApproval".into(),
            summary: "Edit".into(),
            canonical_bytes: params.to_string(),
            input_sha256: "abc123".into(),
            serial: 1,
        };
        let of = |path: &str| edit(json!({ "changes": [{ "path": repo.join(path) }] }));
        let check = ClaimCheck {
            repo_root: repo.clone(),
            unattended: false,
            run: Some(RunSiblings::Race("race-1-0".into())),
        };
        let approval = of("src/held.rs");
        let objection = check.objection(&approval).expect("another agent holds it");
        assert!(objection.contains("src/held.rs"), "{objection}");
        assert!(objection.contains("sess-other"), "{objection}");
        for free in ["src/mine.rs", "src/moved.rs", "src/raced.rs", "src/free.rs"] {
            assert_eq!(check.objection(&of(free)), None, "{free}");
        }
        let alone = ClaimCheck {
            run: None,
            ..check.clone()
        };
        assert!(alone.objection(&of("src/raced.rs")).is_some());

        // Nor does a list with a line nobody can read say that a file is free.
        use std::io::Write as _;
        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(claims::store_path(&repo.join(".git")))
                .unwrap(),
            "not a claim"
        )
        .unwrap();
        let gap = check.objection(&of("src/free.rs")).expect("not free");
        assert!(gap.contains("was not checked"), "{gap}");
        let held = check.objection(&approval).expect("still held");
        assert!(held.contains("sess-other"), "{held}");

        // Not checked is said, and is not the same as free.
        let unnamed = check.objection(&edit(json!({ "reason": "outside" })));
        assert!(unnamed.unwrap().contains("was not checked"));
        let mut command = approval.clone();
        command.method = "item/commandExecution/requestApproval".into();
        assert_eq!(check.objection(&command), None);

        // Interactive approval translation attaches `collision_warning` without breaking signal.
        let line = translate_codex_approval_with_warning(&approval, Some(&objection));
        let prep = wire::prepare(line.clone());
        assert_eq!(
            prep.signal,
            Signal::PermissionRequest {
                request_id: "fc-1".into()
            }
        );
        let parsed: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            parsed["request"]["input"]["collision_warning"].as_str(),
            Some(objection.as_str())
        );
    }

    #[cfg(unix)]
    #[test]
    fn codex_driver_steers_active_turn_and_rejects_when_no_turn_is_active() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let script_path = temp.path().join("mock-codex-driver-steer.sh");
        let log_path = temp.path().join("driver-steer.jsonl");
        let script = format!(
            r#"#!/bin/sh
LOG="{}"
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":1,"result":{{"serverInfo":{{"name":"mock-codex"}}}}}}\n'
      ;;
    *'"method":"thread/start"'*)
      printf '{{"jsonrpc":"2.0","id":2,"result":{{"threadId":"thr-drv-1"}}}}\n'
      ;;
    *'"method":"turn/start"'*)
      printf '{{"jsonrpc":"2.0","id":3,"result":{{"turnId":"turn-drv-42"}}}}\n'
      ;;
    *'"method":"turn/steer"'*)
      printf '%s\n' "$line" >> "$LOG"
      printf '{{"jsonrpc":"2.0","id":4,"result":{{"steered":true}}}}\n'
      printf '{{"jsonrpc":"2.0","method":"turn/completed","params":{{"status":"completed"}}}}\n'
      ;;
  esac
done
"#,
            log_path.display()
        );
        std::fs::write(&script_path, script).unwrap();
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();

        let cfg = CodexLaunchConfig {
            program: script_path,
            args: vec![],
            cwd: temp.path().to_path_buf(),
            approval_policy: CodexApprovalPolicy::OnRequest,
            sandbox_mode: CodexSandboxMode::WorkspaceWrite,
            rpc_timeout: Duration::from_secs(5),
            ..CodexLaunchConfig::default_for_repo(temp.path())
        };

        let (msg_tx, msg_rx) = std::sync::mpsc::channel();
        let (ctrl_tx, ctrl_rx) = tokio::sync::mpsc::unbounded_channel();
        spawn_codex_driver(cfg, None, None, None, msg_tx, ctrl_rx).expect("spawn codex driver");

        // Wait for the init line so the driver is ready.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            match msg_rx.recv_timeout(Duration::from_millis(200)) {
                Ok(crate::mavi::session::Msg::Line(l)) if l.contains("\"subtype\":\"init\"") => {
                    break
                }
                Ok(_) => {}
                Err(_) if std::time::Instant::now() < deadline => {}
                Err(e) => panic!("codex driver did not emit init: {e}"),
            }
        }

        // Steering before any turn is active returns a clear error.
        let (tx0, rx0) = std::sync::mpsc::channel();
        ctrl_tx
            .send(BackendControl::Steer {
                text: "too early".into(),
                taken: tx0,
            })
            .unwrap();
        let early_err = rx0
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .expect_err("steer without active turn must fail");
        assert!(early_err.contains("No active turn"), "{early_err}");

        // Start a turn so active_turn_id is tracked as "turn-drv-42".
        let (start_tx, start_rx) = std::sync::mpsc::channel();
        ctrl_tx
            .send(BackendControl::SendTurn {
                text: "Start work".into(),
                attachments: Vec::new(),
                taken: Some(start_tx),
            })
            .unwrap();
        start_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .expect("turn started");

        // Steer the running turn: driver forwards threadId, expectedTurnId, and input.
        let (steer_tx, steer_rx) = std::sync::mpsc::channel();
        ctrl_tx
            .send(BackendControl::Steer {
                text: "Switch to vitest".into(),
                taken: steer_tx,
            })
            .unwrap();
        steer_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .expect("steer accepted");

        let logged = std::fs::read_to_string(&log_path).expect("steer request logged");
        let req: Value = serde_json::from_str(logged.lines().next().unwrap()).unwrap();
        assert_eq!(req["method"], "turn/steer");
        assert_eq!(req["params"]["threadId"], "thr-drv-1");
        assert_eq!(req["params"]["expectedTurnId"], "turn-drv-42");
        assert_eq!(
            req["params"]["input"],
            json!([{ "type": "text", "text": "Switch to vitest" }])
        );

        // Wait for the turn/completed notification to clear active_turn_id.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            match msg_rx.recv_timeout(Duration::from_millis(200)) {
                Ok(crate::mavi::session::Msg::Line(l)) if l.contains("\"type\":\"result\"") => {
                    break
                }
                Ok(_) => {}
                Err(_) if std::time::Instant::now() < deadline => {}
                Err(e) => panic!("codex driver did not emit result: {e}"),
            }
        }

        // Steering after turn/completed returns a clear error again.
        let (tx1, rx1) = std::sync::mpsc::channel();
        ctrl_tx
            .send(BackendControl::Steer {
                text: "too late".into(),
                taken: tx1,
            })
            .unwrap();
        let late_err = rx1
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .expect_err("steer after turn completion must fail");
        assert!(late_err.contains("No active turn"), "{late_err}");

        let _ = ctrl_tx.send(BackendControl::Stop);
    }
}
