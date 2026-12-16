//! Manvi (`manvi serve` `work.mavi.*`) backend bridge for Mavi.
//!
//! Drives a supervised local Manvi session over the 7-op `work.mavi.*` RPC
//! contract (`start`, `send`, `poll`, `answer`, `interrupt`, `stop`,
//! `fingerprint`) and translates `MaviEvent`, `MaviApprovalRequest`, cost,
//! stall, resource pressure, and budget telemetry into Mavi's standard NDJSON
//! timeline and `wire::Pending` approval model.

use std::collections::HashSet;
use std::sync::Arc;

use serde_json::{json, Value};

use crate::harness::protocol::{
    MaviAnswerParams, MaviApprovalRequest, MaviControlParams, MaviEvent, MaviFingerprintParams,
    MaviFingerprintResult, MaviOkResult, MaviPollParams, MaviPollResult, MaviSendParams,
    MaviStartParams, MaviStartResult,
};
use crate::harness::sidecar;

use super::codex::BackendControl;
use super::session::Msg;
use super::wire::{self, Decision};

/// Abstraction over the 7 `work.mavi.*` RPC operations so `Session::spawn_manvi`
/// runs against `manvi serve` in production and deterministic mocks in tests.
pub(crate) trait ManviRpc: Send + Sync {
    fn start(&self, params: &MaviStartParams) -> Result<MaviStartResult, String>;
    fn send(&self, params: &MaviSendParams) -> Result<MaviOkResult, String>;
    fn poll(&self, params: &MaviPollParams) -> Result<MaviPollResult, String>;
    fn answer(&self, params: &MaviAnswerParams) -> Result<MaviOkResult, String>;
    fn interrupt(&self, params: &MaviControlParams) -> Result<MaviOkResult, String>;
    fn stop(&self, params: &MaviControlParams) -> Result<MaviOkResult, String>;
    #[allow(dead_code)]
    fn fingerprint(&self, params: &MaviFingerprintParams) -> Result<MaviFingerprintResult, String>;
}

/// Production `ManviRpc` backed by the `manvi serve` sidecar.
#[derive(Default)]
pub(crate) struct SidecarManviRpc;

impl ManviRpc for SidecarManviRpc {
    fn start(&self, params: &MaviStartParams) -> Result<MaviStartResult, String> {
        sidecar::mavi_start(params).map_err(|e| e.to_string())
    }

    fn send(&self, params: &MaviSendParams) -> Result<MaviOkResult, String> {
        sidecar::mavi_send(params).map_err(|e| e.to_string())
    }

    fn poll(&self, params: &MaviPollParams) -> Result<MaviPollResult, String> {
        sidecar::mavi_poll(params).map_err(|e| e.to_string())
    }

    fn answer(&self, params: &MaviAnswerParams) -> Result<MaviOkResult, String> {
        sidecar::mavi_answer(params).map_err(|e| e.to_string())
    }

    fn interrupt(&self, params: &MaviControlParams) -> Result<MaviOkResult, String> {
        sidecar::mavi_interrupt(params).map_err(|e| e.to_string())
    }

    fn stop(&self, params: &MaviControlParams) -> Result<MaviOkResult, String> {
        sidecar::mavi_stop(params).map_err(|e| e.to_string())
    }

    fn fingerprint(&self, params: &MaviFingerprintParams) -> Result<MaviFingerprintResult, String> {
        sidecar::mavi_fingerprint(params).map_err(|e| e.to_string())
    }
}

/// Validates Mavi permission mode and bypass acknowledgement for `MaviBackend::Manvi`.
pub fn validate_manvi_mode(mode: &str, acknowledged: bool) -> Result<String, String> {
    let trimmed = mode.trim();
    if trimmed == "bypass" && !acknowledged {
        return Err("Bypass mode requires explicit acknowledgement.".into());
    }
    if trimmed != "bypass" && acknowledged {
        return Err("Only bypass mode takes an acknowledgement.".into());
    }
    match trimmed {
        "inspect" | "ask" | "plan" | "edit" | "preapproved" | "auto_review" | "bypass" => {
            Ok(trimmed.to_owned())
        }
        other => Err(format!("Unsupported permission mode for Manvi: {other}")),
    }
}

