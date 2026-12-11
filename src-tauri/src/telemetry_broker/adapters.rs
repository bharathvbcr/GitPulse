//! Isolated vendor transcript & metadata adapters behind [`VendorTranscriptAdapter`].
//!
//! Each vendor parser translates its own log/metadata schema into normalized
//! [`BrokerEvent`] values. Malformed JSON, unexpected fields, or upstream schema
//! drift degrade gracefully to `"unknown"` or `None` without ever panicking or
//! crashing the broker.

use super::attribution::{normalize_rel_path, parse_unified_diff, BrokerFileDiff, BrokerHunk};
use super::{BrokerEvent, BrokerPlanStep, BrokerPlanUpdate, PlanStepStatus};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Hard cap on bytes read per incremental tail tick so large transcripts never
/// spike CPU or memory.
pub const MAX_TAIL_BYTES_PER_TICK: u64 = 256 * 1024;
/// Hard cap on lines parsed per incremental tail tick.
pub const MAX_TAIL_LINES_PER_TICK: usize = 512;

/// Isolated vendor log parser contract.
///
/// Implementations must be pure, panic-free, and degrade unknown schemas to
/// `"unknown"` turn states or `None`.
pub trait VendorTranscriptAdapter: Send + Sync {
    /// Canonical agent kind name (`"claude"`, `"codex"`, `"antigravity"`,
    /// `"cursor"`, `"devcouncil"`, `"manvi"`).
    fn kind(&self) -> &'static str;

    /// Parses one JSONL or structured log line into zero or more normalized
    /// [`BrokerEvent`] records.
    fn parse_line(&self, line: &str, now_ms: u64) -> Vec<BrokerEvent>;
}

/// Returns the built-in adapter for a canonical agent kind, if known.
pub fn adapter_for_kind(kind: &str) -> Option<Box<dyn VendorTranscriptAdapter>> {
    match kind.trim().to_ascii_lowercase().as_str() {
        "claude" => Some(Box::new(ClaudeAdapter)),
        "codex" => Some(Box::new(CodexAdapter)),
        "antigravity" => Some(Box::new(AntigravityAdapter)),
        "cursor" => Some(Box::new(CursorAdapter)),
        "devcouncil" => Some(Box::new(DevCouncilAdapter)),
        "manvi" => Some(Box::new(ManviAdapter)),
        _ => None,
    }
}

/// Normalizes any vendor status string into the broker's closed turn-state set:
/// `"working"`, `"needs_you"`, `"idle"`, `"done"`, or `"unknown"`.
pub fn normalize_turn_state(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "busy" | "working" | "running" | "in_progress" | "streaming" | "active" | "executing" => {
            "working"
        }
        "blocked" | "waiting" | "attention" | "permission" | "approval" | "needs_input"
        | "needs_you" | "paused" => "needs_you",
        "idle" | "ready" | "standby" => "idle",
        "done" | "finished" | "completed" | "stopped" | "exited" | "success" => "done",
        _ => "unknown",
    }
}

/// Normalizes a plan step status string into [`PlanStepStatus`].
pub fn normalize_plan_status(raw: &str) -> PlanStepStatus {
    match raw.trim().to_ascii_lowercase().as_str() {
        "completed" | "done" | "finished" | "passed" => PlanStepStatus::Completed,
        "in_progress" | "in-progress" | "active" | "working" | "running" => {
            PlanStepStatus::InProgress
        }
        _ => PlanStepStatus::Pending,
    }
}

