// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a campaign step ran on and what its agent did, kept in the campaign's
//! own record: the prompt it was sent, its inputs, its tool calls with measured
//! times, its reply and the stage it failed at.
//!
//! Every text is redacted first and cut after, and every cut is recorded. What
//! was not seen is named in [`NodeEvidence::gaps`], or missing from the inputs.

#![cfg_attr(not(any(feature = "gui", test)), allow(dead_code))]

use super::dag::{CampaignDagSupervisor, NodeStatus};
use super::runner::{CampaignAgentRun, ReplyCollector};
use crate::delegation::bounded;
use crate::engine::campaign_formal::{hex_sha256, sha256_digest};
use crate::fs_entry::{read_bounded_nofollow, BoundedRead};
use crate::ledger::redact::full_report;
use crate::ledger::{ActorKind, Draft, Outcome};
use crate::trace::digest::TraceKey;
use crate::trace::inputs::{InputKind, InputSet};
use crate::trace::links::{self, Link, LinkKind};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::Path;

/// Version of [`NodeEvidence`]. Fields are only added.
pub const EVIDENCE_SCHEMA: u32 = 1;
pub const MAX_PROMPT_BYTES: usize = 32 * 1024;
pub const MAX_REPLY_BYTES: usize = 32 * 1024;
/// Most bytes kept of one tool call's arguments, and of its error.
pub const MAX_CALL_TEXT_BYTES: usize = 512;
/// Of more calls than these two together, the ones in the middle are counted and
/// not kept: a step's first calls show its plan, its last ones its failure.
pub const FIRST_CALLS: usize = 64;
pub const LAST_CALLS: usize = 192;
/// Most bytes of a name or an id.
const MAX_NAME_BYTES: usize = 160;
/// Largest memory file that is read.
const MAX_MEMORY_BYTES: usize = 1024 * 1024;
/// The files at the top of the worktree that count as the step's memory.
const MEMORY_FILES: [&str; 3] = ["CLAUDE.md", "CLAUDE.local.md", "AGENTS.md"];
/// The ledger's action for a step that is over.
pub const STEP_ACTION: &str = "campaign.step";

/// The member of a prepared `init` line that holds [`tool_names_digest`].
pub(crate) const TOOL_NAMES_KEY: &str = "tool_names_digest";

/// A digest of the names in an `init` line's `tools`, in any order. The list
/// itself is dropped from the timeline for its size.
pub(crate) fn tool_names_digest(tools: &[Value]) -> String {
    let mut names: Vec<&str> = tools.iter().filter_map(Value::as_str).collect();
    names.sort_unstable();
    hex_sha256(&sha256_digest(&[json!(names).to_string().as_bytes()]))
}

/// Where a step failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureStage {
    /// Its branch or worktree could not be made or recorded.
    Worktree,
    /// Git is set to run a program here that an agent could change.
    ProgramRefusal,
    /// The agent could not be started or given its prompt.
    Launch,
    /// The agent's turn failed, or the agent ended in it.
    Turn,
    /// It ran past the time limit.
    Timeout,
    /// A person cancelled it.
    Cancelled,
    /// Waylode quit while the agent was running.
    Interrupted,
    /// The agent could not be shown to have ended.
    StillRunning,
    /// Its worktree was not as it had to be when the agent was done.
    SettledLane,
    /// The verifier rejected the commit.
    VerdictFail,
    /// The verifier's reply held no verdict that could be read.
    VerdictUnreadable,
    /// The author changed nothing.
    NoChange,
    /// Its work could not be committed.
    Commit,
    /// One that a later version added.
    #[serde(other)]
    Other,
}

impl FailureStage {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Worktree => "worktree",
            Self::ProgramRefusal => "program_refusal",
            Self::Launch => "launch",
            Self::Turn => "turn",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
            Self::StillRunning => "still_running",
            Self::SettledLane => "settled_lane",
            Self::VerdictFail => "verdict_fail",
            Self::VerdictUnreadable => "verdict_unreadable",
            Self::NoChange => "no_change",
            Self::Commit => "commit",
            Self::Other => "other",
        }
    }

    pub(super) fn because(self, message: impl Into<String>) -> StepFailure {
        StepFailure {
            stage: self,
            message: message.into(),
        }
    }
}