fn manvi_decision_str(decision: Decision) -> &'static str {
    match decision {
        Decision::Allow => "allow",
        Decision::Deny => "deny",
    }
}

/// Translates a `MaviApprovalRequest` into Mavi's `control_request`
/// (`can_use_tool`) wire line so `wire::Pending` and the Mavi UI handle it
/// uniformly.
pub fn translate_manvi_approval(req: &MaviApprovalRequest) -> String {
    let tool_name = match req.kind.as_str() {
        "file_change" | "edit" | "write" | "patch" => "Edit",
        "command" | "exec" | "shell" => "Bash",
        other if !other.is_empty() => other,
        _ => "Tool",
    };
    let parsed_payload = serde_json::from_str::<Value>(&req.payload).ok();
    let mut input = json!({
        "kind": req.kind,
        "payload": req.payload,
        "digest": req.digest,
        "thread_id": req.thread_id,
        "turn_id": req.turn_id,
    });
    if let Some(Value::Object(map)) = parsed_payload {
        if let Some(cmd) = map.get("command") {
            input["command"] = cmd.clone();
        }
        if let Some(reason) = map.get("reason") {
            input["reason"] = reason.clone();
        }
        if let Some(path) = map.get("path") {
            input["path"] = path.clone();
        }
    }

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
    .to_string()
}

/// Translates one `MaviEvent` into Mavi NDJSON timeline lines.
pub fn translate_manvi_event(
    ev: &MaviEvent,
    emitted_approvals: &mut HashSet<String>,
) -> Vec<String> {
    let mut lines = Vec::new();

    if let Some(req) = &ev.request {
        if !req.id.is_empty() && emitted_approvals.insert(req.id.clone()) {
            lines.push(translate_manvi_approval(req));
        }
    }

    if !ev.resolved_id.is_empty() {
        emitted_approvals.remove(&ev.resolved_id);
    }
    if !ev.cancelled_id.is_empty() {
        emitted_approvals.remove(&ev.cancelled_id);
    }

    for tool in &ev.tools {
        let tool_id = if tool.id.is_empty() {
            "manvi-tool"
        } else {
            tool.id.as_str()
        };
        let tool_name = if tool.name.is_empty() {
            "Tool"
        } else {
            tool.name.as_str()
        };
        let status = tool.status.to_ascii_lowercase();
        let is_done = matches!(
            status.as_str(),
            "completed" | "done" | "ok" | "success" | "failed" | "error" | "cancelled"
        );
        if !is_done {
            let parsed_input = serde_json::from_str::<Value>(&tool.input)
                .unwrap_or_else(|_| json!({ "raw": tool.input }));
            lines.push(
                json!({
                    "type": "assistant",
                    "message": {
                        "role": "assistant",
                        "content": [{
                            "type": "tool_use",
                            "id": tool_id,
                            "name": tool_name,
                            "input": parsed_input,
                        }]
                    }
                })
                .to_string(),
            );
        } else {
            let is_error = matches!(status.as_str(), "failed" | "error" | "cancelled");
            lines.push(
                json!({
                    "type": "user",
                    "message": {
                        "role": "user",
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": tool_id,
                            "content": tool.output,
                            "is_error": is_error,
                        }]
                    }
                })
                .to_string(),
            );
        }
    }

    if !ev.text.is_empty() {
        // Emit a retained assistant text message rather than a bare
        // `content_block_delta`: the frontend reducer requires a prior
        // `content_block_start`+index for stream deltas, and `wire.rs` skips
        // `stream_event` lines on replay. A standard `assistant` message
        // renders both live and across replay.
        lines.push(
            json!({
                "type": "assistant",
                "message": {
                    "role": "assistant",
                    "content": [{ "type": "text", "text": ev.text }]
                }
            })
            .to_string(),
        );
    }

    let status_lower = ev.status.trim().to_ascii_lowercase();
    if !status_lower.is_empty() {
        let is_terminal_turn = matches!(
            status_lower.as_str(),
            "completed"
                | "done"
                | "ok"
                | "success"
                | "failed"
                | "error"
                | "interrupted"
                | "cancelled"
                | "aborted"
                | "stopped"
        );
        if is_terminal_turn {
            let is_error = matches!(
                status_lower.as_str(),
                "failed" | "error" | "interrupted" | "cancelled" | "aborted"
            );
            let subtype = if is_error {
                status_lower.as_str()
            } else {
                "success"
            };
            let mut result_obj = json!({
                "type": "result",
                "subtype": subtype,
                "is_error": is_error,
                "backend": "manvi",
            });
            if ev.cost_usd > 0.0 {
                result_obj["total_cost_usd"] = json!(ev.cost_usd);
            }
            if ev.truncated_by_steps {
                result_obj["truncated_by_steps"] = json!(true);
            }
            if !ev.turn_id.is_empty() {
                result_obj["turn_id"] = json!(ev.turn_id);
            }
            lines.push(result_obj.to_string());
        }
    }

    lines
}