fn str_field<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a str> {
    for key in keys {
        if let Some(s) = obj.get(*key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
    }
    None
}

fn u32_field(obj: &Value, keys: &[&str]) -> Option<u32> {
    for key in keys {
        if let Some(n) = obj.get(*key).and_then(Value::as_u64) {
            if let Ok(v) = u32::try_from(n) {
                return Some(v);
            }
        }
    }
    None
}

fn parse_plan_entries(entries: &[Value]) -> Vec<BrokerPlanStep> {
    let mut out = Vec::new();
    for (idx, item) in entries.iter().enumerate() {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let content = obj
            .get("content")
            .or_else(|| obj.get("step"))
            .or_else(|| obj.get("subject"))
            .or_else(|| obj.get("title"))
            .or_else(|| obj.get("text"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(content) = content else {
            continue;
        };
        let id = obj
            .get("id")
            .or_else(|| obj.get("taskId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("step-{}", idx + 1));
        let status = obj
            .get("status")
            .and_then(Value::as_str)
            .map(normalize_plan_status)
            .unwrap_or(PlanStepStatus::Pending);
        let active_form = obj
            .get("activeForm")
            .or_else(|| obj.get("active_form"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        out.push(BrokerPlanStep {
            id,
            content: content.to_owned(),
            status,
            active_form,
        });
    }
    out
}

fn parse_structured_patch_hunks(raw: &Value) -> Vec<BrokerHunk> {
    let Some(arr) = raw.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let old_start = item.get("oldStart").and_then(Value::as_u64).unwrap_or(0) as u32;
        let old_lines = item.get("oldLines").and_then(Value::as_u64).unwrap_or(0) as u32;
        let new_start = item.get("newStart").and_then(Value::as_u64).unwrap_or(0) as u32;
        let new_lines = item.get("newLines").and_then(Value::as_u64).unwrap_or(0) as u32;
        let lines: Vec<String> = item
            .get("lines")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        if !lines.is_empty() {
            out.push(BrokerHunk {
                old_start,
                old_lines,
                new_start,
                new_lines,
                lines,
            });
        }
    }
    out
}

/* ── 1. Claude Code Adapter ──────────────────────────────────────────────── */

pub struct ClaudeAdapter;

impl VendorTranscriptAdapter for ClaudeAdapter {
    fn kind(&self) -> &'static str {
        "claude"
    }

    fn parse_line(&self, line: &str, now_ms: u64) -> Vec<BrokerEvent> {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let session_id = str_field(&v, &["sessionId", "session_id"]).map(str::to_owned);
        let cwd = str_field(&v, &["cwd", "worktree", "worktree_path"]).map(str::to_owned);
        let pid = u32_field(&v, &["pid"]);

        if session_id.is_some() || cwd.is_some() || pid.is_some() {
            let status = str_field(&v, &["status", "state"])
                .map(normalize_turn_state)
                .map(str::to_owned);
            out.push(BrokerEvent::SessionMeta {
                kind: "claude".into(),
                pid,
                session_id: session_id.clone(),
                cwd: cwd.clone(),
                entrypoint: str_field(&v, &["entrypoint"]).map(str::to_owned),
                state: status,
                at_ms: now_ms,
            });
        }

        let line_type = v.get("type").and_then(Value::as_str).unwrap_or_default();
        match line_type {
            "assistant" => {
                if let Some(blocks) = v.pointer("/message/content").and_then(Value::as_array) {
                    for block in blocks {
                        if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                            continue;
                        }
                        let name = block
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let input = block.get("input").unwrap_or(&Value::Null);
                        match name {
                            "TodoWrite" => {
                                if let Some(todos) = input.get("todos").and_then(Value::as_array) {
                                    let steps = parse_plan_entries(todos);
                                    out.push(BrokerEvent::Plan {
                                        kind: "claude".into(),
                                        pid,
                                        session_id: session_id.clone(),
                                        cwd: cwd.clone(),
                                        update: BrokerPlanUpdate::Replace(steps),
                                        at_ms: now_ms,
                                    });
                                }
                            }
                            "TaskCreate" => {
                                if let Some(subject) = str_field(input, &["subject", "content"]) {
                                    let id = str_field(input, &["taskId", "id"])
                                        .or_else(|| block.get("id").and_then(Value::as_str))
                                        .unwrap_or("task")
                                        .to_owned();
                                    out.push(BrokerEvent::Plan {
                                        kind: "claude".into(),
                                        pid,
                                        session_id: session_id.clone(),
                                        cwd: cwd.clone(),
                                        update: BrokerPlanUpdate::Upsert(BrokerPlanStep {
                                            id,
                                            content: subject.to_owned(),
                                            status: PlanStepStatus::Pending,
                                            active_form: str_field(input, &["activeForm"])
                                                .map(str::to_owned),
                                        }),
                                        at_ms: now_ms,
                                    });
                                }
                            }
                            "TaskUpdate" => {
                                if let Some(task_id) = str_field(input, &["taskId", "id"]) {
                                    let status =
                                        str_field(input, &["status"]).map(normalize_plan_status);
                                    let subject = str_field(input, &["subject", "content"])
                                        .map(str::to_owned);
                                    let active_form =
                                        str_field(input, &["activeForm"]).map(str::to_owned);
                                    out.push(BrokerEvent::Plan {
                                        kind: "claude".into(),
                                        pid,
                                        session_id: session_id.clone(),
                                        cwd: cwd.clone(),
                                        update: BrokerPlanUpdate::Patch {
                                            id: task_id.to_owned(),
                                            content: subject,
                                            status,
                                            active_form,
                                        },
                                        at_ms: now_ms,
                                    });
                                }
                            }
                            _ => {}
                        }
                    }
                }
                out.push(BrokerEvent::TurnState {
                    kind: "claude".into(),
                    pid,
                    session_id,
                    cwd,
                    state: "working".into(),
                    at_ms: now_ms,
                });
            }
            "user" => {
                if let Some(meta) = v.get("tool_use_result").or_else(|| v.get("toolUseResult")) {
                    let hunks = meta
                        .get("structuredPatch")
                        .map(parse_structured_patch_hunks)
                        .unwrap_or_default();
                    let file_path =
                        str_field(meta, &["filePath", "file_path", "path"]).map(normalize_rel_path);
                    if let Some(path) = file_path {
                        let (mut added, mut removed) = (0u32, 0u32);
                        for h in &hunks {
                            for l in &h.lines {
                                if l.starts_with('+') {
                                    added = added.saturating_add(1);
                                } else if l.starts_with('-') {
                                    removed = removed.saturating_add(1);
                                }
                            }
                        }
                        out.push(BrokerEvent::FileDiffs {
                            kind: "claude".into(),
                            pid,
                            session_id,
                            cwd,
                            diffs: vec![BrokerFileDiff {
                                path,
                                added,
                                removed,
                                binary: false,
                                hunks,
                                updated_at_ms: now_ms,
                                source: "transcript".into(),
                            }],
                            at_ms: now_ms,
                        });
                    }
                }
            }
            "control_request" => {
                out.push(BrokerEvent::TurnState {
                    kind: "claude".into(),
                    pid,
                    session_id,
                    cwd,
                    state: "needs_you".into(),
                    at_ms: now_ms,
                });
            }
            "result" => {
                out.push(BrokerEvent::TurnState {
                    kind: "claude".into(),
                    pid,
                    session_id,
                    cwd,
                    state: "idle".into(),
                    at_ms: now_ms,
                });
            }
            _ => {}
        }

        out
    }
}

/* ── 2. Codex Adapter (~/.codex/sessions & app-server) ──────────────────── */

pub struct CodexAdapter;

impl VendorTranscriptAdapter for CodexAdapter {
    fn kind(&self) -> &'static str {
        "codex"
    }

    fn parse_line(&self, line: &str, now_ms: u64) -> Vec<BrokerEvent> {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let payload = v.get("payload").unwrap_or(&v);
        let session_id = str_field(&v, &["session_id", "sessionId", "thread_id", "threadId"])
            .or_else(|| str_field(payload, &["id", "session_id", "sessionId", "thread_id"]))
            .map(str::to_owned);
        let cwd = str_field(&v, &["cwd", "worktree", "worktree_path"])
            .or_else(|| str_field(payload, &["cwd", "workdir"]))
            .map(str::to_owned);
        let pid = u32_field(&v, &["pid"]).or_else(|| u32_field(payload, &["pid"]));

        let record_type = v
            .get("type")
            .or_else(|| v.get("method"))
            .and_then(Value::as_str)
            .unwrap_or_default();

        match record_type {
            "session_meta" => {
                out.push(BrokerEvent::SessionMeta {
                    kind: "codex".into(),
                    pid,
                    session_id,
                    cwd,
                    entrypoint: str_field(payload, &["originator", "source", "entrypoint"])
                        .map(str::to_owned)
                        .or_else(|| Some("external-cli".into())),
                    state: Some("working".into()),
                    at_ms: now_ms,
                });
            }
            "turn/started" | "mavi_codex_turn_started" | "task_started" => {
                out.push(BrokerEvent::TurnState {
                    kind: "codex".into(),
                    pid,
                    session_id,
                    cwd,
                    state: "working".into(),
                    at_ms: now_ms,
                });
            }
            "turn/completed" | "result" | "task_complete" => {
                out.push(BrokerEvent::TurnState {
                    kind: "codex".into(),
                    pid,
                    session_id,
                    cwd,
                    state: "idle".into(),
                    at_ms: now_ms,
                });
            }
            "turn/plan/updated"
            | "codex/event/plan_update"
            | "mavi_codex_plan"
            | "mavi_plan_snapshot"
            | "plan_update" => {
                let entries = v
                    .get("entries")
                    .or_else(|| v.get("plan"))
                    .or_else(|| payload.get("plan"))
                    .or_else(|| payload.get("entries"))
                    .and_then(Value::as_array)
                    .map(|a| parse_plan_entries(a))
                    .unwrap_or_default();
                out.push(BrokerEvent::Plan {
                    kind: "codex".into(),
                    pid,
                    session_id,
                    cwd,
                    update: BrokerPlanUpdate::Replace(entries),
                    at_ms: now_ms,
                });
            }
            "mavi_codex_diff" | "turn/diff/updated" => {
                let diff_text = str_field(&v, &["diff"])
                    .or_else(|| str_field(payload, &["diff", "unified_diff"]))
                    .unwrap_or_default();
                let files: Vec<String> = v
                    .get("files")
                    .or_else(|| payload.get("files"))
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(normalize_rel_path)
                    .collect();
                let diffs = parse_unified_diff(diff_text, &files, now_ms, "transcript");
                if !diffs.is_empty() {
                    out.push(BrokerEvent::FileDiffs {
                        kind: "codex".into(),
                        pid,
                        session_id,
                        cwd,
                        diffs,
                        at_ms: now_ms,
                    });
                }
            }
            "event_msg" => {
                let sub = payload
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match sub {
                    "plan_update" => {
                        if let Some(plan) = payload.get("plan").and_then(Value::as_array) {
                            out.push(BrokerEvent::Plan {
                                kind: "codex".into(),
                                pid,
                                session_id,
                                cwd,
                                update: BrokerPlanUpdate::Replace(parse_plan_entries(plan)),
                                at_ms: now_ms,
                            });
                        }
                    }
                    "agent_message" | "agent_reasoning" => {
                        out.push(BrokerEvent::TurnState {
                            kind: "codex".into(),
                            pid,
                            session_id,
                            cwd,
                            state: "working".into(),
                            at_ms: now_ms,
                        });
                    }
                    "turn_aborted" | "task_complete" => {
                        out.push(BrokerEvent::TurnState {
                            kind: "codex".into(),
                            pid,
                            session_id,
                            cwd,
                            state: "idle".into(),
                            at_ms: now_ms,
                        });
                    }
                    _ => {
                        if session_id.is_some() || cwd.is_some() {
                            out.push(BrokerEvent::TurnState {
                                kind: "codex".into(),
                                pid,
                                session_id,
                                cwd,
                                state: "unknown".into(),
                                at_ms: now_ms,
                            });
                        }
                    }
                }
            }
            _ => {
                if let Some(status_raw) = str_field(&v, &["status", "state"]) {
                    out.push(BrokerEvent::TurnState {
                        kind: "codex".into(),
                        pid,
                        session_id,
                        cwd,
                        state: normalize_turn_state(status_raw).into(),
                        at_ms: now_ms,
                    });
                } else if session_id.is_some() || cwd.is_some() {
                    out.push(BrokerEvent::SessionMeta {
                        kind: "codex".into(),
                        pid,
                        session_id,
                        cwd,
                        entrypoint: None,
                        state: Some("unknown".into()),
                        at_ms: now_ms,
                    });
                }
            }
        }
        out
    }
}

/* ── 3. Antigravity Adapter (peers.json / session logs) ─────────────────── */

pub struct AntigravityAdapter;

impl VendorTranscriptAdapter for AntigravityAdapter {
    fn kind(&self) -> &'static str {
        "antigravity"
    }

    fn parse_line(&self, line: &str, now_ms: u64) -> Vec<BrokerEvent> {
        parse_generic_vendor_line("antigravity", line, now_ms)
    }
}

/* ── 4. Cursor Adapter ──────────────────────────────────────────────────── */

pub struct CursorAdapter;

impl VendorTranscriptAdapter for CursorAdapter {
    fn kind(&self) -> &'static str {
        "cursor"
    }

    fn parse_line(&self, line: &str, now_ms: u64) -> Vec<BrokerEvent> {
        parse_generic_vendor_line("cursor", line, now_ms)
    }
}

/* ── 5. DevCouncil Adapter ──────────────────────────────────────────────── */

pub struct DevCouncilAdapter;

impl VendorTranscriptAdapter for DevCouncilAdapter {
    fn kind(&self) -> &'static str {
        "devcouncil"
    }

    fn parse_line(&self, line: &str, now_ms: u64) -> Vec<BrokerEvent> {
        parse_generic_vendor_line("devcouncil", line, now_ms)
    }
}

