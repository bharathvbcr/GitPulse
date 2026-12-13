//! Manvi-supervised Mavi backend driver (`work.mavi.*` RPCs).
//!
//! Translates Manvi's `work.mavi.poll` snapshots (`MaviPollResult`, `MaviEvent`,
//! `MaviApprovalRequest`, stall/repeat/step-truncation/budget flags, and settled
//! `cost_usd`) into Mavi's standard NDJSON timeline and `wire::Pending` approval
//! model.
//!
//! Poll loops stay strictly bounded at [`POLL_WAIT_MS`] (<= `sidecar::MAX_MAVI_POLL_WAIT_MS`)
//! on the dedicated `mavi_slot()` lane so policy checks on `slot()` / `hook_slot()`
//! are never starved.

use crate::harness::protocol::{
    MaviAnswerParams, MaviApprovalRequest, MaviEvent, MaviPollResult, MaviSendParams,
    MaviStartParams,
};
use crate::harness::sidecar::{self, HarnessError};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::time::Duration;

use super::codex::BackendControl;
use super::session::{MaviBackend, Msg};
use super::wire;

/// Long-poll wait per `work.mavi.poll` call. Strictly bounded below
/// `sidecar::MAX_MAVI_POLL_WAIT_MS` (100 ms) so control messages (`SendTurn`,
/// `Answer`, `Interrupt`, `Stop`) are serviced promptly and the mavi lane
/// stays responsive.
pub const POLL_WAIT_MS: u64 = 50;

/// Stateful translator converting incremental `MaviPollResult` responses into
/// Mavi NDJSON lines without duplicating approvals, tool blocks, or diagnostic
/// notes across consecutive polls.
#[derive(Debug, Default)]
pub struct PollTranslator {
    seen_approvals: HashSet<String>,
    seen_tool_starts: HashSet<String>,
    seen_tool_ends: HashSet<String>,
    last_stalled: bool,
    last_no_progress_steps: i64,
    last_repeated: bool,
    last_truncated: bool,
    last_budget_exceeded: bool,
}

/// Output of translating one `MaviPollResult`.
#[derive(Debug, Default, PartialEq)]
pub struct TranslatedPoll {
    pub lines: Vec<String>,
    pub stalled: bool,
    pub budget_exceeded: bool,
    pub truncated_by_steps: bool,
    pub cost_usd: Option<f64>,
    pub ended: bool,
    pub exit_error: Option<String>,
}