/// Why a step did not pass: where, and in words for the person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepFailure {
    pub stage: FailureStage,
    pub message: String,
}

/// How a tool call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallOutcome {
    Ok,
    Failed,
    /// No result was seen before the agent was stopped or ended.
    Unfinished,
    /// It ended, and the host did not say how.
    #[serde(other)]
    Unknown,
}

impl ToolCallOutcome {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Failed => "failed",
            Self::Unfinished => "unfinished",
            Self::Unknown => "unknown",
        }
    }
}

/// One tool call of a step's agent, or of a subagent of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeToolCall {
    /// From 1, in the order the calls were made, counting those not kept.
    pub seq: u64,
    /// The host's id for the call; empty when it gave none.
    #[serde(default)]
    pub id: String,
    pub tool: String,
    /// Its arguments as JSON, redacted and cut.
    #[serde(default)]
    pub args: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub args_truncated: bool,
    pub outcome: ToolCallOutcome,
    /// What a failed call answered, redacted and cut.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// When this host saw the call.
    #[serde(default)]
    pub started_at_ms: u64,
    /// From the call to its result as this host saw them, any wait for a
    /// permission or a gate included. None for a call with no end seen, or no
    /// beginning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub subagent: bool,
}

/// What a campaign keeps about one step that this version or a later one ran.
/// A step run by an earlier version has none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeEvidence {
    pub schema: u32,
    /// The prompt Waylode wrote for the agent, redacted and cut. Written before
    /// the agent starts; none when it got no further than that.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub prompt_truncated: bool,
    /// The commit its worktree started at.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_commit: Option<String>,
    /// [`InputSet::to_json`]. Its prompt digest is of the whole prompt as sent.
    #[serde(skip_serializing_if = "Value::is_null")]
    pub inputs: Value,
    /// The agent's own id for its session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The agent is over, and what it was seen doing is below.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub trace_recorded: bool,
    /// The agent's last reply, redacted and cut in the middle.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reply_truncated: bool,
    /// Its turn did not end well, so the reply is the last thing it said.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reply_partial: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<NodeToolCall>,
    /// Calls between the first and the last ones that were not kept.
    #[serde(skip_serializing_if = "is_zero")]
    pub tools_dropped: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_stage: Option<FailureStage>,
    /// Replacements the redaction of these texts made.
    #[serde(skip_serializing_if = "is_zero")]
    pub redactions: u64,
    /// What could not be seen or kept.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gaps: Vec<String>,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// `text` without control characters, redacted, then cut to `max` bytes; whether
/// it was cut, and how much was redacted.
fn kept(text: &str, max: usize) -> (String, bool, u64) {
    let plain: String = text
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    let report = full_report(&plain);
    let (text, cut) = bounded(&report.text, max);
    (text, cut, report.spans as u64)
}

