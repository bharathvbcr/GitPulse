//! Per-session, memory-only execution store for the Mavi Execution Inspector.
//!
//! Indexes:
//! - Normalized context window telemetry (Claude `autocompact_state`, `usage`,
//!   `modelUsage`, and Codex `mavi_codex_usage`).
//! - Per-turn token snapshots.
//! - Streaming redacted tool output chunks bounded strictly at 16 MiB per
//!   session with FIFO eviction prioritizing completed tools.
//! - A parent-child execution graph of all tool calls and `Task` / `Agent`
//!   subagents, including retained subagent `text` and `thinking` blocks
//!   tagged with `parent_tool_use_id`.
//!
//! Memory-only: never writes tool output or subagent prose to disk. Every
//! output chunk, final tool result, and subagent prose block passes through
//! `dc_redact::redact_secrets` before buffering or emitting on
//! `mavi-exec-stream`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};

/// Strict per-session memory cap for buffered tool outputs (16 MiB).
pub const MAX_EXEC_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
/// Maximum number of per-turn snapshots retained per session.
const MAX_TURN_SNAPSHOTS: usize = 512;
/// Maximum number of prose/thinking entries retained per subagent node.
const MAX_PROSE_PER_NODE: usize = 256;

/// Kind of node in the execution graph.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExecNodeKind {
    Tool,
    Subagent,
}

/// Lifecycle status of an execution node.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExecNodeStatus {
    Running,
    Ok,
    Error,
    Denied,
    Interrupted,
}

/// Kind of retained subagent prose block.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExecProseKind {
    Text,
    Thinking,
}

/// Normalized context window and token usage telemetry for a session.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ExecContextTelemetry {
    pub model: Option<String>,
    pub effective_window: Option<u64>,
    pub autocompact_threshold: Option<u64>,
    pub autocompact_enabled: bool,
    pub context_used_tokens: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub thinking_tokens: u64,
    pub cache_hit_ratio: f64,
    pub cost_usd: f64,
}

/// Per-turn token and cost snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExecTurnSnapshot {
    pub turn: u32,
    pub seq: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub thinking_tokens: u64,
    pub context_used_tokens: u64,
    pub cost_usd: f64,
}

/// One retained subagent `text` or `thinking` block.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecProseEntry {
    pub seq: u64,
    pub kind: ExecProseKind,
    pub text: String,
    pub at_ms: u64,
}

/// One tool call or `Task` / `Agent` subagent in the execution graph.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecNode {
    pub id: String,
    pub parent_id: Option<String>,
    pub kind: ExecNodeKind,
    pub name: String,
    pub label: String,
    pub status: ExecNodeStatus,
    pub turn: u32,
    pub seq: u64,
    pub started_at_ms: u64,
    pub ended_at_ms: Option<u64>,
    pub exit_code: Option<i64>,
    pub output: String,
    pub output_bytes: usize,
    pub output_evicted: bool,
    pub prose: Vec<ExecProseEntry>,
}

/// Complete snapshot returned by `cmd_mavi_exec_graph`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MaviExecGraph {
    pub session_id: String,
    pub context: ExecContextTelemetry,
    pub turns: Vec<ExecTurnSnapshot>,
    pub nodes: Vec<ExecNode>,
    pub total_output_bytes: usize,
    pub evicted_output_bytes: usize,
    pub last_seq: u64,
}

/// Incremental update emitted on the `mavi-exec-stream` Tauri event channel.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExecStreamUpdate {
    Context {
        context: ExecContextTelemetry,
    },
    TurnSnapshot {
        snapshot: ExecTurnSnapshot,
    },
    NodeUpsert {
        node: ExecNode,
    },
    OutputChunk {
        node_id: String,
        seq: u64,
        chunk: String,
        replace: bool,
        output_bytes: usize,
        total_output_bytes: usize,
    },
    SubagentProse {
        node_id: String,
        entry: ExecProseEntry,
    },
    OutputEvicted {
        node_id: String,
        evicted_bytes: usize,
        total_output_bytes: usize,
    },
}

/// Pre-slimmed tool output extracted before `wire::slim` truncates at 32 KiB.
#[derive(Debug, Clone)]
pub struct RawToolOutput {
    pub tool_use_id: String,
    pub text: String,
    pub exit_code: Option<i64>,
    pub is_error: bool,
}