/* ── 6. Manvi / ACP Adapter ─────────────────────────────────────────────── */

pub struct ManviAdapter;

impl VendorTranscriptAdapter for ManviAdapter {
    fn kind(&self) -> &'static str {
        "manvi"
    }

    fn parse_line(&self, line: &str, now_ms: u64) -> Vec<BrokerEvent> {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        if v.get("type").and_then(Value::as_str) == Some("mavi_acp_plan") {
            let entries = v
                .get("entries")
                .and_then(Value::as_array)
                .map(|a| parse_plan_entries(a))
                .unwrap_or_default();
            return vec![BrokerEvent::Plan {
                kind: "manvi".into(),
                pid: u32_field(&v, &["pid"]),
                session_id: str_field(&v, &["session_id", "sessionId", "conversation_id"])
                    .map(str::to_owned),
                cwd: str_field(&v, &["cwd", "worktree", "worktree_path"]).map(str::to_owned),
                update: BrokerPlanUpdate::Replace(entries),
                at_ms: now_ms,
            }];
        }
        parse_generic_vendor_line("manvi", line, now_ms)
    }
}

/// Shared structured parser for Antigravity, Cursor, DevCouncil, and Manvi logs.
///
/// Degrades unknown status fields to `"unknown"` and ignores unrecognized fields.
fn parse_generic_vendor_line(kind: &'static str, line: &str, now_ms: u64) -> Vec<BrokerEvent> {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let session_id = str_field(
        &v,
        &[
            "session_id",
            "sessionId",
            "conversationId",
            "conversation_id",
            "composerId",
            "run_id",
        ],
    )
    .map(str::to_owned);
    let cwd = str_field(
        &v,
        &["cwd", "worktree", "worktree_path", "workspace", "root"],
    )
    .map(str::to_owned);
    let pid = u32_field(&v, &["pid"]);
    let entrypoint = str_field(&v, &["entrypoint", "surface", "origin"]).map(str::to_owned);
    let state =
        str_field(&v, &["status", "state", "phase"]).map(|s| normalize_turn_state(s).to_owned());

    if session_id.is_some() || cwd.is_some() || pid.is_some() || state.is_some() {
        out.push(BrokerEvent::SessionMeta {
            kind: kind.into(),
            pid,
            session_id: session_id.clone(),
            cwd: cwd.clone(),
            entrypoint,
            state: state.or_else(|| Some("unknown".into())),
            at_ms: now_ms,
        });
    }

    if let Some(entries) = v
        .get("plan")
        .or_else(|| v.get("entries"))
        .or_else(|| v.get("todos"))
        .or_else(|| v.get("steps"))
        .and_then(Value::as_array)
    {
        let steps = parse_plan_entries(entries);
        if !steps.is_empty() {
            out.push(BrokerEvent::Plan {
                kind: kind.into(),
                pid,
                session_id: session_id.clone(),
                cwd: cwd.clone(),
                update: BrokerPlanUpdate::Replace(steps),
                at_ms: now_ms,
            });
        }
    }

    if let Some(diff_text) = str_field(&v, &["diff", "patch", "unified_diff"]) {
        let files: Vec<String> = v
            .get("files")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(normalize_rel_path)
            .collect();
        let diffs = parse_unified_diff(diff_text, &files, now_ms, "transcript");
        if !diffs.is_empty() {
            out.push(BrokerEvent::FileDiffs {
                kind: kind.into(),
                pid,
                session_id,
                cwd,
                diffs,
                at_ms: now_ms,
            });
        }
    }

    out
}