#[derive(Default)]
struct SupervisorTracker {
    stalled: bool,
    budget_exceeded: bool,
    repeated: bool,
    truncated_by_steps: bool,
    resource_tier: String,
    cost_usd: f64,
}

impl SupervisorTracker {
    fn translate(&mut self, poll: &MaviPollResult) -> Vec<String> {
        let mut lines = Vec::new();
        let cost_changed = poll.cost_usd > 0.0 && (poll.cost_usd - self.cost_usd).abs() > 1e-9;
        let stalled_entered = poll.stalled && !self.stalled;
        let budget_entered = poll.budget_exceeded && !self.budget_exceeded;
        let repeated_entered = poll.repeated && !self.repeated;
        let truncated_entered = poll.truncated_by_steps && !self.truncated_by_steps;
        let tier_changed = !poll.resource_tier.is_empty()
            && poll.resource_tier != self.resource_tier
            && poll.resource_tier != "clear";

        if cost_changed
            || stalled_entered
            || budget_entered
            || repeated_entered
            || truncated_entered
            || tier_changed
        {
            lines.push(wire::synthetic(
                "mavi_manvi_supervisor",
                json!({
                    "cost_usd": poll.cost_usd,
                    "stalled": poll.stalled,
                    "no_progress_steps": poll.no_progress_steps,
                    "repeated": poll.repeated,
                    "truncated_by_steps": poll.truncated_by_steps,
                    "budget_exceeded": poll.budget_exceeded,
                    "resource_tier": poll.resource_tier,
                    "resource_directives": poll.resource_directives,
                    "resource_hint": poll.resource_hint,
                }),
            ));
        }

        if budget_entered {
            lines.push(wire::synthetic(
                "mavi_notice",
                json!({
                    "tone": "warn",
                    "text": format!(
                        "Manvi supervisor paused this session after exceeding its budget (${:.4}).",
                        poll.cost_usd
                    ),
                }),
            ));
        }
        if stalled_entered {
            lines.push(wire::synthetic(
                "mavi_notice",
                json!({
                    "tone": "warn",
                    "text": format!(
                        "Manvi supervisor detected a stall after {} steps without progress.",
                        poll.no_progress_steps
                    ),
                }),
            ));
        }
        if repeated_entered {
            lines.push(wire::synthetic(
                "mavi_notice",
                json!({
                    "tone": "warn",
                    "text": "Manvi supervisor detected repeated tool actions without progress.",
                }),
            ));
        }
        if truncated_entered {
            lines.push(wire::synthetic(
                "mavi_notice",
                json!({
                    "tone": "warn",
                    "text": "Manvi supervisor reached the turn step limit.",
                }),
            ));
        }

        self.stalled = poll.stalled;
        self.budget_exceeded = poll.budget_exceeded;
        self.repeated = poll.repeated;
        self.truncated_by_steps = poll.truncated_by_steps;
        if !poll.resource_tier.is_empty() {
            self.resource_tier = poll.resource_tier.clone();
        }
        if poll.cost_usd > self.cost_usd {
            self.cost_usd = poll.cost_usd;
        }

        lines
    }
}