/// Extracts full tool outputs from a raw `user` line before `wire::slim`
/// truncates them to 32 KiB. All extracted text is immediately redacted with
/// `dc_redact::redact_secrets`.
pub fn extract_raw_tool_outputs(value: &Value) -> Vec<RawToolOutput> {
    if value.get("type").and_then(Value::as_str) != Some("user") {
        return Vec::new();
    }
    let meta = value.get("tool_use_result");
    let meta_exit = meta
        .and_then(|m| m.get("exitCode").or_else(|| m.get("exit_code")))
        .and_then(Value::as_i64);
    let meta_stdout = meta.and_then(|m| m.get("stdout")).and_then(Value::as_str);
    let meta_stderr = meta.and_then(|m| m.get("stderr")).and_then(Value::as_str);

    let Some(blocks) = value.pointer("/message/content").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for block in blocks {
        if block.get("type").and_then(Value::as_str) != Some("tool_result") {
            continue;
        }
        let Some(id) = block.get("tool_use_id").and_then(Value::as_str) else {
            continue;
        };
        let is_error = block
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut combined = String::new();
        if let Some(s) = meta_stdout.filter(|s| !s.is_empty()) {
            combined.push_str(s);
        }
        if let Some(e) = meta_stderr.filter(|s| !s.is_empty()) {
            if !combined.is_empty() && !combined.ends_with('\n') {
                combined.push('\n');
            }
            combined.push_str(e);
        }
        if combined.is_empty() {
            combined = extract_block_content(block.get("content"));
        }
        let redacted = dc_redact::redact_secrets(&combined);
        out.push(RawToolOutput {
            tool_use_id: id.to_owned(),
            text: redacted,
            exit_code: meta_exit,
            is_error,
        });
    }
    out
}

fn extract_block_content(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => {
            let mut buf = String::new();
            for part in parts {
                if let Some(t) = part.get("text").and_then(Value::as_str) {
                    if !buf.is_empty() {
                        buf.push('\n');
                    }
                    buf.push_str(t);
                }
            }
            buf
        }
        _ => String::new(),
    }
}

fn is_subagent_tool(name: &str) -> bool {
    matches!(name, "Task" | "Agent")
}

fn label_for_tool(name: &str, input: Option<&Value>) -> String {
    let Some(obj) = input.and_then(Value::as_object) else {
        return name.to_owned();
    };
    for key in [
        "command",
        "description",
        "file_path",
        "notebook_path",
        "pattern",
        "path",
        "url",
        "query",
    ] {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                let compact: String = trimmed
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(160)
                    .collect();
                return compact;
            }
        }
    }
    name.to_owned()
}

fn compute_cache_hit_ratio(input: u64, cache_read: u64, cache_creation: u64) -> f64 {
    let denom = input
        .saturating_add(cache_read)
        .saturating_add(cache_creation);
    if denom == 0 {
        0.0
    } else {
        (cache_read as f64) / (denom as f64)
    }
}