/// Bounded incremental file tailer that tracks byte offsets per transcript path.
#[derive(Default)]
pub struct TranscriptTailer {
    offsets: HashMap<PathBuf, u64>,
}

impl TranscriptTailer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads newly appended lines from `path` up to [`MAX_TAIL_BYTES_PER_TICK`]
    /// and [`MAX_TAIL_LINES_PER_TICK`], parsing them with `adapter`.
    pub fn tail_file(
        &mut self,
        path: &Path,
        adapter: &dyn VendorTranscriptAdapter,
        now_ms: u64,
    ) -> Vec<BrokerEvent> {
        let Ok(meta) = std::fs::metadata(path) else {
            return Vec::new();
        };
        let file_len = meta.len();
        let mut offset = self.offsets.get(path).copied().unwrap_or(0);
        if file_len < offset {
            // File was truncated or rotated; restart from 0.
            offset = 0;
        }
        if file_len == offset {
            return Vec::new();
        }
        let Ok(mut file) = File::open(path) else {
            return Vec::new();
        };
        if file.seek(SeekFrom::Start(offset)).is_err() {
            return Vec::new();
        }
        let mut reader = BufReader::new(file);
        let mut events = Vec::new();
        let mut bytes_read: u64 = 0;
        let mut lines_read: usize = 0;
        let mut line = String::new();

        while lines_read < MAX_TAIL_LINES_PER_TICK && bytes_read < MAX_TAIL_BYTES_PER_TICK {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(n) => {
                    bytes_read = bytes_read.saturating_add(n as u64);
                    lines_read += 1;
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        events.extend(adapter.parse_line(trimmed, now_ms));
                    }
                }
                Err(_) => break,
            }
        }

        self.offsets
            .insert(path.to_path_buf(), offset.saturating_add(bytes_read));
        events
    }
}
