//! Managed Mavi driver delegating local Mavi sessions to Manvi managed runs
//! over `manvi serve` (including `--listen` socket mode for UI reload survival).
//!
//! Responsibilities:
//! - Check `HelloResult::managed_adapter` preserving the 3-valued
//!   `Present` / `Absent` / `Unknown` semantics.
//! - Translate `work.runs.managed.*` (`prepare`, `activate`, `continue`,
//!   `follow`, `stop`, `wake`) and `work.decisions.decide` into Mavi's
//!   standard NDJSON timeline and `wire::Pending` approval model.
//! - Evaluate approval payloads against Manvi's 8-status `PolicyVerdict`
//!   (`allowed`, `demoted`, `granted`, `widened`, `degraded`, `warned`,
//!   `blocked`, `unchecked`) and embed verdict metadata on each approval line.
//! - Run `work.verify.task` / `work.verify.get` on completed turns that mutate
//!   files and emit a `mavi_turn_verification` line for `TurnEndItem`.
//! - Reconcile surviving managed runs across desktop UI reloads via
//!   `serve.status` and stop cleanly via `work.runs.managed.stop` with zero
//!   orphaned processes.

use super::codex::BackendControl;
use super::session::{MaviBackend, Msg, Session};
use super::wire::Decision;
use crate::harness::policy::{self, PolicyStatus, PolicyVerdict};
use crate::harness::protocol::{HelloResult, ManagedAdapter, OP_SERVE_STATUS};
use crate::workbench::WorkbenchState;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

const OP_MANAGED_PREPARE: &str = "work.runs.managed.prepare";
const OP_MANAGED_ACTIVATE: &str = "work.runs.managed.activate";
const OP_MANAGED_CONTINUE: &str = "work.runs.managed.continue";
const OP_MANAGED_FOLLOW: &str = "work.runs.managed.follow";
const OP_MANAGED_STOP: &str = "work.runs.managed.stop";
const OP_MANAGED_WAKE: &str = "work.runs.managed.wake";
const OP_DECISIONS_DECIDE: &str = "work.decisions.decide";
const OP_VERIFY_TASK: &str = "work.verify.task";
const OP_VERIFY_GET: &str = "work.verify.get";

const FOLLOW_WAIT_MS: u64 = 400;

/// 3-valued availability report for one Mavi backend provider.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ManagedProviderAvailability {
    pub backend: MaviBackend,
    pub provider: String,
    /// Preserves the 3-valued `ManagedAdapter` contract: `"present"`, `"absent"`, or `"unknown"`.
    pub managed_adapter: String,
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Summary of Manvi managed-run readiness for `MaviNewThread.svelte`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ManagedProvidersReport {
    pub manvi_available: bool,
    pub workbench_ready: bool,
    pub socket_mode: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
    pub providers: Vec<ManagedProviderAvailability>,
}

/// Dispatch decision for a local Mavi start request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManagedDispatch {
    UseManaged {
        provider: &'static str,
    },
    Fallback {
        adapter: ManagedAdapter,
        notice: String,
    },
}

/// One live managed run discovered via `serve.status` on reload reconciliation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ManagedReconcileEntry {
    pub run_id: String,
    pub provider: String,
    pub cwd: String,
    pub phase: String,
    pub checkout_lease: String,
}