/// An id or name from a host, kept short enough to store and compare.
fn name_of(value: Option<&Value>) -> String {
    let text = value.and_then(Value::as_str).unwrap_or_default();
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    let mut end = text.len().min(MAX_NAME_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// The memory files at the top of `lane`, as chunks to digest. None of them is a
/// fact too. One that cannot be read makes the whole unknown.
fn memory_chunks(lane: &Path) -> Result<Vec<Vec<u8>>, String> {
    let mut chunks = Vec::new();
    for name in MEMORY_FILES {
        let path = lane.join(name);
        let (how, content) = match read_bounded_nofollow(&path, MAX_MEMORY_BYTES) {
            Ok(bytes) => ("file", bytes),
            Err(BoundedRead::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => continue,
            // A link to one of the others says nothing that is not read anyway.
            Err(why) => match std::fs::read_link(&path) {
                Ok(target) if MEMORY_FILES.iter().any(|f| target == Path::new(f)) => {
                    ("link", target.to_string_lossy().into_owned().into_bytes())
                }
                _ => return Err(format!("{name}: {why}")),
            },
        };
        chunks.extend([name.as_bytes().to_vec(), how.as_bytes().to_vec(), content]);
    }
    Ok(chunks)
}

impl NodeEvidence {
    pub(super) fn begun() -> Self {
        Self {
            schema: EVIDENCE_SCHEMA,
            ..Self::default()
        }
    }

    /// What is known before the agent starts. `lane` is read, so the caller has
    /// checked that Git runs nothing of it.
    pub(super) fn before_launch(
        key: Option<&TraceKey>,
        lane: &Path,
        prompt: &str,
        input_commit: &str,
    ) -> Self {
        let mut evidence = Self::begun();
        let mut inputs = InputSet::default();
        inputs.plain(InputKind::CodeState, input_commit);
        if let Some(key) = key {
            inputs.digest(key, InputKind::Prompt, &[prompt.as_bytes()]);
            match memory_chunks(lane) {
                Ok(chunks) => {
                    let chunks: Vec<&[u8]> = chunks.iter().map(Vec::as_slice).collect();
                    inputs.digest(key, InputKind::Memory, &chunks);
                    evidence.gaps.push(format!(
                        "memory is a digest of {} at the top of the worktree, not of files they import or the person's own memory.",
                        MEMORY_FILES.join(", ")
                    ));
                }
                Err(why) => evidence.gaps.push(format!(
                    "memory was not digested, because a file of it couldn't be read ({why})."
                )),
            }
        } else {
            evidence.gaps.push(
                "The prompt, memory and tools have no digest: this clone's digest key couldn't be read or made."
                    .to_string(),
            );
        }
        evidence.inputs = inputs.to_json();
        evidence.input_commit = Some(input_commit.to_string());
        let (text, cut, hits) = kept(prompt, MAX_PROMPT_BYTES);
        evidence.prompt = Some(text);
        evidence.prompt_truncated = cut;
        evidence.redactions = hits;
        evidence
    }

    /// Adds what was seen of the agent, however it ended.
    pub(super) fn add_run(&mut self, key: Option<&TraceKey>, run: &CampaignAgentRun) {
        let trace = &run.trace;
        let mut seen = InputSet::default();
        if let Some(model) = &trace.model {
            seen.plain(InputKind::Model, model);
        }
        if let Some(mode) = &trace.permission_mode {
            seen.plain(InputKind::PermissionMode, mode);
        }
        if let (Some(key), Some(names)) = (key, &trace.tool_names) {
            seen.digest(key, InputKind::ToolSchema, &[names.as_bytes()]);
            self.gaps.push(
                "tool_schema is a digest of the tool names, not schemas: a changed description or parameter does not show."
                    .to_string(),
            );
        }
        let mut inputs = InputSet::from_json(&self.inputs);
        inputs.update(&seen);
        self.inputs = inputs.to_json();
        self.session_id.clone_from(&trace.session_id);

        let (said, partial) = match &run.reply {
            Ok(reply) => (reply, false),
            Err(_) => (&trace.reply, true),
        };
        if !said.trim().is_empty() {
            let (text, cut, hits) = kept(said, MAX_REPLY_BYTES);
            self.reply = Some(text);
            self.reply_truncated = cut;
            self.reply_partial = partial;
            self.redactions += hits;
        }
        self.tools.clone_from(&trace.calls);
        self.tools_dropped = trace.calls_dropped;
        self.redactions += trace.redactions;
        if trace.lines_unread > 0 {
            self.gaps.push(format!(
                "{} of the agent's lines were too long or couldn't be redacted, so tool calls or results in them are missing.",
                trace.lines_unread
            ));
        }
        self.trace_recorded = true;
    }

    /// The same without its texts and calls, for a record that has no room left.
    pub(super) fn without_texts(&self, why: &str) -> Self {
        let mut slim = Self {
            prompt: None,
            reply: None,
            tools: Vec::new(),
            tools_dropped: self.tools_dropped.saturating_add(self.tools.len() as u64),
            ..self.clone()
        };
        slim.gaps.push(format!(
            "The prompt, reply and tool calls were not kept: {}",
            bounded(why, MAX_CALL_TEXT_BYTES).0
        ));
        slim
    }
}

/// What was seen of one agent, whatever became of its turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentTrace {
    pub session_id: Option<String>,
    pub model: Option<String>,
    pub permission_mode: Option<String>,
    /// A digest of the names of the tools the agent said it had.
    pub tool_names: Option<String>,
    /// The last thing it said, also when its turn did not end.
    pub reply: String,
    pub calls: Vec<NodeToolCall>,
    pub calls_dropped: u64,
    /// Lines that Waylode replaced by a marker, and that may have held calls.
    pub lines_unread: u64,
    pub redactions: u64,
}

/// Gathers an [`AgentTrace`] from a session's events, in bounded memory.
#[derive(Debug)]
pub struct TraceCollector {
    reply: ReplyCollector,
    first: Vec<NodeToolCall>,
    last: VecDeque<NodeToolCall>,
    seq: u64,
    dropped: u64,
    unread: u64,
    redactions: u64,
    /// What the agent said of itself in its first `init` line.
    session_id: Option<String>,
    model: Option<String>,
    permission_mode: Option<String>,
    tool_names: Option<String>,
    began: bool,
    /// The same as Waylode's own status has it, for what the agent left out.
    status: [Option<String>; 3],
    /// Whether a result that carries no `is_error` is a good one. Anthropic's
    /// API says so; the Codex bridge leaves it out where it does not know.
    silent_is_ok: bool,
}

impl TraceCollector {
    #[must_use]
    pub fn new(silent_is_ok: bool) -> Self {
        Self {
            reply: ReplyCollector::default(),
            first: Vec::new(),
            last: VecDeque::new(),
            seq: 0,
            dropped: 0,
            unread: 0,
            redactions: 0,
            session_id: None,
            model: None,
            permission_mode: None,
            tool_names: None,
            began: false,
            status: [None, None, None],
            silent_is_ok,
        }
    }

    /// One line of the session's timeline, received at `at_ms`.
    pub fn feed(&mut self, line: &str, at_ms: u64) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return;
        };
        self.reply.read(&value);
        let kind = value.get("type").and_then(Value::as_str);
        let blocks = || {
            value
                .pointer("/message/content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        };
        match kind {
            Some("system") if value.get("subtype").and_then(Value::as_str) == Some("init") => {
                // Later ones repeat it, with less in them.
                if !std::mem::replace(&mut self.began, true) {
                    let text = |key| Some(name_of(value.get(key))).filter(|t| !t.is_empty());
                    self.session_id = text("session_id");
                    self.model = text("model");
                    self.permission_mode = text("permissionMode");
                    self.tool_names = text(TOOL_NAMES_KEY);
                }
            }
            Some("assistant") => {
                let subagent = value
                    .get("parent_tool_use_id")
                    .is_some_and(|parent| !parent.is_null());
                for block in blocks().filter(|b| b["type"] == "tool_use") {
                    self.call(block, subagent, at_ms);
                }
            }
            Some("user") => {
                for block in blocks().filter(|b| b["type"] == "tool_result") {
                    self.result(block, at_ms);
                }
            }
            Some("mavi_truncated" | "mavi_redacted")
                if value["original_type"] != "stream_event" =>
            {
                self.unread += 1;
            }
            _ => {}
        }
    }

    /// The session's status, as Waylode tells it.
    pub fn status(&mut self, status: &Value) {
        for (seen, key) in self
            .status
            .iter_mut()
            .zip(["conversation_id", "model", "mode"])
        {
            let text = name_of(status.get(key));
            if seen.is_none() && !text.is_empty() {
                *seen = Some(text);
            }
        }
    }

    fn open_call(&mut self, id: &str) -> Option<&mut NodeToolCall> {
        self.first
            .iter_mut()
            .chain(self.last.iter_mut())
            .rev()
            .find(|call| {
                !id.is_empty() && call.id == id && call.outcome == ToolCallOutcome::Unfinished
            })
    }

    fn call(&mut self, block: &Value, subagent: bool, at_ms: u64) {
        let id = name_of(block.get("id"));
        let input = block.get("input").unwrap_or(&Value::Null);
        // The Codex bridge says that a file change is done by a second call, or
        // by the only one, which alone names both; it does not say how it went.
        let done = input.get("files").is_some() && input.get("file_path").is_some();
        if let Some(open) = self.open_call(&id) {
            if done {
                open.outcome = ToolCallOutcome::Unknown;
                open.latency_ms = at_ms.checked_sub(open.started_at_ms);
            }
            return;
        }
        let (args, args_truncated, hits) = kept(&input.to_string(), MAX_CALL_TEXT_BYTES);
        let (tool, _, _) = kept(&name_of(block.get("name")), MAX_NAME_BYTES);
        self.redactions += hits;
        self.seq += 1;
        let call = NodeToolCall {
            seq: self.seq,
            outcome: if done || id.is_empty() {
                ToolCallOutcome::Unknown
            } else {
                ToolCallOutcome::Unfinished
            },
            id,
            tool,
            args,
            args_truncated,
            error: None,
            started_at_ms: at_ms,
            latency_ms: None,
            subagent,
        };
        if self.first.len() < FIRST_CALLS {
            self.first.push(call);
            return;
        }
        self.last.push_back(call);
        if self.last.len() > LAST_CALLS {
            self.last.pop_front();
            self.dropped += 1;
        }
    }

    fn result(&mut self, block: &Value, at_ms: u64) {
        let id = name_of(block.get("tool_use_id"));
        let silent_is_ok = self.silent_is_ok;
        let Some(open) = self.open_call(&id) else {
            return;
        };
        open.latency_ms = at_ms.checked_sub(open.started_at_ms);
        open.outcome = match block.get("is_error").and_then(Value::as_bool) {
            Some(true) => ToolCallOutcome::Failed,
            Some(false) => ToolCallOutcome::Ok,
            None if silent_is_ok => ToolCallOutcome::Ok,
            None => ToolCallOutcome::Unknown,
        };
        if open.outcome == ToolCallOutcome::Failed {
            let said = match block.get("content") {
                Some(Value::String(text)) => text.clone(),
                Some(Value::Array(parts)) => parts
                    .iter()
                    .filter_map(|part| part.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n"),
                _ => String::new(),
            };
            let (text, _, hits) = kept(&said, MAX_CALL_TEXT_BYTES);
            open.error = Some(text).filter(|text| !text.is_empty());
            self.redactions += hits;
        }
    }

    /// The agent's last reply, as it said it.
    #[must_use]
    pub fn reply(&self) -> String {
        self.reply.reply()
    }

    /// What was seen so far.
    #[must_use]
    pub fn trace(&self) -> AgentTrace {
        let [session_id, model, mode] = &self.status;
        AgentTrace {
            session_id: self.session_id.as_ref().or(session_id.as_ref()).cloned(),
            model: self.model.as_ref().or(model.as_ref()).cloned(),
            permission_mode: self.permission_mode.as_ref().or(mode.as_ref()).cloned(),
            tool_names: self.tool_names.clone(),
            reply: self.reply.reply(),
            calls: self.first.iter().chain(&self.last).cloned().collect(),
            calls_dropped: self.dropped,
            lines_unread: self.unread,
            redactions: self.redactions,
        }
    }
}

/// The ledger's row for the step at `index`, which is over: ids, digests and the
/// stage it failed at, and none of its texts.
pub(super) fn step_draft(sup: &CampaignDagSupervisor, index: usize) -> Option<Draft> {
    let node = sup.dag.nodes.get(index)?;
    let evidence = sup.node_evidence(&node.id);
    let inputs = evidence.map_or(Value::Null, |e| e.inputs.clone());
    let mut detail = json!({
        "campaign_id": sup.dag.id,
        "node_id": node.id,
        // A step that was cancelled before it kept any evidence did not fail either.
        "failure_stage": if node.status == NodeStatus::Cancelled {
            Some(FailureStage::Cancelled)
        } else {
            evidence.and_then(|e| e.failure_stage)
        },
        "session_id": evidence.and_then(|e| e.session_id.as_deref()),
        "inputs": InputSet::from_json(&inputs).to_json(),
    });
    let step = |id: &str| format!("{}/{id}", sup.dag.id);
    let causes: Vec<Link> = node
        .depends_on
        .iter()
        .filter_map(|id| Link::new(LinkKind::CampaignNode, &step(id)))
        .collect();
    links::attach(&mut detail, &causes);
    Some(Draft {
        repo_path: sup.dag.repo_path.clone(),
        worktree_path: node.worktree_path.clone(),
        actor_kind: Some(ActorKind::System),
        action: STEP_ACTION.to_string(),
        object: Some(step(&node.id)),
        outcome: Some(if node.status == NodeStatus::Passed {
            Outcome::Ok
        } else {
            Outcome::Failed
        }),
        duration_ms: node
            .finished_at_ms
            .zip(node.started_at_ms)
            .and_then(|(end, start)| i64::try_from(end.checked_sub(start)?).ok()),
        detail_json: Some(detail.to_string()),
        ..Draft::default()
    })
}

#[cfg(test)]
#[path = "evidence_tests.rs"]
mod tests;