/// Spawns a background driver thread running a `work.mavi.*` session behind
/// `manvi serve` and feeding translated Mavi `Msg` events back to `Session`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_manvi_driver(
    session_id: String,
    cwd: String,
    mode: String,
    acknowledged: bool,
    model: Option<String>,
    resume: Option<String>,
    rpc: Arc<dyn ManviRpc>,
    msg_tx: std::sync::mpsc::Sender<Msg>,
    mut ctrl_rx: tokio::sync::mpsc::UnboundedReceiver<BackendControl>,
) -> Result<(), String> {
    let validated_mode = validate_manvi_mode(&mode, acknowledged)?;
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);

    crate::supervisor::spawn_one_of_many("mavi-manvi", "mavi", move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            let _ = ready_tx.send(Err("failed to build async runtime".into()));
            let _ = msg_tx.send(Msg::Exit(("failed to build async runtime".into(), false)));
            return;
        };

        rt.block_on(async move {
            // Note: `model` is intentionally omitted from `MaviStartParams`
            // until the vendored `contracts/serve.ops.schema.json` (currently
            // pinned at Manvi dc28ce68) includes `MaviStartParams.model`.
            let start_params = MaviStartParams {
                session_id: session_id.clone(),
                provider: "manvi".to_string(),
                cwd,
                mode: validated_mode,
                acknowledge_bypass: acknowledged,
                resume,
                ..Default::default()
            };

            let start_res = {
                let rpc = Arc::clone(&rpc);
                match tokio::task::spawn_blocking(move || rpc.start(&start_params)).await {
                    Ok(Ok(res)) => res,
                    Ok(Err(err)) => {
                        let _ = ready_tx.send(Err(err.clone()));
                        let _ = msg_tx.send(Msg::Exit((err, false)));
                        return;
                    }
                    Err(err) => {
                        let msg = format!("Manvi start task failed: {err}");
                        let _ = ready_tx.send(Err(msg.clone()));
                        let _ = msg_tx.send(Msg::Exit((msg, false)));
                        return;
                    }
                }
            };

            let _ = ready_tx.send(Ok(()));

            let effective_session_id = if !start_res.session_id.is_empty() {
                start_res.session_id.clone()
            } else {
                session_id.clone()
            };
            let init_conv_id = if !start_res.provider_thread_id.is_empty() {
                start_res.provider_thread_id.clone()
            } else {
                effective_session_id.clone()
            };
            let init_model = if !start_res.model.is_empty() {
                Some(start_res.model.clone())
            } else {
                model.clone()
            };

            let _ = msg_tx.send(Msg::Line(
                json!({
                    "type": "system",
                    "subtype": "init",
                    "session_id": init_conv_id,
                    "backend": "manvi",
                    "model": init_model,
                })
                .to_string(),
            ));

            let mut after_seq: u64 = 0;
            let mut emitted_approvals: HashSet<String> = HashSet::new();
            let mut tracker = SupervisorTracker::default();
            let mut stopped = false;
            let mut exit_reason = String::from("ended");
            let mut exit_ok = true;

            loop {
                // Drain any pending control commands before polling so user
                // sends, answers, interrupts, and stops take immediate effect.
                let mut control_closed = false;
                loop {
                    match ctrl_rx.try_recv() {
                        Ok(cmd) => {
                            if handle_control(
                                cmd,
                                &effective_session_id,
                                &rpc,
                                &msg_tx,
                                &mut emitted_approvals,
                            )
                            .await
                            {
                                stopped = true;
                                break;
                            }
                        }
                        Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                        Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                            control_closed = true;
                            break;
                        }
                    }
                }
                if stopped || control_closed {
                    if stopped {
                        exit_reason = "stopped".to_string();
                        exit_ok = true;
                    }
                    break;
                }

                let poll_params = MaviPollParams {
                    session_id: effective_session_id.clone(),
                    wait_ms: Some(40),
                    after_seq: Some(after_seq),
                    max_events: Some(256),
                };
                let rpc_poll = Arc::clone(&rpc);
                let poll_fut = tokio::task::spawn_blocking(move || rpc_poll.poll(&poll_params));

                tokio::select! {
                    biased;
                    maybe_cmd = ctrl_rx.recv() => {
                        match maybe_cmd {
                            Some(cmd) => {
                                if handle_control(
                                    cmd,
                                    &effective_session_id,
                                    &rpc,
                                    &msg_tx,
                                    &mut emitted_approvals,
                                ).await {
                                    stopped = true;
                                    exit_reason = "stopped".to_string();
                                    exit_ok = true;
                                    break;
                                }
                            }
                            None => {
                                break;
                            }
                        }
                    }
                    poll_join = poll_fut => {
                        let poll = match poll_join {
                            Ok(Ok(res)) => res,
                            Ok(Err(err)) => {
                                let _ = msg_tx.send(Msg::Stderr(err.clone()));
                                exit_reason = err;
                                exit_ok = false;
                                break;
                            }
                            Err(err) => {
                                let msg = format!("Manvi poll task failed: {err}");
                                let _ = msg_tx.send(Msg::Stderr(msg.clone()));
                                exit_reason = msg;
                                exit_ok = false;
                                break;
                            }
                        };

                        if poll.next_seq > after_seq {
                            after_seq = poll.next_seq;
                        }

                        for req in &poll.pending {
                            if !req.id.is_empty()
                                && emitted_approvals.insert(req.id.clone())
                                && msg_tx.send(Msg::Line(translate_manvi_approval(req))).is_err()
                            {
                                return;
                            }
                        }

                        for ev in &poll.events {
                            for line in translate_manvi_event(ev, &mut emitted_approvals) {
                                if msg_tx.send(Msg::Line(line)).is_err() {
                                    return;
                                }
                            }
                        }

                        for line in tracker.translate(&poll) {
                            if msg_tx.send(Msg::Line(line)).is_err() {
                                return;
                            }
                        }

                        if poll.ended {
                            if !poll.exit_error.trim().is_empty() {
                                exit_reason = poll.exit_error.clone();
                                exit_ok = false;
                            } else {
                                exit_reason = "ended".to_string();
                                exit_ok = true;
                            }
                            break;
                        }

                        if !poll.has_more {
                            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
                        }
                    }
                }
            }

            if stopped {
                let stop_params = MaviControlParams {
                    session_id: effective_session_id,
                };
                let rpc_stop = Arc::clone(&rpc);
                let _ = tokio::task::spawn_blocking(move || rpc_stop.stop(&stop_params)).await;
            }

            let _ = msg_tx.send(Msg::Exit((exit_reason, exit_ok)));
        });
    })
    .map_err(|e| e.to_string())?;

    ready_rx
        .recv()
        .unwrap_or_else(|_| Err("Manvi driver exited before ready".into()))
}