impl PollTranslator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Translates one `MaviPollResult` into Mavi NDJSON lines and metadata.
    pub fn translate(&mut self, poll: &MaviPollResult) -> TranslatedPoll {
        let mut out = TranslatedPoll {
            stalled: poll.stalled,
            budget_exceeded: poll.budget_exceeded,
            truncated_by_steps: poll.truncated_by_steps,
            cost_usd: (poll.cost_usd > 0.0).then_some(poll.cost_usd),
            ended: poll.ended,
            exit_error: (!poll.exit_error.is_empty()).then(|| poll.exit_error.clone()),
            ..Default::default()
        };

        for event in &poll.events {
            self.translate_event(event, poll.cost_usd, &mut out);
        }

        for pending in &poll.pending {
            self.emit_approval(pending, &mut out.lines);
        }

        // Surface supervisor diagnostic flags as synthetic notes on transitions.
        if poll.stalled
            && (!self.last_stalled || poll.no_progress_steps > self.last_no_progress_steps)
        {
            out.lines.push(wire::synthetic(
                "mavi_supervisor_stalled",
                json!({
                    "no_progress_steps": poll.no_progress_steps,
                    "repeated": poll.repeated,
                }),
            ));
        }
        self.last_stalled = poll.stalled;
        self.last_no_progress_steps = poll.no_progress_steps;

        if poll.repeated && !self.last_repeated {
            out.lines.push(wire::synthetic(
                "mavi_supervisor_repeated",
                json!({
                    "no_progress_steps": poll.no_progress_steps,
                }),
            ));
        }
        self.last_repeated = poll.repeated;

        if poll.truncated_by_steps && !self.last_truncated {
            out.lines.push(wire::synthetic(
                "mavi_supervisor_truncated",
                json!({ "truncated_by_steps": true }),
            ));
        }
        self.last_truncated = poll.truncated_by_steps;

        if poll.budget_exceeded && !self.last_budget_exceeded {
            out.lines.push(wire::synthetic(
                "mavi_supervisor_budget_exceeded",
                json!({ "cost_usd": poll.cost_usd }),
            ));
        }
        self.last_budget_exceeded = poll.budget_exceeded;

        out
    }

    fn translate_event(&mut self, event: &MaviEvent, poll_cost_usd: f64, out: &mut TranslatedPoll) {
        if !event.text.is_empty() {
            out.lines.push(
                json!({
                    "type": "stream_event",
                    "event": {
                        "type": "content_block_delta",
                        "delta": { "type": "text_delta", "text": event.text }
                    }
                })
                .to_string(),
            );
        }

        for tool in &event.tools {
            let tool_id = if tool.id.is_empty() {
                format!("tool-{}", tool.name)
            } else {
                tool.id.clone()
            };
            if self.seen_tool_starts.insert(tool_id.clone()) {
                let input_val: Value = serde_json::from_str(&tool.input)
                    .unwrap_or_else(|_| json!({ "raw": tool.input }));
                out.lines.push(
                    json!({
                        "type": "assistant",
                        "message": {
                            "role": "assistant",
                            "content": [{
                                "type": "tool_use",
                                "id": tool_id,
                                "name": if tool.name.is_empty() { "Tool" } else { &tool.name },
                                "input": input_val,
                            }]
                        }
                    })
                    .to_string(),
                );
            }
            let status_lower = tool.status.to_ascii_lowercase();
            let is_terminal = matches!(
                status_lower.as_str(),
                "completed"
                    | "ok"
                    | "done"
                    | "succeeded"
                    | "failed"
                    | "error"
                    | "denied"
                    | "cancelled"
            );
            if is_terminal && self.seen_tool_ends.insert(tool_id.clone()) {
                let is_error = matches!(
                    status_lower.as_str(),
                    "failed" | "error" | "denied" | "cancelled"
                );
                out.lines.push(
                    json!({
                        "type": "user",
                        "message": {
                            "role": "user",
                            "content": [{
                                "type": "tool_result",
                                "tool_use_id": tool_id,
                                "is_error": is_error,
                                "content": tool.output,
                            }]
                        }
                    })
                    .to_string(),
                );
            }
        }

        if let Some(req) = &event.request {
            self.emit_approval(req, &mut out.lines);
        }

        if event.truncated_by_steps {
            out.truncated_by_steps = true;
        }

        let effective_cost = if event.cost_usd > 0.0 {
            out.cost_usd = Some(event.cost_usd);
            event.cost_usd
        } else {
            poll_cost_usd
        };

        let status_lower = event.status.to_ascii_lowercase();
        let turn_completed = matches!(
            status_lower.as_str(),
            "completed"
                | "done"
                | "succeeded"
                | "ok"
                | "failed"
                | "error"
                | "interrupted"
                | "cancelled"
                | "budget_exceeded"
        );
        if turn_completed {
            let ok = matches!(
                status_lower.as_str(),
                "completed" | "done" | "succeeded" | "ok"
            );
            let mut result_obj = json!({
                "type": "result",
                "subtype": if ok { "success" } else { "error" },
                "is_error": !ok,
                "total_cost_usd": effective_cost,
            });
            if !event.turn_id.is_empty() {
                result_obj["turn_id"] = json!(event.turn_id);
            }
            out.lines.push(result_obj.to_string());
        }
    }

    fn emit_approval(&mut self, req: &MaviApprovalRequest, lines: &mut Vec<String>) {
        if req.id.is_empty() || !self.seen_approvals.insert(req.id.clone()) {
            return;
        }
        let kind_lower = req.kind.to_ascii_lowercase();
        let tool_name = match kind_lower.as_str() {
            "command" | "exec" | "shell" | "bash" => "Bash",
            "file" | "edit" | "write" | "patch" => "Edit",
            "question" | "ask" => "AskUserQuestion",
            "" => "Tool",
            other => other,
        };
        let input: Value = serde_json::from_str(&req.payload).unwrap_or_else(|_| {
            json!({
                "kind": req.kind,
                "payload": req.payload,
                "digest": req.digest,
            })
        });
        lines.push(
            json!({
                "type": "control_request",
                "request_id": req.id,
                "request": {
                    "subtype": "can_use_tool",
                    "tool_name": tool_name,
                    "input": input,
                    "tool_use_id": req.id,
                }
            })
            .to_string(),
        );
    }
}