/// Wire shape for `work.runs.managed.follow` streaming events (additive).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ManagedStreamEvent {
    #[serde(default)]
    pub seq: i64,
    #[serde(default)]
    pub turn_id: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub resolved_id: String,
    #[serde(default)]
    pub cancelled_id: String,
    #[serde(default)]
    pub tools: Vec<ManagedStreamTool>,
    #[serde(default)]
    pub request: Option<ManagedStreamRequest>,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub truncated_by_steps: bool,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ManagedStreamTool {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub parent_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub input: String,
    #[serde(default)]
    pub output: String,
    #[serde(default)]
    pub status: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ManagedStreamQuestion {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub header: String,
    #[serde(default)]
    pub question: String,
    #[serde(default, rename = "isSecret")]
    pub is_secret: bool,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ManagedStreamRequest {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub decision_id: String,
    #[serde(default)]
    pub thread_id: String,
    #[serde(default)]
    pub turn_id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub payload: String,
    #[serde(default)]
    pub digest: String,
    #[serde(default)]
    pub questions: Vec<ManagedStreamQuestion>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ManagedFollowResponse {
    #[serde(default)]
    pub events: Vec<ManagedStreamEvent>,
    #[serde(default)]
    pub next_seq: i64,
    #[serde(default)]
    pub ended: bool,
    #[serde(default)]
    pub phase: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub checkout_lease: String,
}

/// Maps a Mavi backend to its Manvi `codingagent.ManagedProviders` name.
pub fn provider_name_for_backend(backend: MaviBackend) -> &'static str {
    match backend {
        MaviBackend::Claude => "claude",
        MaviBackend::Codex => "codex",
        MaviBackend::Acp => "agy",
        MaviBackend::Manvi => "manvi",
    }
}

/// Maps Manvi's 3-valued `ManagedAdapter` to its wire string.
pub fn managed_adapter_label(adapter: ManagedAdapter) -> &'static str {
    match adapter {
        ManagedAdapter::Present => "present",
        ManagedAdapter::Absent => "absent",
        ManagedAdapter::Unknown => "unknown",
    }
}

/// Maps Manvi's 8-status `PolicyStatus` enum to its lowercase wire token.
pub fn policy_status_wire(status: PolicyStatus) -> &'static str {
    match status {
        PolicyStatus::Allowed => "allowed",
        PolicyStatus::Demoted => "demoted",
        PolicyStatus::Granted => "granted",
        PolicyStatus::Widened => "widened",
        PolicyStatus::Degraded => "degraded",
        PolicyStatus::Warned => "warned",
        PolicyStatus::Blocked => "blocked",
        PolicyStatus::Unchecked => "unchecked",
    }
}

/// Pure helper classifying dispatch from a `HelloResult` while preserving the
/// 3-valued `Present` / `Absent` / `Unknown` semantics.
pub fn classify_managed_dispatch(
    hello: &HelloResult,
    backend: MaviBackend,
) -> ManagedDispatch {
    let provider = provider_name_for_backend(backend);
    match hello.managed_adapter(provider) {
        ManagedAdapter::Present => ManagedDispatch::UseManaged { provider },
        ManagedAdapter::Absent => ManagedDispatch::Fallback {
            adapter: ManagedAdapter::Absent,
            notice: format!(
                "Manvi does not advertise a managed '{provider}' adapter in this build; running locally."
            ),
        },
        ManagedAdapter::Unknown => ManagedDispatch::Fallback {
            adapter: ManagedAdapter::Unknown,
            notice: format!(
                "Manvi did not report managed adapter availability for '{provider}' (older binary or no workbench store); running locally."
            ),
        },
    }
}

/// Checks whether a local Mavi session should delegate to `ManagedMaviDriver`
/// against the active `WorkbenchState`.
pub fn check_managed_dispatch(
    workbench: &WorkbenchState,
    backend: MaviBackend,
) -> ManagedDispatch {
    if !workbench.is_open() {
        return ManagedDispatch::Fallback {
            adapter: ManagedAdapter::Unknown,
            notice: "Workbench store (--workbench-db) is unavailable; running Mavi session locally without Manvi supervision.".to_owned(),
        };
    }
    match workbench.worker_handshake() {
        Ok(hello) => classify_managed_dispatch(&hello, backend),
        Err(err) => ManagedDispatch::Fallback {
            adapter: ManagedAdapter::Unknown,
            notice: format!(
                "Manvi serve is unavailable ({}); running Mavi session locally.",
                err.message
            ),
        },
    }
}