async fn handle_control(
    cmd: BackendControl,
    session_id: &str,
    rpc: &Arc<dyn ManviRpc>,
    msg_tx: &std::sync::mpsc::Sender<Msg>,
    emitted_approvals: &mut HashSet<String>,
) -> bool {
    match cmd {
        BackendControl::SendTurn { text } => {
            let params = MaviSendParams {
                session_id: session_id.to_string(),
                message: text,
            };
            let rpc = Arc::clone(rpc);
            let res = tokio::task::spawn_blocking(move || rpc.send(&params)).await;
            if let Ok(Err(err)) = res {
                let _ = msg_tx.send(Msg::Stderr(err));
                let _ = msg_tx.send(Msg::Line(
                    json!({
                        "type": "result",
                        "subtype": "failed",
                        "is_error": true,
                        "backend": "manvi",
                    })
                    .to_string(),
                ));
            }
            false
        }
        BackendControl::Answer {
            request_id,
            decision,
        } => {
            emitted_approvals.remove(&request_id);
            let params = MaviAnswerParams {
                session_id: session_id.to_string(),
                request_id,
                decision: manvi_decision_str(decision).to_string(),
                answers: None,
            };
            let rpc = Arc::clone(rpc);
            let res = tokio::task::spawn_blocking(move || rpc.answer(&params)).await;
            if let Ok(Err(err)) = res {
                let _ = msg_tx.send(Msg::Stderr(err));
            }
            false
        }
        BackendControl::Interrupt => {
            let params = MaviControlParams {
                session_id: session_id.to_string(),
            };
            let rpc = Arc::clone(rpc);
            let res = tokio::task::spawn_blocking(move || rpc.interrupt(&params)).await;
            if let Ok(Err(err)) = res {
                let _ = msg_tx.send(Msg::Stderr(err));
            }
            false
        }
        BackendControl::Stop => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mavi::session::{MaviBackend, MaviPhase, MaviTarget, Session, EVENT, STATUS_EVENT};
    use crate::mavi::StartRequest;
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::time::Duration;

    #[derive(Default)]
    struct MockState {
        starts: Vec<MaviStartParams>,
        sends: Vec<MaviSendParams>,
        answers: Vec<MaviAnswerParams>,
        interrupts: Vec<MaviControlParams>,
        stops: Vec<MaviControlParams>,
        initial_poll: Option<MaviPollResult>,
        post_answer_polls: VecDeque<MaviPollResult>,
    }

    struct MockManviRpc {
        state: Mutex<MockState>,
    }

    impl MockManviRpc {
        fn new(initial_poll: MaviPollResult, post_answer_polls: Vec<MaviPollResult>) -> Self {
            Self {
                state: Mutex::new(MockState {
                    initial_poll: Some(initial_poll),
                    post_answer_polls: VecDeque::from(post_answer_polls),
                    ..Default::default()
                }),
            }
        }
    }

    impl ManviRpc for MockManviRpc {
        fn start(&self, params: &MaviStartParams) -> Result<MaviStartResult, String> {
            self.state.lock().unwrap().starts.push(params.clone());
            Ok(MaviStartResult {
                session_id: params.session_id.clone(),
                process_id: 4242,
                provider_thread_id: "manvi-thread-99".to_string(),
                model: "qwen2.5-coder:14b".to_string(),
            })
        }

        fn send(&self, params: &MaviSendParams) -> Result<MaviOkResult, String> {
            self.state.lock().unwrap().sends.push(params.clone());
            Ok(MaviOkResult { ok: true })
        }

        fn poll(&self, params: &MaviPollParams) -> Result<MaviPollResult, String> {
            let mut st = self.state.lock().unwrap();
            if !st.sends.is_empty() {
                if let Some(first) = st.initial_poll.take() {
                    return Ok(first);
                }
            }
            if !st.answers.is_empty() {
                if let Some(next) = st.post_answer_polls.pop_front() {
                    return Ok(next);
                }
            }
            Ok(MaviPollResult {
                next_seq: params.after_seq.unwrap_or(0),
                ..Default::default()
            })
        }

        fn answer(&self, params: &MaviAnswerParams) -> Result<MaviOkResult, String> {
            self.state.lock().unwrap().answers.push(params.clone());
            Ok(MaviOkResult { ok: true })
        }

        fn interrupt(&self, params: &MaviControlParams) -> Result<MaviOkResult, String> {
            self.state.lock().unwrap().interrupts.push(params.clone());
            Ok(MaviOkResult { ok: true })
        }

        fn stop(&self, params: &MaviControlParams) -> Result<MaviOkResult, String> {
            self.state.lock().unwrap().stops.push(params.clone());
            Ok(MaviOkResult { ok: true })
        }

        fn fingerprint(
            &self,
            _params: &MaviFingerprintParams,
        ) -> Result<MaviFingerprintResult, String> {
            Ok(MaviFingerprintResult::default())
        }
    }

    #[test]
    fn start_request_deserializes_manvi_backend() {
        let req: StartRequest = serde_json::from_str(
            r#"{"repoPath":"/tmp/repo","mode":"ask","backend":"manvi","model":"qwen2.5-coder:14b"}"#,
        )
        .expect("StartRequest should accept backend=manvi");
        assert_eq!(req.backend, MaviBackend::Manvi);
        assert_eq!(req.model.as_deref(), Some("qwen2.5-coder:14b"));
    }

    #[test]
    fn validate_manvi_mode_enforces_bypass_ack() {
        assert!(validate_manvi_mode("ask", false).is_ok());
        assert!(validate_manvi_mode("bypass", true).is_ok());
        assert!(validate_manvi_mode("bypass", false).is_err());
        assert!(validate_manvi_mode("ask", true).is_err());
        assert!(validate_manvi_mode("unknown", false).is_err());
    }

    #[test]
    fn spawn_manvi_with_mock_rpc_handles_stream_approval_interrupt_stop_and_telemetry() {
        let emitted: Arc<Mutex<Vec<(&'static str, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let emitted_clone = Arc::clone(&emitted);
        let emit: crate::mavi::session::Emit = Arc::new(move |name, payload| {
            emitted_clone.lock().unwrap().push((name, payload));
        });

        let rpc = Arc::new(MockManviRpc::new(
            MaviPollResult {
                events: vec![MaviEvent {
                    turn_id: "turn-1".into(),
                    text: "Inspecting repository...".into(),
                    request: Some(MaviApprovalRequest {
                        id: "req-1".into(),
                        thread_id: "manvi-thread-99".into(),
                        turn_id: "turn-1".into(),
                        kind: "command".into(),
                        payload: r#"{"command":"git status"}"#.into(),
                        digest: "sha256:abc".into(),
                    }),
                    ..Default::default()
                }],
                next_seq: 1,
                ..Default::default()
            },
            vec![MaviPollResult {
                events: vec![MaviEvent {
                    turn_id: "turn-1".into(),
                    status: "completed".into(),
                    resolved_id: "req-1".into(),
                    cost_usd: 0.0125,
                    ..Default::default()
                }],
                next_seq: 2,
                stalled: true,
                no_progress_steps: 3,
                budget_exceeded: true,
                cost_usd: 0.0125,
                resource_tier: "elevated".into(),
                resource_hint: "memory pressure".into(),
                ..Default::default()
            }],
        ));

        let session = Session::spawn_manvi_with_rpc(
            "mavi-test-1".into(),
            MaviTarget::Local {
                root: "/tmp/repo".into(),
            },
            "ask".into(),
            false,
            Some("qwen2.5-coder:14b".into()),
            None,
            Arc::clone(&rpc) as Arc<dyn ManviRpc>,
            emit,
        )
        .expect("spawn_manvi_with_rpc should succeed");

        assert_eq!(session.summary().backend, MaviBackend::Manvi);

        // Wait for system/init so conversation_id is populated.
        assert!(
            crate::test_support::wait_until(Duration::from_secs(5), || {
                session.summary().conversation_id.as_deref() == Some("manvi-thread-99")
            }),
            "timed out waiting for system/init conversation_id"
        );
        assert_eq!(
            session.summary().conversation_id.as_deref(),
            Some("manvi-thread-99")
        );

        // Send a turn; the mock delivers streaming text + an approval request.
        session.send("check status").expect("send should succeed");

        assert!(
            crate::test_support::wait_until(Duration::from_secs(5), || {
                let s = session.summary();
                s.phase == MaviPhase::Approval && s.pending > 0
            }),
            "timed out waiting for approval phase"
        );

        let summary = session.summary();
        assert_eq!(summary.phase, MaviPhase::Approval);
        assert_eq!(summary.pending, 1);

        // Answer the approval and interrupt, then wait for supervisor telemetry.
        session
            .answer("req-1", Decision::Allow, None)
            .expect("answer should succeed");
        session.interrupt().expect("interrupt should succeed");

        // Wait until the second poll's telemetry & completion are processed.
        assert!(
            crate::test_support::wait_until(Duration::from_secs(5), || {
                let events = emitted.lock().unwrap();
                events.iter().any(|(name, payload)| {
                    *name == EVENT && payload.to_string().contains("mavi_manvi_supervisor")
                })
            }),
            "timed out waiting for supervisor telemetry event"
        );

        session.stop();
        assert!(
            crate::test_support::wait_until(Duration::from_secs(5), || session.has_exited()),
            "timed out waiting for session to exit"
        );
        assert!(session.has_exited());
        assert_eq!(session.summary().phase, MaviPhase::Ended);

        let st = rpc.state.lock().unwrap();
        assert_eq!(st.starts.len(), 1);
        assert_eq!(st.starts[0].provider, "manvi");
        assert_eq!(st.sends.len(), 1);
        assert_eq!(st.sends[0].message, "check status");
        assert_eq!(st.answers.len(), 1);
        assert_eq!(st.answers[0].request_id, "req-1");
        assert_eq!(st.answers[0].decision, "allow");
        assert_eq!(st.interrupts.len(), 1);
        assert_eq!(st.stops.len(), 1);

        let events = emitted.lock().unwrap();
        assert!(events.iter().any(|(name, _)| *name == STATUS_EVENT));
        assert!(events.iter().any(|(name, payload)| {
            *name == EVENT
                && payload
                    .get("entries")
                    .and_then(Value::as_array)
                    .is_some_and(|entries| {
                        entries.iter().any(|entry| {
                            entry
                                .get("line")
                                .and_then(Value::as_str)
                                .is_some_and(|line| {
                                    line.contains("\"type\":\"assistant\"")
                                        && line.contains("Inspecting repository...")
                                })
                        })
                    })
        }));
        assert!(events.iter().any(|(name, payload)| {
            *name == EVENT && payload.to_string().contains("mavi_manvi_supervisor")
        }));
        assert!(events.iter().any(|(name, payload)| {
            *name == EVENT && payload.to_string().contains("exceeding its budget")
        }));
        assert!(events.iter().any(|(name, payload)| {
            *name == EVENT && payload.to_string().contains("detected a stall")
        }));
    }

    #[test]
    fn spawn_manvi_with_rpc_rejects_unacknowledged_bypass_before_rpc_start() {
        let emit: crate::mavi::session::Emit = Arc::new(|_, _| {});
        let rpc = Arc::new(MockManviRpc::new(MaviPollResult::default(), vec![]));
        let err = Session::spawn_manvi_with_rpc(
            "mavi-invalid-mode".into(),
            MaviTarget::Local {
                root: "/tmp/repo".into(),
            },
            "bypass".into(),
            false,
            None,
            None,
            Arc::clone(&rpc) as Arc<dyn ManviRpc>,
            emit,
        )
        .err()
        .expect("unacknowledged bypass should be rejected");
        assert!(err.contains("acknowledgement"));
        assert!(rpc.state.lock().unwrap().starts.is_empty());
    }
}