fn backend_label(backend: MaviBackend) -> &'static str {
    match backend {
        MaviBackend::Claude => "claude",
        MaviBackend::Codex => "codex",
        MaviBackend::Acp => "acp",
        MaviBackend::Manvi => "manvi",
    }
}

/// Spawns the background driver thread that starts a supervised session via
/// `work.mavi.start`, services `BackendControl` commands, and long-polls
/// `work.mavi.poll` with bounded waits (<= `sidecar::MAX_MAVI_POLL_WAIT_MS`).
pub(crate) fn spawn_supervised_driver(
    start_params: MaviStartParams,
    backend: MaviBackend,
    msg_tx: std::sync::mpsc::Sender<Msg>,
    mut ctrl_rx: tokio::sync::mpsc::UnboundedReceiver<BackendControl>,
) -> Result<(), String> {
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
    crate::supervisor::spawn_one_of_many("mavi-supervised", "mavi", move || {
        let start_res = match sidecar::mavi_start(&start_params) {
            Ok(started) => {
                let _ = ready_tx.send(Ok(()));
                started
            }
            Err(err) => {
                let msg = format!("Could not start Manvi-supervised Mavi session: {err}");
                let _ = ready_tx.send(Err(msg.clone()));
                let _ = msg_tx.send(Msg::Exit((msg, false)));
                return;
            }
        };

        let session_id = if !start_res.session_id.is_empty() {
            start_res.session_id.clone()
        } else {
            start_params.session_id.clone()
        };
        let conversation_id = if !start_res.provider_thread_id.is_empty() {
            start_res.provider_thread_id.clone()
        } else {
            session_id.clone()
        };

        // Emit synthetic init line so `Session::take_line` records conversation_id.
        let _ = msg_tx.send(Msg::Line(
            json!({
                "type": "system",
                "subtype": "init",
                "session_id": conversation_id,
                "backend": backend_label(backend),
                "supervised": true,
                "provider": start_params.provider,
                "model": (!start_res.model.is_empty()).then_some(start_res.model.as_str()),
            })
            .to_string(),
        ));

        let mut translator = PollTranslator::new();
        loop {
            // Drain any pending host control commands before polling so user
            // actions (SendTurn, Answer, Interrupt, Stop) take immediate effect.
            loop {
                match ctrl_rx.try_recv() {
                    Ok(BackendControl::SendTurn { text }) => {
                        let send_params = MaviSendParams {
                            session_id: session_id.clone(),
                            message: text,
                        };
                        if let Err(err) = sidecar::mavi_send(&send_params) {
                            let _ =
                                msg_tx.send(Msg::Stderr(format!("work.mavi.send failed: {err}")));
                            if matches!(err, HarnessError::Unavailable(_)) {
                                let _ = msg_tx.send(Msg::Exit((
                                    format!("Manvi supervisor disconnected: {err}"),
                                    false,
                                )));
                                return;
                            }
                        }
                    }
                    Ok(BackendControl::Answer {
                        request_id,
                        decision,
                    }) => {
                        let decision_str = match decision {
                            wire::Decision::Allow => "allow",
                            wire::Decision::Deny => "deny",
                        };
                        let answer_params = MaviAnswerParams {
                            session_id: session_id.clone(),
                            request_id,
                            decision: decision_str.to_owned(),
                            answers: None,
                        };
                        if let Err(err) = sidecar::mavi_answer(&answer_params) {
                            let _ =
                                msg_tx.send(Msg::Stderr(format!("work.mavi.answer failed: {err}")));
                            if matches!(err, HarnessError::Unavailable(_)) {
                                let _ = msg_tx.send(Msg::Exit((
                                    format!("Manvi supervisor disconnected: {err}"),
                                    false,
                                )));
                                return;
                            }
                        }
                    }
                    Ok(BackendControl::Interrupt) => {
                        if let Err(err) = sidecar::mavi_interrupt(&session_id) {
                            let _ = msg_tx
                                .send(Msg::Stderr(format!("work.mavi.interrupt failed: {err}")));
                        }
                    }
                    Ok(BackendControl::Stop) => {
                        let _ = sidecar::mavi_stop(&session_id);
                        let _ = msg_tx.send(Msg::Exit(("stopped".into(), true)));
                        return;
                    }
                    Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                    Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                        let _ = sidecar::mavi_stop(&session_id);
                        let _ = msg_tx.send(Msg::Exit(("stopped".into(), true)));
                        return;
                    }
                }
            }

            match sidecar::mavi_poll(&session_id, POLL_WAIT_MS) {
                Ok(poll) => {
                    let translated = translator.translate(&poll);
                    for line in translated.lines {
                        if msg_tx.send(Msg::Line(line)).is_err() {
                            let _ = sidecar::mavi_stop(&session_id);
                            return;
                        }
                    }
                    if translated.stalled
                        || translated.budget_exceeded
                        || translated.truncated_by_steps
                        || translated.cost_usd.is_some()
                    {
                        let _ = msg_tx.send(Msg::SupervisorMeta {
                            stalled: translated.stalled,
                            budget_exceeded: translated.budget_exceeded,
                            truncated_by_steps: translated.truncated_by_steps,
                            cost_usd: translated.cost_usd,
                        });
                    }
                    if translated.ended {
                        let exit_pair = match translated.exit_error {
                            Some(err) => (err, false),
                            None => ("ended".into(), true),
                        };
                        let _ = msg_tx.send(Msg::Exit(exit_pair));
                        return;
                    }
                }
                Err(HarnessError::Unavailable(reason)) => {
                    // Sidecar crashed or restarted: surface the ended session cleanly.
                    let msg = format!("Manvi supervisor disconnected: {reason}");
                    let _ = msg_tx.send(Msg::Stderr(msg.clone()));
                    let _ = msg_tx.send(Msg::Exit((msg, false)));
                    return;
                }
                Err(HarnessError::Refused(wire_err)) => {
                    let lower = wire_err.message.to_ascii_lowercase();
                    if wire_err.code == "E_NOT_FOUND"
                        || lower.contains("not found")
                        || lower.contains("ended")
                        || lower.contains("closed")
                    {
                        let _ = msg_tx.send(Msg::Exit((wire_err.message, false)));
                        return;
                    }
                    let _ = msg_tx.send(Msg::Stderr(format!(
                        "work.mavi.poll error ({}): {}",
                        wire_err.code, wire_err.message
                    )));
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(err) => {
                    let msg = format!("Manvi supervisor protocol error: {err}");
                    let _ = msg_tx.send(Msg::Stderr(msg.clone()));
                    let _ = msg_tx.send(Msg::Exit((msg, false)));
                    return;
                }
            }
        }
    })
    .map_err(|e| e.to_string())?;

    ready_rx
        .recv()
        .map_err(|_| "Manvi supervisor driver exited before starting session.".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::protocol::MaviTool;

    #[test]
    fn poll_wait_is_bounded_below_sidecar_cap() {
        assert!(POLL_WAIT_MS > 0);
        assert!(POLL_WAIT_MS <= sidecar::MAX_MAVI_POLL_WAIT_MS);
    }

    #[test]
    fn translates_text_tools_approvals_cost_and_supervisor_flags() {
        let mut tr = PollTranslator::new();
        let poll = MaviPollResult {
            events: vec![MaviEvent {
                turn_id: "turn-1".into(),
                text: "Hello from Manvi".into(),
                status: "completed".into(),
                tools: vec![MaviTool {
                    id: "call-1".into(),
                    name: "Bash".into(),
                    status: "completed".into(),
                    parent_id: String::new(),
                    input: r#"{"command":"ls"}"#.into(),
                    output: "README.md".into(),
                }],
                request: Some(MaviApprovalRequest {
                    id: "req-1".into(),
                    thread_id: "thr-1".into(),
                    turn_id: "turn-1".into(),
                    kind: "command".into(),
                    payload: r#"{"command":"rm -rf tmp"}"#.into(),
                    digest: "abc".into(),
                }),
                cost_usd: 0.0125,
                truncated_by_steps: false,
                ..Default::default()
            }],
            pending: vec![MaviApprovalRequest {
                id: "req-1".into(),
                thread_id: "thr-1".into(),
                turn_id: "turn-1".into(),
                kind: "command".into(),
                payload: r#"{"command":"rm -rf tmp"}"#.into(),
                digest: "abc".into(),
            }],
            ended: false,
            exit_error: String::new(),
            stalled: true,
            no_progress_steps: 3,
            repeated: true,
            truncated_by_steps: true,
            cost_usd: 0.0125,
            budget_exceeded: true,
        };

        let out = tr.translate(&poll);
        assert!(out.stalled);
        assert!(out.budget_exceeded);
        assert!(out.truncated_by_steps);
        assert_eq!(out.cost_usd, Some(0.0125));
        assert!(!out.ended);

        // Text delta, tool_use, tool_result, single deduped control_request,
        // result line, plus 4 synthetic supervisor flags.
        let parsed: Vec<Value> = out
            .lines
            .iter()
            .map(|l| serde_json::from_str(l).expect("valid json"))
            .collect();
        assert!(parsed.iter().any(|v| v["type"] == "stream_event"));
        assert!(parsed.iter().any(|v| v["type"] == "assistant"));
        assert!(parsed.iter().any(|v| v["type"] == "user"));
        let control_reqs: Vec<_> = parsed
            .iter()
            .filter(|v| v["type"] == "control_request")
            .collect();
        assert_eq!(control_reqs.len(), 1, "pending approval must not duplicate");
        assert_eq!(control_reqs[0]["request"]["tool_name"], "Bash");
        assert!(parsed
            .iter()
            .any(|v| v["type"] == "result" && v["total_cost_usd"] == 0.0125));
        assert!(parsed
            .iter()
            .any(|v| v["type"] == "mavi_supervisor_stalled"));
        assert!(parsed
            .iter()
            .any(|v| v["type"] == "mavi_supervisor_repeated"));
        assert!(parsed
            .iter()
            .any(|v| v["type"] == "mavi_supervisor_truncated"));
        assert!(parsed
            .iter()
            .any(|v| v["type"] == "mavi_supervisor_budget_exceeded"));

        // Second poll with the same flags should not re-emit duplicate notes.
        let second = tr.translate(&MaviPollResult {
            stalled: true,
            no_progress_steps: 3,
            repeated: true,
            truncated_by_steps: true,
            budget_exceeded: true,
            cost_usd: 0.0125,
            ..Default::default()
        });
        assert!(second.lines.is_empty());
    }
}