/// Builds a live `ManagedProvidersReport` for `MaviNewThread.svelte`.
pub fn inspect_managed_providers(workbench: &WorkbenchState) -> ManagedProvidersReport {
    let backends = [
        MaviBackend::Claude,
        MaviBackend::Codex,
        MaviBackend::Acp,
        MaviBackend::Manvi,
    ];
    let workbench_ready = workbench.is_open();
    if !workbench_ready {
        return ManagedProvidersReport {
            manvi_available: false,
            workbench_ready: false,
            socket_mode: false,
            notice: Some(
                "Manvi workbench database (--workbench-db) is not open. Local Mavi threads will fall back to direct execution until Manvi is configured."
                    .to_owned(),
            ),
            providers: backends
                .into_iter()
                .map(|backend| ManagedProviderAvailability {
                    backend,
                    provider: provider_name_for_backend(backend).to_owned(),
                    managed_adapter: "unknown".to_owned(),
                    available: false,
                    reason: Some("Workbench database unavailable".to_owned()),
                })
                .collect(),
        };
    }

    match workbench.worker_handshake() {
        Ok(hello) => {
            let socket_mode = hello.ops.iter().any(|op| op == OP_SERVE_STATUS);
            let providers = backends
                .into_iter()
                .map(|backend| {
                    let provider = provider_name_for_backend(backend);
                    let adapter = hello.managed_adapter(provider);
                    let available = adapter == ManagedAdapter::Present;
                    let reason = match adapter {
                        ManagedAdapter::Present => None,
                        ManagedAdapter::Absent => Some(format!(
                            "This Manvi binary does not include the '{provider}' managed adapter."
                        )),
                        ManagedAdapter::Unknown => Some(
                            "Manvi did not advertise managed adapters (upgrade Manvi or enable workbench store)."
                                .to_owned(),
                        ),
                    };
                    ManagedProviderAvailability {
                        backend,
                        provider: provider.to_owned(),
                        managed_adapter: managed_adapter_label(adapter).to_owned(),
                        available,
                        reason,
                    }
                })
                .collect::<Vec<_>>();
            let any_present = providers.iter().any(|p| p.available);
            let notice = if any_present {
                None
            } else {
                Some(
                    "Manvi is running, but no managed coding-agent adapters were advertised in hello; local threads will run directly."
                        .to_owned(),
                )
            };
            ManagedProvidersReport {
                manvi_available: true,
                workbench_ready: true,
                socket_mode,
                notice,
                providers,
            }
        }
        Err(err) => ManagedProvidersReport {
            manvi_available: false,
            workbench_ready: true,
            socket_mode: false,
            notice: Some(format!(
                "Manvi binary is not available ({}). Install manvi or check PATH; local Claude/Codex/ACP threads will fall back to direct execution.",
                err.message
            )),
            providers: backends
                .into_iter()
                .map(|backend| ManagedProviderAvailability {
                    backend,
                    provider: provider_name_for_backend(backend).to_owned(),
                    managed_adapter: "unknown".to_owned(),
                    available: false,
                    reason: Some(err.message.clone()),
                })
                .collect(),
        },
    }
}

/// Evaluates an incoming managed approval request against Manvi's 8-status
/// `PolicyVerdict` engine (`policy::check_command` / `policy::check_file`).
pub fn evaluate_request_policy(repo_root: &str, req: &ManagedStreamRequest) -> PolicyVerdict {
    if let Ok(parsed) = serde_json::from_str::<Value>(&req.payload) {
        if let Some(cmd) = parsed
            .get("command")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return policy::check_command(repo_root, cmd, None);
        }
        if let Some(path) = parsed
            .get("file_path")
            .or_else(|| parsed.get("path"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            let op = parsed
                .get("op")
                .and_then(Value::as_str)
                .unwrap_or("write");
            return policy::check_file(repo_root, path, op, None);
        }
    }
    PolicyVerdict {
        status: PolicyStatus::Unchecked,
        checked: false,
        target: req.id.clone(),
        rule: String::new(),
        severity: String::new(),
        reason: "Approval payload did not name a specific command or file path.".to_owned(),
        demoted: String::new(),
        grant_id: String::new(),
        granted_by: String::new(),
        widened: String::new(),
        degraded: Vec::new(),
        task_id: String::new(),
        detail: "Unstructured approval payload".to_owned(),
        detail_code: "unstructured_payload".to_owned(),
    }
}

/// Converts a `PolicyVerdict` into JSON embedded on Mavi `control_request` lines.
pub fn policy_verdict_json(verdict: &PolicyVerdict) -> Value {
    json!({
        "status": policy_status_wire(verdict.status),
        "reason": (!verdict.reason.is_empty()).then_some(verdict.reason.as_str()),
        "rule": (!verdict.rule.is_empty()).then_some(verdict.rule.as_str()),
        "risk": (!verdict.severity.is_empty()).then_some(verdict.severity.as_str()),
        "fallback_reason": (!verdict.detail_code.is_empty()).then_some(verdict.detail_code.as_str()),
    })
}