fn truncate_front_to_char_boundary(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut start = s.len() - max_bytes;
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

/// Memory-only per-session execution store.
pub struct ExecutionStore {
    session_id: String,
    max_output_bytes: usize,
    context: ExecContextTelemetry,
    turns: Vec<ExecTurnSnapshot>,
    nodes: Vec<ExecNode>,
    node_index: HashMap<String, usize>,
    /// FIFO queue of completed node IDs that still hold buffered output bytes.
    completed_output_fifo: VecDeque<String>,
    total_output_bytes: usize,
    evicted_output_bytes: usize,
    last_seq: u64,
    /// Cumulative cost reported before the current turn, for computing per-turn cost.
    cost_before_turn: f64,
}

impl ExecutionStore {
    pub fn new(session_id: String, model: Option<String>) -> Self {
        Self::with_capacity(session_id, model, MAX_EXEC_OUTPUT_BYTES)
    }

    pub fn with_capacity(
        session_id: String,
        model: Option<String>,
        max_output_bytes: usize,
    ) -> Self {
        Self {
            session_id,
            max_output_bytes,
            context: ExecContextTelemetry {
                model,
                ..Default::default()
            },
            turns: Vec::new(),
            nodes: Vec::new(),
            node_index: HashMap::new(),
            completed_output_fifo: VecDeque::new(),
            total_output_bytes: 0,
            evicted_output_bytes: 0,
            last_seq: 0,
            cost_before_turn: 0.0,
        }
    }

    pub fn snapshot(&self) -> MaviExecGraph {
        MaviExecGraph {
            session_id: self.session_id.clone(),
            context: self.context.clone(),
            turns: self.turns.clone(),
            nodes: self.nodes.clone(),
            total_output_bytes: self.total_output_bytes,
            evicted_output_bytes: self.evicted_output_bytes,
            last_seq: self.last_seq,
        }
    }

    /// Ingests one parsed wire line (with its correlated `mavi-event` `seq` and
    /// `at_ms`) plus any pre-slimmed redacted tool outputs. Returns the list of
    /// incremental updates to emit on `mavi-exec-stream`.
    pub fn ingest(
        &mut self,
        value: &Value,
        raw_tool_outputs: &[RawToolOutput],
        seq: u64,
        at_ms: u64,
        current_turn: u32,
    ) -> Vec<ExecStreamUpdate> {
        if seq > self.last_seq {
            self.last_seq = seq;
        }
        let mut updates = Vec::new();
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();

        match kind {
            "autocompact_state" => {
                if let Some(v) = value.get("value").and_then(Value::as_object) {
                    if let Some(w) = v.get("effective_window").and_then(Value::as_u64) {
                        self.context.effective_window = Some(w);
                    }
                    if let Some(t) = v.get("threshold").and_then(Value::as_u64) {
                        self.context.autocompact_threshold = Some(t);
                    }
                    if let Some(enabled) = v.get("enabled").and_then(Value::as_bool) {
                        self.context.autocompact_enabled = enabled;
                    }
                    updates.push(ExecStreamUpdate::Context {
                        context: self.context.clone(),
                    });
                }
            }
            "system" => {
                if value.get("subtype").and_then(Value::as_str) == Some("init") {
                    if let Some(m) = value.get("model").and_then(Value::as_str) {
                        if !m.trim().is_empty() {
                            self.context.model = Some(m.to_owned());
                            updates.push(ExecStreamUpdate::Context {
                                context: self.context.clone(),
                            });
                        }
                    }
                }
            }
            "stream_event" => {
                if let Some(event) = value.get("event") {
                    let ev_type = event
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let parent_id = value
                        .get("parent_tool_use_id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    if ev_type == "message_start" {
                        if let Some(msg) = event.get("message") {
                            if let Some(m) = msg.get("model").and_then(Value::as_str) {
                                self.context.model = Some(m.to_owned());
                            }
                            if let Some(usage) = msg.get("usage") {
                                if self.apply_claude_usage(usage) {
                                    updates.push(ExecStreamUpdate::Context {
                                        context: self.context.clone(),
                                    });
                                }
                            }
                        }
                    } else if ev_type == "message_delta" {
                        if let Some(usage) = event.get("usage") {
                            if self.apply_claude_usage(usage) {
                                updates.push(ExecStreamUpdate::Context {
                                    context: self.context.clone(),
                                });
                            }
                        }
                    } else if ev_type == "content_block_start" {
                        if let Some(block) = event.get("content_block") {
                            if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                                if let Some(id) = block.get("id").and_then(Value::as_str) {
                                    let name =
                                        block.get("name").and_then(Value::as_str).unwrap_or("tool");
                                    let label = label_for_tool(name, block.get("input"));
                                    let node = self.upsert_node(
                                        id,
                                        parent_id.as_deref(),
                                        name,
                                        &label,
                                        current_turn,
                                        seq,
                                        at_ms,
                                    );
                                    updates.push(ExecStreamUpdate::NodeUpsert { node });
                                }
                            }
                        }
                    }
                }
            }
            "assistant" => {
                let parent_id = value
                    .get("parent_tool_use_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                if let Some(msg) = value.get("message") {
                    if let Some(usage) = msg.get("usage") {
                        if parent_id.is_none() && self.apply_claude_usage(usage) {
                            updates.push(ExecStreamUpdate::Context {
                                context: self.context.clone(),
                            });
                        }
                    }
                    if let Some(blocks) = msg.get("content").and_then(Value::as_array) {
                        for block in blocks {
                            let btype = block
                                .get("type")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            match btype {
                                "tool_use" => {
                                    if let Some(id) = block.get("id").and_then(Value::as_str) {
                                        let name = block
                                            .get("name")
                                            .and_then(Value::as_str)
                                            .unwrap_or("tool");
                                        let label = label_for_tool(name, block.get("input"));
                                        let node = self.upsert_node(
                                            id,
                                            parent_id.as_deref(),
                                            name,
                                            &label,
                                            current_turn,
                                            seq,
                                            at_ms,
                                        );
                                        updates.push(ExecStreamUpdate::NodeUpsert { node });
                                    }
                                }
                                "text" => {
                                    if let Some(pid) = parent_id.as_deref() {
                                        let raw_text = block
                                            .get("text")
                                            .and_then(Value::as_str)
                                            .unwrap_or_default();
                                        let trimmed = raw_text.trim();
                                        if !trimmed.is_empty() {
                                            let redacted = dc_redact::redact_secrets(trimmed);
                                            if let Some(entry) = self.push_prose(
                                                pid,
                                                ExecProseKind::Text,
                                                redacted,
                                                seq,
                                                at_ms,
                                                current_turn,
                                            ) {
                                                updates.push(ExecStreamUpdate::SubagentProse {
                                                    node_id: pid.to_owned(),
                                                    entry,
                                                });
                                            }
                                        }
                                    }
                                }
                                "thinking" => {
                                    if let Some(pid) = parent_id.as_deref() {
                                        let raw_text = block
                                            .get("thinking")
                                            .and_then(Value::as_str)
                                            .unwrap_or_default();
                                        let trimmed = raw_text.trim();
                                        if !trimmed.is_empty() {
                                            let redacted = dc_redact::redact_secrets(trimmed);
                                            if let Some(entry) = self.push_prose(
                                                pid,
                                                ExecProseKind::Thinking,
                                                redacted,
                                                seq,
                                                at_ms,
                                                current_turn,
                                            ) {
                                                updates.push(ExecStreamUpdate::SubagentProse {
                                                    node_id: pid.to_owned(),
                                                    entry,
                                                });
                                            }
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            "user" => {
                let parent_id = value
                    .get("parent_tool_use_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                // Prefer pre-slimmed redacted outputs if provided, otherwise fall back to `value`.
                let fallback: Vec<RawToolOutput>;
                let outputs = if !raw_tool_outputs.is_empty() {
                    raw_tool_outputs
                } else {
                    fallback = extract_raw_tool_outputs(value);
                    &fallback
                };
                for raw in outputs {
                    let status = if !raw.is_error {
                        ExecNodeStatus::Ok
                    } else if raw.text.len() < 200
                        && raw.text.to_ascii_lowercase().contains("interrupted")
                    {
                        ExecNodeStatus::Interrupted
                    } else {
                        ExecNodeStatus::Error
                    };
                    if !self.node_index.contains_key(&raw.tool_use_id) {
                        let node = self.upsert_node(
                            &raw.tool_use_id,
                            parent_id.as_deref(),
                            "tool",
                            "tool",
                            current_turn,
                            seq,
                            at_ms,
                        );
                        updates.push(ExecStreamUpdate::NodeUpsert { node });
                    }
                    let idx = self.node_index[&raw.tool_use_id];
                    self.nodes[idx].status = status;
                    self.nodes[idx].ended_at_ms = Some(at_ms);
                    if raw.exit_code.is_some() {
                        self.nodes[idx].exit_code = raw.exit_code;
                    }
                    let node_snapshot = self.nodes[idx].clone();
                    updates.push(ExecStreamUpdate::NodeUpsert {
                        node: node_snapshot,
                    });

                    // Store final output if non-empty (replaces streamed chunks with authoritative output).
                    if !raw.text.is_empty() {
                        self.set_node_output(
                            &raw.tool_use_id,
                            raw.text.clone(),
                            seq,
                            true,
                            &mut updates,
                        );
                    }
                    self.mark_completed_for_fifo(&raw.tool_use_id);
                    self.evict_if_needed(&mut updates);
                }
            }
            "mavi_exec_output_delta" => {
                if let Some(tool_id) = value.get("tool_use_id").and_then(Value::as_str) {
                    let delta = value
                        .get("delta")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if !delta.is_empty() {
                        let redacted = dc_redact::redact_secrets(delta);
                        if !self.node_index.contains_key(tool_id) {
                            let node = self.upsert_node(
                                tool_id,
                                None,
                                "Bash",
                                "Command",
                                current_turn,
                                seq,
                                at_ms,
                            );
                            updates.push(ExecStreamUpdate::NodeUpsert { node });
                        }
                        self.set_node_output(tool_id, redacted, seq, false, &mut updates);
                        self.evict_if_needed(&mut updates);
                    }
                }
            }
            "mavi_codex_usage" => {
                let mut changed = false;
                if let Some(cost) = value.get("cost_usd").and_then(Value::as_f64) {
                    self.context.cost_usd = cost;
                    changed = true;
                }
                if let Some(tu) = value.get("token_usage").filter(|v| v.is_object()) {
                    changed |= self.apply_codex_usage(tu);
                }
                if changed {
                    updates.push(ExecStreamUpdate::Context {
                        context: self.context.clone(),
                    });
                }
            }
            "result" => {
                let mut changed = false;
                if let Some(cost) = value.get("total_cost_usd").and_then(Value::as_f64) {
                    self.context.cost_usd = cost;
                    changed = true;
                }
                if let Some(model_usage) = value.get("modelUsage").and_then(Value::as_object) {
                    changed |= self.apply_model_usage(model_usage);
                }
                if let Some(usage) = value.get("usage").filter(|v| v.is_object()) {
                    changed |= self.apply_claude_usage(usage);
                }
                // Mark any still-running nodes from this turn as completed/interrupted.
                let interrupted =
                    value.get("subtype").and_then(Value::as_str) == Some("error_during_execution");
                for node in &mut self.nodes {
                    if node.turn == current_turn && node.status == ExecNodeStatus::Running {
                        node.status = if interrupted {
                            ExecNodeStatus::Interrupted
                        } else {
                            ExecNodeStatus::Ok
                        };
                        node.ended_at_ms = Some(at_ms);
                        updates.push(ExecStreamUpdate::NodeUpsert { node: node.clone() });
                    }
                }
                let turn_cost = (self.context.cost_usd - self.cost_before_turn).max(0.0);
                self.cost_before_turn = self.context.cost_usd;
                let snapshot = ExecTurnSnapshot {
                    turn: current_turn,
                    seq,
                    input_tokens: self.context.input_tokens,
                    output_tokens: self.context.output_tokens,
                    cache_read_tokens: self.context.cache_read_tokens,
                    cache_creation_tokens: self.context.cache_creation_tokens,
                    thinking_tokens: self.context.thinking_tokens,
                    context_used_tokens: self.context.context_used_tokens,
                    cost_usd: turn_cost,
                };
                if self.turns.len() >= MAX_TURN_SNAPSHOTS {
                    self.turns.remove(0);
                }
                self.turns.push(snapshot.clone());
                if changed {
                    updates.push(ExecStreamUpdate::Context {
                        context: self.context.clone(),
                    });
                }
                updates.push(ExecStreamUpdate::TurnSnapshot { snapshot });
            }
            _ => {}
        }

        updates
    }

    fn apply_claude_usage(&mut self, usage: &Value) -> bool {
        let input = usage
            .get("input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(self.context.input_tokens);
        let output = usage
            .get("output_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(self.context.output_tokens);
        let cache_read = usage
            .get("cache_read_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(self.context.cache_read_tokens);
        let cache_creation = usage
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(self.context.cache_creation_tokens);
        let thinking = usage
            .pointer("/output_tokens_details/thinking_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(self.context.thinking_tokens);

        self.context.input_tokens = input;
        self.context.output_tokens = output;
        self.context.cache_read_tokens = cache_read;
        self.context.cache_creation_tokens = cache_creation;
        self.context.thinking_tokens = thinking;

        // If `iterations` is present on a result/delta, the last iteration's
        // prompt size reflects the live context window fill; otherwise use the
        // current message's input + cache tokens.
        let latest = usage
            .get("iterations")
            .and_then(Value::as_array)
            .and_then(|arr| arr.last());
        let ctx_used = if let Some(iter) = latest {
            let i = iter
                .get("input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cr = iter
                .get("cache_read_input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cc = iter
                .get("cache_creation_input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            i.saturating_add(cr).saturating_add(cc)
        } else {
            input
                .saturating_add(cache_read)
                .saturating_add(cache_creation)
        };
        if ctx_used > 0 {
            self.context.context_used_tokens = ctx_used;
        }
        self.context.cache_hit_ratio = compute_cache_hit_ratio(input, cache_read, cache_creation);
        true
    }

    fn apply_model_usage(&mut self, model_usage: &serde_json::Map<String, Value>) -> bool {
        let mut changed = false;
        for (model_name, stats) in model_usage {
            if self.context.model.is_none() {
                self.context.model = Some(model_name.clone());
                changed = true;
            }
            if let Some(window) = stats.get("contextWindow").and_then(Value::as_u64) {
                if self.context.effective_window.is_none() {
                    self.context.effective_window = Some(window);
                    changed = true;
                }
            }
            if let Some(thinking) = stats.get("thinkingTokens").and_then(Value::as_u64) {
                self.context.thinking_tokens = thinking;
                changed = true;
            }
        }
        changed
    }

    fn apply_codex_usage(&mut self, tu: &Value) -> bool {
        // Codex `thread/tokenUsage/updated` may carry `total` / `last` objects
        // or flat camelCase/snake_case fields.
        let last = tu.get("last").unwrap_or(tu);
        let total = tu.get("total").unwrap_or(tu);

        let read_u64 = |obj: &Value, keys: &[&str]| -> Option<u64> {
            for k in keys {
                if let Some(v) = obj.get(*k).and_then(Value::as_u64) {
                    return Some(v);
                }
            }
            None
        };

        let input =
            read_u64(total, &["inputTokens", "input_tokens"]).unwrap_or(self.context.input_tokens);
        let output = read_u64(total, &["outputTokens", "output_tokens"])
            .unwrap_or(self.context.output_tokens);
        let cache_read = read_u64(
            total,
            &[
                "cachedInputTokens",
                "cached_input_tokens",
                "cacheReadInputTokens",
            ],
        )
        .unwrap_or(self.context.cache_read_tokens);
        let thinking = read_u64(
            total,
            &[
                "reasoningOutputTokens",
                "reasoning_output_tokens",
                "thinkingTokens",
            ],
        )
        .unwrap_or(self.context.thinking_tokens);
        let window = read_u64(
            tu,
            &["modelContextWindow", "contextWindow", "context_window"],
        );
        if let Some(w) = window {
            self.context.effective_window = Some(w);
        }

        self.context.input_tokens = input;
        self.context.output_tokens = output;
        self.context.cache_read_tokens = cache_read;
        self.context.thinking_tokens = thinking;

        let last_total = read_u64(last, &["totalTokens", "total_tokens"]).or_else(|| {
            let li = read_u64(last, &["inputTokens", "input_tokens"])?;
            let lcr = read_u64(last, &["cachedInputTokens", "cached_input_tokens"]).unwrap_or(0);
            Some(li.saturating_add(lcr))
        });
        if let Some(used) = last_total {
            self.context.context_used_tokens = used;
        } else if input > 0 || cache_read > 0 {
            self.context.context_used_tokens = input.saturating_add(cache_read);
        }
        self.context.cache_hit_ratio =
            compute_cache_hit_ratio(input.saturating_sub(cache_read), cache_read, 0);
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn upsert_node(
        &mut self,
        id: &str,
        parent_id: Option<&str>,
        name: &str,
        label: &str,
        turn: u32,
        seq: u64,
        at_ms: u64,
    ) -> ExecNode {
        if let Some(&idx) = self.node_index.get(id) {
            let node = &mut self.nodes[idx];
            if node.name == "tool" && name != "tool" {
                node.name = name.to_owned();
                node.kind = if is_subagent_tool(name) {
                    ExecNodeKind::Subagent
                } else {
                    ExecNodeKind::Tool
                };
            }
            if !label.is_empty() && (node.label.is_empty() || node.label == node.name) {
                node.label = label.to_owned();
            }
            if node.parent_id.is_none() && parent_id.is_some() {
                node.parent_id = parent_id.map(str::to_owned);
            }
            return node.clone();
        }
        let kind = if is_subagent_tool(name) {
            ExecNodeKind::Subagent
        } else {
            ExecNodeKind::Tool
        };
        let node = ExecNode {
            id: id.to_owned(),
            parent_id: parent_id.map(str::to_owned),
            kind,
            name: name.to_owned(),
            label: label.to_owned(),
            status: ExecNodeStatus::Running,
            turn,
            seq,
            started_at_ms: at_ms,
            ended_at_ms: None,
            exit_code: None,
            output: String::new(),
            output_bytes: 0,
            output_evicted: false,
            prose: Vec::new(),
        };
        let idx = self.nodes.len();
        self.nodes.push(node.clone());
        self.node_index.insert(id.to_owned(), idx);
        node
    }

    fn push_prose(
        &mut self,
        parent_id: &str,
        kind: ExecProseKind,
        text: String,
        seq: u64,
        at_ms: u64,
        turn: u32,
    ) -> Option<ExecProseEntry> {
        if !self.node_index.contains_key(parent_id) {
            self.upsert_node(parent_id, None, "Task", "Subagent", turn, seq, at_ms);
        }
        let idx = self.node_index[parent_id];
        let node = &mut self.nodes[idx];
        node.kind = ExecNodeKind::Subagent;
        if node.prose.len() >= MAX_PROSE_PER_NODE {
            node.prose.remove(0);
        }
        let entry = ExecProseEntry {
            seq,
            kind,
            text,
            at_ms,
        };
        node.prose.push(entry.clone());
        Some(entry)
    }

    fn set_node_output(
        &mut self,
        node_id: &str,
        text: String,
        seq: u64,
        replace: bool,
        updates: &mut Vec<ExecStreamUpdate>,
    ) {
        let Some(&idx) = self.node_index.get(node_id) else {
            return;
        };
        let mut chunk = text;
        if chunk.len() > self.max_output_bytes {
            let trimmed = truncate_front_to_char_boundary(&chunk, self.max_output_bytes);
            let dropped = chunk.len() - trimmed.len();
            self.evicted_output_bytes = self.evicted_output_bytes.saturating_add(dropped);
            self.nodes[idx].output_evicted = true;
            chunk = trimmed.to_owned();
        }

        if replace {
            let prev = self.nodes[idx].output_bytes;
            self.total_output_bytes = self.total_output_bytes.saturating_sub(prev);
            self.nodes[idx].output = chunk.clone();
            self.nodes[idx].output_bytes = chunk.len();
            self.total_output_bytes = self.total_output_bytes.saturating_add(chunk.len());
        } else {
            self.nodes[idx].output.push_str(&chunk);
            self.nodes[idx].output_bytes = self.nodes[idx].output.len();
            self.total_output_bytes = self.total_output_bytes.saturating_add(chunk.len());
        }

        updates.push(ExecStreamUpdate::OutputChunk {
            node_id: node_id.to_owned(),
            seq,
            chunk,
            replace,
            output_bytes: self.nodes[idx].output_bytes,
            total_output_bytes: self.total_output_bytes,
        });
    }

    fn mark_completed_for_fifo(&mut self, node_id: &str) {
        if let Some(&idx) = self.node_index.get(node_id) {
            if self.nodes[idx].output_bytes > 0
                && !self.completed_output_fifo.iter().any(|id| id == node_id)
            {
                self.completed_output_fifo.push_back(node_id.to_owned());
            }
        }
    }

    /// Enforces the strict per-session output memory cap (`max_output_bytes`).
    /// Evicts completed tool outputs in FIFO order first; if active outputs
    /// alone still exceed the cap, trims the oldest bytes from active buffers.
    fn evict_if_needed(&mut self, updates: &mut Vec<ExecStreamUpdate>) {
        while self.total_output_bytes > self.max_output_bytes {
            if let Some(old_id) = self.completed_output_fifo.pop_front() {
                if let Some(&idx) = self.node_index.get(&old_id) {
                    let bytes = self.nodes[idx].output_bytes;
                    if bytes > 0 {
                        self.nodes[idx].output.clear();
                        self.nodes[idx].output.shrink_to_fit();
                        self.nodes[idx].output_bytes = 0;
                        self.nodes[idx].output_evicted = true;
                        self.total_output_bytes = self.total_output_bytes.saturating_sub(bytes);
                        self.evicted_output_bytes = self.evicted_output_bytes.saturating_add(bytes);
                        updates.push(ExecStreamUpdate::OutputEvicted {
                            node_id: old_id,
                            evicted_bytes: bytes,
                            total_output_bytes: self.total_output_bytes,
                        });
                    }
                }
                continue;
            }
            // Fallback: even active running outputs exceed the cap; trim oldest bytes
            // from the earliest running node with buffered output.
            let Some(idx) = self.nodes.iter().position(|n| n.output_bytes > 0) else {
                break;
            };
            let overflow = self.total_output_bytes - self.max_output_bytes;
            let keep = self.nodes[idx].output_bytes.saturating_sub(overflow);
            let trimmed = truncate_front_to_char_boundary(&self.nodes[idx].output, keep).to_owned();
            let dropped = self.nodes[idx].output_bytes.saturating_sub(trimmed.len());
            if dropped == 0 {
                break;
            }
            self.nodes[idx].output = trimmed;
            self.nodes[idx].output_bytes = self.nodes[idx].output.len();
            self.nodes[idx].output_evicted = true;
            self.total_output_bytes = self.total_output_bytes.saturating_sub(dropped);
            self.evicted_output_bytes = self.evicted_output_bytes.saturating_add(dropped);
            updates.push(ExecStreamUpdate::OutputEvicted {
                node_id: self.nodes[idx].id.clone(),
                evicted_bytes: dropped,
                total_output_bytes: self.total_output_bytes,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn enforces_fifo_eviction_on_completed_tool_outputs() {
        // Use a small cap (1024 bytes) to test deterministic FIFO eviction.
        let mut store = ExecutionStore::with_capacity("s1".into(), None, 1024);

        // Tool 1 starts and completes with 600 bytes.
        let t1_start = json!({
            "type": "assistant",
            "message": { "content": [{ "type": "tool_use", "id": "t1", "name": "Bash", "input": { "command": "echo 1" } }] }
        });
        store.ingest(&t1_start, &[], 1, 100, 1);
        let t1_out = RawToolOutput {
            tool_use_id: "t1".into(),
            text: "a".repeat(600),
            exit_code: Some(0),
            is_error: false,
        };
        store.ingest(&json!({ "type": "user" }), &[t1_out], 2, 110, 1);
        assert_eq!(store.snapshot().total_output_bytes, 600);

        // Tool 2 starts and completes with 600 bytes -> total 1200 > 1024 -> t1 evicted FIFO.
        let t2_start = json!({
            "type": "assistant",
            "message": { "content": [{ "type": "tool_use", "id": "t2", "name": "Bash", "input": { "command": "echo 2" } }] }
        });
        store.ingest(&t2_start, &[], 3, 120, 1);
        let t2_out = RawToolOutput {
            tool_use_id: "t2".into(),
            text: "b".repeat(600),
            exit_code: Some(0),
            is_error: false,
        };
        let updates = store.ingest(&json!({ "type": "user" }), &[t2_out], 4, 130, 1);

        let snap = store.snapshot();
        assert!(snap.total_output_bytes <= 1024);
        assert_eq!(snap.total_output_bytes, 600);
        assert_eq!(snap.evicted_output_bytes, 600);
        assert!(snap.nodes[0].output_evicted);
        assert!(snap.nodes[0].output.is_empty());
        assert!(!snap.nodes[1].output_evicted);
        assert_eq!(snap.nodes[1].output.len(), 600);
        assert!(updates.iter().any(|u| matches!(
            u,
            ExecStreamUpdate::OutputEvicted { node_id, evicted_bytes: 600, .. } if node_id == "t1"
        )));
    }

    #[test]
    fn redacts_secrets_in_streamed_chunks_and_subagent_prose() {
        let mut store = ExecutionStore::new("s1".into(), None);
        let fake_token = format!("{}_{}", "ghp", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8");

        // Streamed command output delta containing a credential.
        let delta_line = json!({
            "type": "mavi_exec_output_delta",
            "tool_use_id": "cmd-1",
            "stream": "stdout",
            "delta": format!("AUTH={fake_token}\n")
        });
        let updates = store.ingest(&delta_line, &[], 10, 1000, 1);
        let snap = store.snapshot();
        assert!(!snap.nodes[0].output.contains(&fake_token));
        assert!(updates
            .iter()
            .all(|u| !serde_json::to_string(u).unwrap().contains(&fake_token)));

        // Subagent prose and thinking containing a credential.
        let task_start = json!({
            "type": "assistant",
            "message": { "content": [{ "type": "tool_use", "id": "task-1", "name": "Task", "input": { "description": "Audit auth" } }] }
        });
        store.ingest(&task_start, &[], 11, 1010, 1);

        let subagent_msg = json!({
            "type": "assistant",
            "parent_tool_use_id": "task-1",
            "message": {
                "content": [
                    { "type": "thinking", "thinking": format!("Checking token {fake_token}") },
                    { "type": "text", "text": format!("Found leaked key {fake_token}") }
                ]
            }
        });
        let prose_updates = store.ingest(&subagent_msg, &[], 12, 1020, 1);
        let snap = store.snapshot();
        let task_node = snap.nodes.iter().find(|n| n.id == "task-1").unwrap();
        assert_eq!(task_node.prose.len(), 2);
        assert!(!task_node.prose[0].text.contains(&fake_token));
        assert!(!task_node.prose[1].text.contains(&fake_token));
        assert!(prose_updates
            .iter()
            .all(|u| !serde_json::to_string(u).unwrap().contains(&fake_token)));
    }

    #[test]
    fn tracks_claude_and_codex_telemetry_and_subagent_hierarchy() {
        let mut store = ExecutionStore::new("s1".into(), Some("claude-opus-5-5".into()));

        store.ingest(
            &json!({
                "type": "autocompact_state",
                "value": { "enabled": true, "effective_window": 980000, "threshold": 901600 }
            }),
            &[],
            1,
            100,
            1,
        );
        store.ingest(
            &json!({
                "type": "result",
                "subtype": "success",
                "total_cost_usd": 0.23,
                "usage": {
                    "input_tokens": 6,
                    "cache_creation_input_tokens": 24430,
                    "cache_read_input_tokens": 133980,
                    "output_tokens": 317,
                    "output_tokens_details": { "thinking_tokens": 12 },
                    "iterations": [{ "input_tokens": 2, "cache_read_input_tokens": 53672, "cache_creation_input_tokens": 256 }]
                },
                "modelUsage": {
                    "claude-opus-5-5": { "contextWindow": 1000000, "thinkingTokens": 12 }
                }
            }),
            &[],
            2,
            200,
            1,
        );

        let snap = store.snapshot();
        assert_eq!(snap.context.effective_window, Some(980_000));
        assert_eq!(snap.context.autocompact_threshold, Some(901_600));
        assert_eq!(snap.context.context_used_tokens, 53_930);
        assert!(snap.context.cache_hit_ratio > 0.80);
        assert_eq!(snap.turns.len(), 1);
        assert_eq!(snap.turns[0].seq, 2);

        // Codex usage updates normalize into the same context telemetry shape.
        let mut codex_store = ExecutionStore::new("s2".into(), Some("gpt-5-codex".into()));
        codex_store.ingest(
            &json!({
                "type": "mavi_codex_usage",
                "cost_usd": 0.12,
                "token_usage": {
                    "modelContextWindow": 200000,
                    "total": { "inputTokens": 40000, "cachedInputTokens": 30000, "outputTokens": 1200, "reasoningOutputTokens": 400 },
                    "last": { "totalTokens": 41200 }
                }
            }),
            &[],
            5,
            300,
            1,
        );
        let csnap = codex_store.snapshot();
        assert_eq!(csnap.context.effective_window, Some(200_000));
        assert_eq!(csnap.context.context_used_tokens, 41_200);
        assert_eq!(csnap.context.thinking_tokens, 400);
        assert!((csnap.context.cost_usd - 0.12).abs() < 1e-9);
    }
}