/// Pure translation of one `ManagedStreamEvent` into Mavi NDJSON timeline lines.
///
/// Updates `pending_decisions` (mapping Mavi `request_id -> Manvi decision_id`)
/// and records touched file paths when tool inputs reference files.
pub fn translate_managed_stream_event(
    ev: &ManagedStreamEvent,
    repo_root: &str,
    pending_decisions: &mut HashMap<String, String>,
    touched_files: &mut Vec<String>,
) -> Vec<String> {
    let mut lines = Vec::new();

    if !ev.text.is_empty() {
        lines.push(
            json!({
                "type": "stream_event",
                "event": {
                    "type": "content_block_delta",
                    "delta": {
                        "type": "text_delta",
                        "text": ev.text,
                    }
                }
            })
            .to_string(),
        );
    }

    for tool in &ev.tools {
        let input_val: Value = serde_json::from_str(&tool.input)
            .unwrap_or_else(|_| json!({ "raw": tool.input }));
        if let Some(path) = input_val
            .get("file_path")
            .or_else(|| input_val.get("path"))
            .and_then(Value::as_str)
        {
            if !touched_files.iter().any(|p| p == path) {
                touched_files.push(path.to_owned());
            }
        }

        let is_done = matches!(
            tool.status.as_str(),
            "completed" | "failed" | "error" | "cancelled"
        ) || !tool.output.is_empty();

        if !is_done {
            let mut msg = json!({
                "type": "assistant",
                "message": {
                    "content": [{
                        "type": "tool_use",
                        "id": tool.id,
                        "name": if tool.name.is_empty() { "Tool" } else { tool.name.as_str() },
                        "input": input_val,
                    }]
                }
            });
            if !tool.parent_id.is_empty() {
                msg["parent_tool_use_id"] = json!(tool.parent_id);
            }
            lines.push(msg.to_string());
        } else {
            let is_error = matches!(tool.status.as_str(), "failed" | "error" | "cancelled");
            let mut msg = json!({
                "type": "user",
                "message": {
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": tool.id,
                        "content": tool.output,
                        "is_error": is_error,
                    }]
                }
            });
            if !tool.parent_id.is_empty() {
                msg["parent_tool_use_id"] = json!(tool.parent_id);
            }
            lines.push(msg.to_string());
        }
    }

    if let Some(req) = &ev.request {
        let decision_id = if req.decision_id.is_empty() {
            req.id.clone()
        } else {
            req.decision_id.clone()
        };
        pending_decisions.insert(req.id.clone(), decision_id.clone());

        let verdict = evaluate_request_policy(repo_root, req);
        let verdict_val = policy_verdict_json(&verdict);

        if !req.questions.is_empty() {
            let questions: Vec<Value> = req
                .questions
                .iter()
                .map(|q| {
                    json!({
                        "id": q.id,
                        "header": q.header,
                        "question": q.question,
                        "isSecret": q.is_secret,
                    })
                })
                .collect();
            lines.push(
                json!({
                    "type": "control_request",
                    "request_id": req.id,
                    "request": {
                        "subtype": "can_use_tool",
                        "tool_name": "AskUserQuestion",
                        "input": { "questions": questions },
                        "decision_id": decision_id,
                        "policy_verdict": verdict_val,
                    }
                })
                .to_string(),
            );
        } else {
            let parsed_input: Value = serde_json::from_str(&req.payload)
                .unwrap_or_else(|_| json!({ "command": req.payload }));
            let tool_name = parsed_input
                .get("tool_name")
                .or_else(|| parsed_input.get("tool"))
                .and_then(Value::as_str)
                .unwrap_or(if parsed_input.get("command").is_some() {
                    "Bash"
                } else {
                    "Edit"
                });
            lines.push(
                json!({
                    "type": "control_request",
                    "request_id": req.id,
                    "request": {
                        "subtype": "can_use_tool",
                        "tool_name": tool_name,
                        "input": parsed_input,
                        "decision_id": decision_id,
                        "policy_verdict": verdict_val,
                    }
                })
                .to_string(),
            );
        }
    }

    if !ev.status.is_empty() {
        let is_error = matches!(ev.status.as_str(), "failed" | "error");
        let subtype = match ev.status.as_str() {
            "completed" => "success",
            "interrupted" => "interrupted",
            _ => "error",
        };
        lines.push(
            json!({
                "type": "result",
                "subtype": subtype,
                "is_error": is_error,
                "total_cost_usd": ev.cost_usd,
                "truncated_by_steps": ev.truncated_by_steps,
            })
            .to_string(),
        );
    }

    lines
}

/// Builds a synthetic `mavi_turn_verification` NDJSON line from a
/// `work.verify.task` / `work.verify.get` payload.
pub fn build_verification_line(turn: u32, payload: &Value) -> String {
    let status = payload
        .get("status")
        .or_else(|| payload.pointer("/verification/status"))
        .and_then(Value::as_str)
        .unwrap_or("unchecked");
    let summary = payload
        .get("summary")
        .or_else(|| payload.pointer("/verification/summary"))
        .and_then(Value::as_str)
        .unwrap_or("Verification recorded.");
    let checks_total = payload
        .get("checks_total")
        .or_else(|| payload.pointer("/verification/checks_total"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let checks_skipped = payload
        .get("checks_skipped")
        .or_else(|| payload.pointer("/verification/checks_skipped"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let evidence_id = payload
        .get("evidence_id")
        .or_else(|| payload.pointer("/verification/evidence_id"))
        .or_else(|| payload.get("id"))
        .and_then(Value::as_str);
    let details = payload
        .get("details")
        .or_else(|| payload.pointer("/verification/details"))
        .and_then(Value::as_str);

    json!({
        "type": "mavi_turn_verification",
        "turn": turn,
        "status": status,
        "summary": summary,
        "checks_total": checks_total,
        "checks_skipped": checks_skipped,
        "evidence_id": evidence_id,
        "details": details,
    })
    .to_string()
}

/// Parses a `serve.status` JSON payload into surviving managed run entries so
/// Mavi can reconcile active runs after a desktop UI reload.
pub fn parse_serve_status_reconcile(status: &Value) -> Vec<ManagedReconcileEntry> {
    let Some(jobs) = status.get("jobs").and_then(Value::as_array) else {
        return Vec::new();
    };
    jobs.iter()
        .filter_map(|job| {
            let run_id = job
                .get("id")
                .or_else(|| job.get("run_id"))
                .and_then(Value::as_str)?
                .to_owned();
            let provider = job
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or("claude")
                .to_owned();
            let cwd = job
                .get("cwd")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let phase = job
                .get("phase")
                .or_else(|| job.get("state"))
                .and_then(Value::as_str)
                .unwrap_or("running")
                .to_owned();
            let checkout_lease = job
                .get("checkout_lease")
                .and_then(Value::as_str)
                .unwrap_or(if phase == "ended" || phase == "completed" {
                    "released"
                } else {
                    "active"
                })
                .to_owned();
            Some(ManagedReconcileEntry {
                run_id,
                provider,
                cwd,
                phase,
                checkout_lease,
            })
        })
        .collect()
}

pub(crate) struct ManagedDriverConfig {
    pub backend: MaviBackend,
    pub cwd: String,
    pub mode: String,
    pub model: Option<String>,
    pub resumed: Option<String>,
    pub workbench: WorkbenchState,
    pub session: Arc<Session>,
}

/// Spawns the background `ManagedMaviDriver` thread driving one local Mavi
/// session through `work.runs.managed.*` over `manvi serve`.
pub(crate) fn spawn_managed_driver(
    config: ManagedDriverConfig,
    msg_tx: std::sync::mpsc::Sender<Msg>,
    mut ctrl_rx: tokio::sync::mpsc::UnboundedReceiver<BackendControl>,
) -> Result<(), String> {
    let provider = provider_name_for_backend(config.backend).to_owned();
    crate::supervisor::spawn_one_of_many("mavi-managed", "mavi", move || {
        let mut active_run_id: Option<String> = config.resumed.clone();
        let mut cursor_seq: i64 = 0;
        let mut turn_num: u32 = 0;
        let mut pending_decisions: HashMap<String, String> = HashMap::new();
        let mut touched_files: Vec<String> = Vec::new();
        let mut streaming = active_run_id.is_some();

        if let Some(ref run_id) = active_run_id {
            config
                .session
                .set_managed_meta(true, Some(run_id.clone()), Some("active".to_owned()));
            let _ = msg_tx.send(Msg::Line(
                json!({
                    "type": "system",
                    "subtype": "init",
                    "session_id": run_id,
                    "model": config.model,
                    "managed": true,
                    "provider": provider,
                })
                .to_string(),
            ));
        }

        loop {
            // Drain any pending control messages without blocking while streaming.
            let ctrl = if streaming {
                match ctrl_rx.try_recv() {
                    Ok(c) => Some(c),
                    Err(tokio::sync::mpsc::error::TryRecvError::Empty) => None,
                    Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                        Some(BackendControl::Stop)
                    }
                }
            } else {
                match ctrl_rx.blocking_recv() {
                    Some(c) => Some(c),
                    None => Some(BackendControl::Stop),
                }
            };

            if let Some(cmd) = ctrl {
                match cmd {
                    BackendControl::SendTurn { text } => {
                        turn_num = turn_num.saturating_add(1);
                        touched_files.clear();
                        if let Some(ref run_id) = active_run_id {
                            let req_id = format!("mavi-cont-{run_id}-{turn_num}");
                            match config.workbench.worker_call_current(
                                OP_MANAGED_CONTINUE,
                                json!({
                                    "id": run_id,
                                    "message": text,
                                    "request_id": req_id,
                                }),
                            ) {
                                Ok(_) => {
                                    streaming = true;
                                }
                                Err(err) => {
                                    let _ = msg_tx.send(Msg::Note(
                                        json!({
                                            "type": "mavi_notice",
                                            "message": format!("Failed to continue managed run: {}", err.message),
                                        })
                                        .to_string(),
                                    ));
                                }
                            }
                        } else {
                            let run_id = format!(
                                "mavi-run-{}-{}",
                                super::session::now_ms(),
                                turn_num
                            );
                            let prep_req = format!("mavi-prep-{run_id}");
                            let prep = config.workbench.worker_call_current(
                                OP_MANAGED_PREPARE,
                                json!({
                                    "id": run_id,
                                    "request_id": prep_req,
                                    "expected_revision": 1,
                                    "provider": provider,
                                    "cwd": config.cwd,
                                    "mode": config.mode,
                                    "model": config.model,
                                    "brief": text,
                                }),
                            );
                            match prep {
                                Ok(prep_val) => {
                                    let owner_id = prep_val
                                        .get("owner_id")
                                        .and_then(Value::as_str)
                                        .unwrap_or("")
                                        .to_owned();
                                    let session_id = prep_val
                                        .get("session_id")
                                        .and_then(Value::as_str)
                                        .unwrap_or("")
                                        .to_owned();
                                    let resolved_id = prep_val
                                        .get("id")
                                        .and_then(Value::as_str)
                                        .unwrap_or(&run_id)
                                        .to_owned();
                                    let act = config.workbench.worker_call_current(
                                        OP_MANAGED_ACTIVATE,
                                        json!({
                                            "id": resolved_id,
                                            "request_id": format!("mavi-act-{resolved_id}"),
                                            "expected_revision": 2,
                                            "owner_id": owner_id,
                                            "session_id": session_id,
                                        }),
                                    );
                                    match act {
                                        Ok(_) => {
                                            active_run_id = Some(resolved_id.clone());
                                            cursor_seq = 0;
                                            streaming = true;
                                            config.session.set_managed_meta(
                                                true,
                                                Some(resolved_id.clone()),
                                                Some("active".to_owned()),
                                            );
                                            let _ = msg_tx.send(Msg::Line(
                                                json!({
                                                    "type": "system",
                                                    "subtype": "init",
                                                    "session_id": resolved_id,
                                                    "model": config.model,
                                                    "managed": true,
                                                    "provider": provider,
                                                })
                                                .to_string(),
                                            ));
                                        }
                                        Err(err) => {
                                            let _ = config.workbench.worker_call_current(
                                                OP_MANAGED_STOP,
                                                json!({ "id": resolved_id }),
                                            );
                                            let _ = msg_tx.send(Msg::Note(
                                                json!({
                                                    "type": "mavi_notice",
                                                    "message": format!("Failed to activate managed run: {}", err.message),
                                                })
                                                .to_string(),
                                            ));
                                        }
                                    }
                                }
                                Err(err) => {
                                    let _ = msg_tx.send(Msg::Note(
                                        json!({
                                            "type": "mavi_notice",
                                            "message": format!("Failed to prepare managed run: {}", err.message),
                                        })
                                        .to_string(),
                                    ));
                                }
                            }
                        }
                    }
                    BackendControl::Answer {
                        request_id,
                        decision,
                    } => {
                        let decision_id = pending_decisions
                            .remove(&request_id)
                            .unwrap_or_else(|| request_id.clone());
                        let decision_str = match decision {
                            Decision::Allow => "approved",
                            Decision::Deny => "denied",
                        };
                        let _ = config.workbench.worker_call_current(
                            OP_DECISIONS_DECIDE,
                            json!({
                                "id": decision_id,
                                "decision": decision_str,
                            }),
                        );
                        if let Some(ref run_id) = active_run_id {
                            let _ = config.workbench.worker_call_current(
                                OP_MANAGED_WAKE,
                                json!({ "id": run_id }),
                            );
                        }
                    }
                    BackendControl::Interrupt | BackendControl::Stop => {
                        if let Some(ref run_id) = active_run_id {
                            let _ = config.workbench.worker_call_current(
                                OP_MANAGED_STOP,
                                json!({ "id": run_id }),
                            );
                        }
                        config.session.set_managed_meta(
                            true,
                            active_run_id.clone(),
                            Some("released".to_owned()),
                        );
                        let _ = msg_tx.send(Msg::Exit(Some(0)));
                        break;
                    }
                }
            }

            if streaming {
                let Some(ref run_id) = active_run_id else {
                    streaming = false;
                    continue;
                };
                match config.workbench.worker_call_current(
                    OP_MANAGED_FOLLOW,
                    json!({
                        "id": run_id,
                        "after_seq": cursor_seq,
                        "wait_ms": FOLLOW_WAIT_MS,
                    }),
                ) {
                    Ok(raw) => {
                        let parsed: ManagedFollowResponse =
                            serde_json::from_value(raw).unwrap_or_default();
                        if !parsed.checkout_lease.is_empty() {
                            config.session.set_managed_meta(
                                true,
                                Some(run_id.clone()),
                                Some(parsed.checkout_lease.clone()),
                            );
                        }
                        let mut turn_completed = false;
                        for ev in &parsed.events {
                            if ev.status == "completed" {
                                turn_completed = true;
                            }
                            let lines = translate_managed_stream_event(
                                ev,
                                &config.cwd,
                                &mut pending_decisions,
                                &mut touched_files,
                            );
                            for line in lines {
                                let _ = msg_tx.send(Msg::Line(line));
                            }
                        }
                        if parsed.next_seq > cursor_seq {
                            cursor_seq = parsed.next_seq;
                        }
                        if turn_completed && !touched_files.is_empty() {
                            if let Ok(verify_res) = config.workbench.worker_call_current(
                                OP_VERIFY_TASK,
                                json!({
                                    "task_id": run_id,
                                    "repo_root": config.cwd,
                                }),
                            ) {
                                let final_verify = verify_res
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .and_then(|vid| {
                                        config
                                            .workbench
                                            .worker_call_current(
                                                OP_VERIFY_GET,
                                                json!({ "id": vid }),
                                            )
                                            .ok()
                                    })
                                    .unwrap_or(verify_res);
                                let line = build_verification_line(turn_num, &final_verify);
                                let _ = msg_tx.send(Msg::Note(line));
                            }
                        }
                        if parsed.ended {
                            streaming = false;
                            config.session.set_managed_meta(
                                true,
                                Some(run_id.clone()),
                                Some("released".to_owned()),
                            );
                        }
                    }
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(250));
                    }
                }
            }
        }
    })
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::protocol::HelloResult;

    fn hello_with_adapters(adapters: Option<Vec<&str>>) -> HelloResult {
        HelloResult {
            protocol: 1,
            ops: vec![OP_SERVE_STATUS.to_owned()],
            posture: Some("host".to_owned()),
            managed_adapters: adapters.map(|a| a.into_iter().map(str::to_owned).collect()),
            op_limits: None,
        }
    }

    #[test]
    fn classify_preserves_three_valued_managed_adapter() {
        let h_present = hello_with_adapters(Some(vec!["claude", "codex", "agy", "manvi"]));
        assert_eq!(
            classify_managed_dispatch(&h_present, MaviBackend::Claude),
            ManagedDispatch::UseManaged { provider: "claude" }
        );
        assert_eq!(
            classify_managed_dispatch(&h_present, MaviBackend::Manvi),
            ManagedDispatch::UseManaged { provider: "manvi" }
        );

        let h_absent = hello_with_adapters(Some(vec!["codex"]));
        match classify_managed_dispatch(&h_absent, MaviBackend::Manvi) {
            ManagedDispatch::Fallback { adapter, notice } => {
                assert_eq!(adapter, ManagedAdapter::Absent);
                assert!(notice.contains("manvi"));
            }
            other => panic!("expected Fallback(Absent), got {other:?}"),
        }

        let h_unknown = hello_with_adapters(None);
        match classify_managed_dispatch(&h_unknown, MaviBackend::Claude) {
            ManagedDispatch::Fallback { adapter, .. } => {
                assert_eq!(adapter, ManagedAdapter::Unknown);
            }
            other => panic!("expected Fallback(Unknown), got {other:?}"),
        }
    }

    #[test]
    fn translates_text_subagent_tool_ask_user_and_result() {
        let mut pending = HashMap::new();
        let mut touched = Vec::new();

        let text_lines = translate_managed_stream_event(
            &ManagedStreamEvent {
                seq: 1,
                turn_id: "t1".into(),
                text: "Checking repo".into(),
                ..Default::default()
            },
            "/tmp",
            &mut pending,
            &mut touched,
        );
        assert_eq!(text_lines.len(), 1);
        let v: Value = serde_json::from_str(&text_lines[0]).unwrap();
        assert_eq!(v["type"], "stream_event");
        assert_eq!(v["event"]["delta"]["text"], "Checking repo");

        let tool_lines = translate_managed_stream_event(
            &ManagedStreamEvent {
                seq: 2,
                turn_id: "t1".into(),
                tools: vec![ManagedStreamTool {
                    id: "tool-2".into(),
                    parent_id: "agent-1".into(),
                    name: "Edit".into(),
                    input: r#"{"file_path":"src/main.rs"}"#.into(),
                    output: String::new(),
                    status: "running".into(),
                }],
                ..Default::default()
            },
            "/tmp",
            &mut pending,
            &mut touched,
        );
        let tv: Value = serde_json::from_str(&tool_lines[0]).unwrap();
        assert_eq!(tv["parent_tool_use_id"], "agent-1");
        assert_eq!(touched, vec!["src/main.rs"]);

        let ask_lines = translate_managed_stream_event(
            &ManagedStreamEvent {
                seq: 3,
                turn_id: "t1".into(),
                request: Some(ManagedStreamRequest {
                    id: "req-q1".into(),
                    decision_id: "dec-9".into(),
                    kind: "question".into(),
                    payload: "{}".into(),
                    questions: vec![ManagedStreamQuestion {
                        id: "q1".into(),
                        header: "Confirm".into(),
                        question: "Run integration tests?".into(),
                        is_secret: false,
                    }],
                    ..Default::default()
                }),
                ..Default::default()
            },
            "/tmp",
            &mut pending,
            &mut touched,
        );
        assert_eq!(pending.get("req-q1").map(String::as_str), Some("dec-9"));
        let av: Value = serde_json::from_str(&ask_lines[0]).unwrap();
        assert_eq!(av["type"], "control_request");
        assert_eq!(av["request"]["tool_name"], "AskUserQuestion");
        assert!(av["request"]["policy_verdict"]["status"].is_string());
    }

    #[test]
    fn maps_all_eight_policy_statuses_losslessly() {
        let all = [
            (PolicyStatus::Allowed, "allowed"),
            (PolicyStatus::Demoted, "demoted"),
            (PolicyStatus::Granted, "granted"),
            (PolicyStatus::Widened, "widened"),
            (PolicyStatus::Degraded, "degraded"),
            (PolicyStatus::Warned, "warned"),
            (PolicyStatus::Blocked, "blocked"),
            (PolicyStatus::Unchecked, "unchecked"),
        ];
        for (status, expected) in all {
            assert_eq!(policy_status_wire(status), expected);
        }
    }

    #[test]
    fn parses_serve_status_for_reload_reconciliation() {
        let payload = json!({
            "jobs": [
                {
                    "id": "run-123",
                    "provider": "claude",
                    "cwd": "/repo/app",
                    "phase": "running",
                    "checkout_lease": "active"
                }
            ]
        });
        let entries = parse_serve_status_reconcile(&payload);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].run_id, "run-123");
        assert_eq!(entries[0].checkout_lease, "active");
    }

    #[test]
    fn builds_turn_verification_line() {
        let line = build_verification_line(
            2,
            &json!({
                "status": "degraded",
                "summary": "1 check skipped (offline)",
                "checks_total": 4,
                "checks_skipped": 1,
                "evidence_id": "ev-99"
            }),
        );
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["type"], "mavi_turn_verification");
        assert_eq!(v["turn"], 2);
        assert_eq!(v["status"], "degraded");
        assert_eq!(v["evidence_id"], "ev-99");
    }
}
