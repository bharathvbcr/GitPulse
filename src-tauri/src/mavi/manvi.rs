//! Manvi (`manvi serve` sidecar `work.mavi.*`) backend bridge for Mavi.
//!
//! Drives a local interactive Mavi session over the existing `manvi serve`
//! sidecar RPC plane (`work.mavi.{start,send,poll,answer,interrupt,stop}`)
//! and translates buffered events, approval requests, and supervisor telemetry
//! into Mavi's standard NDJSON timeline and `wire::Pending` approval model.

use crate::harness::protocol::{
    MaviAnswerParams, MaviApprovalRequest, MaviControlParams, MaviEvent, MaviPollParams,
    MaviPollResult, MaviSendParams, MaviStartParams,
};
use crate::harness::sidecar;
use serde_json::{json, Value};
use std::time::Duration;

const POLL_WAIT_MS: u64 = 25;
const POLL_MAX_EVENTS: usize = 256;
const IDLE_SLEEP: Duration = Duration::from_millis(15);

/// Launch configuration for a `MaviBackend::Manvi` session.
#[derive(Debug, Clone)]
pub(crate) struct ManviLaunchConfig {
    pub session_id: String,
    pub cwd: String,
    pub mode: String,
    pub model: Option<String>,
    pub acknowledged: bool,
    pub resume: Option<String>,
}

/// Enforces the shared fail-closed permission mode policy before starting a
/// Manvi session.
pub fn validate_manvi_mode(mode: &str, acknowledged: bool) -> Result<&str, String> {
    if mode == "bypass" && !acknowledged {
        return Err("Bypass mode requires explicit acknowledgement.".into());
    }
    if mode != "bypass" && acknowledged {
        return Err("Only bypass mode takes an acknowledgement.".into());
    }
    match mode {
        "inspect" | "ask" | "plan" | "edit" | "preapproved" | "auto_review" | "bypass" => Ok(mode),
        other => Err(format!("Unsupported permission mode for Manvi: {other}")),
    }
}

/// Maps Mavi's `allow`/`deny` decision onto `work.mavi.answer`'s decision wire value.
pub(crate) fn manvi_decision_from_mavi(decision: super::wire::Decision) -> &'static str {
    match decision {
        super::wire::Decision::Allow => "allow",
        super::wire::Decision::Deny => "deny",
    }
}

/// Translates a `MaviApprovalRequest` into Mavi's `control_request`
/// (`can_use_tool`) wire format so `wire::Pending` and the Mavi UI handle it
/// uniformly.
///
/// Maps supported edit/command payload fields onto the top-level `input` shape
/// expected by `MaviApproval.svelte` and `changes.ts`, keeping Manvi metadata
/// under `_manvi`. Edit requests whose payload does not supply `new_string`
/// use the non-edit `"FileChange"` tool name so the UI renders the raw payload
/// visibly instead of suppressing the fallback.
pub fn translate_manvi_approval(req: &MaviApprovalRequest) -> String {
    let parsed_payload = serde_json::from_str::<Value>(&req.payload).unwrap_or(Value::Null);
    let payload_obj = parsed_payload.as_object();
    let has_edit_fields = payload_obj
        .and_then(|obj| obj.get("new_string"))
        .and_then(Value::as_str)
        .is_some();

    let tool_name = match req.kind.as_str() {
        "file_change" | "edit" | "patch" => {
            if has_edit_fields {
                "Edit"
            } else {
                "FileChange"
            }
        }
        "command" | "exec" | "bash" => "Bash",
        other if !other.is_empty() => other,
        _ => "Tool",
    };

    let mut input_map = serde_json::Map::new();
    const PROMOTED_KEYS: &[&str] = &[
        "file_path",
        "old_string",
        "new_string",
        "content",
        "command",
        "description",
    ];
    if let Some(obj) = payload_obj {
        let mut has_extra = false;
        for (k, v) in obj {
            if PROMOTED_KEYS.contains(&k.as_str()) {
                input_map.insert(k.clone(), v.clone());
            } else {
                has_extra = true;
            }
        }
        if has_extra || tool_name == "FileChange" {
            input_map.insert("payload".to_string(), parsed_payload);
        }
    } else if !parsed_payload.is_null() {
        input_map.insert("payload".to_string(), parsed_payload);
    } else if !req.payload.is_empty() {
        input_map.insert("payload".to_string(), Value::String(req.payload.clone()));
    }
    input_map.insert(
        "_manvi".to_string(),
        json!({
            "kind": req.kind,
            "thread_id": req.thread_id,
            "turn_id": req.turn_id,
            "digest": req.digest,
        }),
    );

    json!({
        "type": "control_request",
        "request_id": req.id,
        "request": {
            "subtype": "can_use_tool",
            "tool_name": tool_name,
            "input": Value::Object(input_map),
            "tool_use_id": req.id,
        }
    })
    .to_string()
}

/// Translates one buffered [`MaviEvent`] from `work.mavi.poll` into Mavi NDJSON
/// timeline lines.
pub fn translate_manvi_event(ev: &MaviEvent) -> Vec<String> {
    let mut lines = Vec::new();

    if !ev.text.is_empty() {
        lines.push(
            json!({
                "type": "stream_event",
                "event": {
                    "type": "content_block_delta",
                    "delta": { "type": "text_delta", "text": ev.text }
                }
            })
            .to_string(),
        );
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

    for tool in &ev.tools {
        let name = if tool.name.is_empty() {
            "tool"
        } else {
            tool.name.as_str()
        };
        let input_val = if tool.input.is_empty() {
            json!({})
        } else {
            serde_json::from_str::<Value>(&tool.input)
                .unwrap_or_else(|_| json!({ "raw": tool.input }))
        };
        lines.push(
            json!({
                "type": "assistant",
                "message": {
                    "role": "assistant",
                    "content": [{
                        "type": "tool_use",
                        "id": tool.id,
                        "name": name,
                        "input": input_val,
                    }]
                }
            })
            .to_string(),
        );
        if !tool.output.is_empty()
            || matches!(tool.status.as_str(), "completed" | "failed" | "error")
        {
            let is_error = matches!(tool.status.as_str(), "failed" | "error");
            lines.push(
                json!({
                    "type": "user",
                    "message": {
                        "role": "user",
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": tool.id,
                            "content": tool.output,
                            "is_error": is_error,
                        }]
                    }
                })
                .to_string(),
            );
        }
    }

    if let Some(req) = &ev.request {
        lines.push(translate_manvi_approval(req));
    }

    let status = ev.status.trim().to_ascii_lowercase();
    let terminal = matches!(
        status.as_str(),
        "completed" | "done" | "success" | "failed" | "error" | "interrupted" | "cancelled"
    );
    if terminal || ev.truncated_by_steps {
        let status_is_error = matches!(
            status.as_str(),
            "failed" | "error" | "interrupted" | "cancelled"
        );
        let is_error = status_is_error || ev.truncated_by_steps;
        let subtype = if status_is_error {
            status.as_str()
        } else if ev.truncated_by_steps {
            "error_max_turns"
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
        lines.push(result_obj.to_string());
    }

    lines
}

/// Tracks supervisor telemetry changes across `work.mavi.poll` responses so
/// repeated status flags emit a notice only on state transitions.
#[derive(Default)]
struct TelemetryState {
    stalled: bool,
    budget_exceeded: bool,
    last_resource_hint: String,
}

impl TelemetryState {
    fn diff_lines(&mut self, poll: &MaviPollResult) -> Vec<String> {
        let mut lines = Vec::new();
        if poll.stalled && !self.stalled {
            self.stalled = true;
            lines.push(super::wire::synthetic(
                "mavi_notice",
                json!({
                    "kind": "manvi_stalled",
                    "no_progress_steps": poll.no_progress_steps,
                    "repeated": poll.repeated,
                    "message": "Manvi supervisor detected no progress on this turn.",
                }),
            ));
        } else if !poll.stalled {
            self.stalled = false;
        }
        if poll.budget_exceeded && !self.budget_exceeded {
            self.budget_exceeded = true;
            lines.push(super::wire::synthetic(
                "mavi_notice",
                json!({
                    "kind": "manvi_budget_exceeded",
                    "cost_usd": poll.cost_usd,
                    "message": "Manvi session budget limit reached.",
                }),
            ));
        }
        let hint = poll.resource_hint.trim();
        if !hint.is_empty() && hint != self.last_resource_hint {
            self.last_resource_hint = hint.to_string();
            lines.push(super::wire::synthetic(
                "mavi_notice",
                json!({
                    "kind": "manvi_resource_hint",
                    "resource_tier": poll.resource_tier,
                    "message": hint,
                }),
            ));
        }
        lines
    }
}

/// Spawns a background driver thread running a supervised `manvi serve` Mavi
/// session and feeding translated Mavi `Msg` events back to `Session::process`.
pub(crate) fn spawn_manvi_driver(
    cfg: ManviLaunchConfig,
    msg_tx: std::sync::mpsc::Sender<super::session::Msg>,
    mut ctrl_rx: tokio::sync::mpsc::UnboundedReceiver<super::codex::BackendControl>,
) -> Result<(), String> {
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
    crate::supervisor::spawn_one_of_many("mavi-manvi", "mavi", move || {
        // Note: `model` is intentionally omitted from `work.mavi.start` until
        // Manvi re-vendors `MaviStartParams.model` into `contracts/serve.ops.schema.json`.
        let start_params = MaviStartParams {
            session_id: cfg.session_id.clone(),
            provider: "manvi".to_string(),
            cwd: cfg.cwd.clone(),
            mode: cfg.mode.clone(),
            acknowledge_bypass: cfg.acknowledged,
            resume: cfg.resume.clone(),
            max_turns: None,
            max_budget_usd: None,
            stall_limit: None,
            budget_group: None,
        };
        let started = match sidecar::mavi_start(&start_params) {
            Ok(res) => {
                let _ = ready_tx.send(Ok(()));
                res
            }
            Err(err) => {
                let msg = format!("Could not start Manvi session: {}", err.message());
                let _ = ready_tx.send(Err(msg.clone()));
                let _ = msg_tx.send(super::session::Msg::Exit((msg, false)));
                return;
            }
        };

        let remote_session_id = if started.session_id.trim().is_empty() {
            cfg.session_id.clone()
        } else {
            started.session_id.clone()
        };
        let conversation_id = if !started.provider_thread_id.trim().is_empty() {
            started.provider_thread_id.clone()
        } else {
            remote_session_id.clone()
        };
        let resolved_model = if !started.model.trim().is_empty() {
            Some(started.model.clone())
        } else {
            cfg.model.clone()
        };
        let _ = msg_tx.send(super::session::Msg::Line(
            json!({
                "type": "system",
                "subtype": "init",
                "session_id": conversation_id,
                "backend": "manvi",
                "model": resolved_model,
            })
            .to_string(),
        ));

        let mut after_seq: Option<u64> = None;
        let mut telemetry = TelemetryState::default();
        let mut stopped = false;

        loop {
            // Drain any pending synchronous controls before polling.
            while let Ok(cmd) = ctrl_rx.try_recv() {
                match cmd {
                    super::codex::BackendControl::SendTurn { text } => {
                        let res = sidecar::mavi_send(&MaviSendParams {
                            session_id: remote_session_id.clone(),
                            message: text,
                        });
                        if let Err(err) = res {
                            let _ = msg_tx.send(super::session::Msg::Stderr(err.message()));
                            let _ = msg_tx.send(super::session::Msg::Line(
                                json!({
                                    "type": "result",
                                    "subtype": "failed",
                                    "is_error": true,
                                    "backend": "manvi",
                                })
                                .to_string(),
                            ));
                        }
                    }
                    super::codex::BackendControl::Answer {
                        request_id,
                        decision,
                    } => {
                        let res = sidecar::mavi_answer(&MaviAnswerParams {
                            session_id: remote_session_id.clone(),
                            request_id,
                            decision: manvi_decision_from_mavi(decision).to_string(),
                            answers: None,
                        });
                        if let Err(err) = res {
                            let _ = msg_tx.send(super::session::Msg::Stderr(err.message()));
                        }
                    }
                    super::codex::BackendControl::Interrupt => {
                        let res = sidecar::mavi_interrupt(&MaviControlParams {
                            session_id: remote_session_id.clone(),
                        });
                        if let Err(err) = res {
                            let _ = msg_tx.send(super::session::Msg::Stderr(err.message()));
                        }
                    }
                    super::codex::BackendControl::Stop => {
                        stopped = true;
                        let _ = sidecar::mavi_stop(&MaviControlParams {
                            session_id: remote_session_id.clone(),
                        });
                        break;
                    }
                }
            }

            if stopped {
                break;
            }

            match sidecar::mavi_poll(&MaviPollParams {
                session_id: remote_session_id.clone(),
                wait_ms: Some(POLL_WAIT_MS),
                after_seq,
                max_events: Some(POLL_MAX_EVENTS),
            }) {
                Ok(poll) => {
                    if poll.next_seq > 0 {
                        after_seq = Some(poll.next_seq);
                    }
                    let mut emitted_any = false;
                    for ev in &poll.events {
                        for line in translate_manvi_event(ev) {
                            emitted_any = true;
                            if msg_tx.send(super::session::Msg::Line(line)).is_err() {
                                let _ = sidecar::mavi_stop(&MaviControlParams {
                                    session_id: remote_session_id.clone(),
                                });
                                return;
                            }
                        }
                    }
                    for line in telemetry.diff_lines(&poll) {
                        emitted_any = true;
                        if msg_tx.send(super::session::Msg::Line(line)).is_err() {
                            let _ = sidecar::mavi_stop(&MaviControlParams {
                                session_id: remote_session_id.clone(),
                            });
                            return;
                        }
                    }
                    if poll.ended {
                        let reason = if poll.exit_error.trim().is_empty() {
                            "ended".to_string()
                        } else {
                            poll.exit_error.clone()
                        };
                        let ok = poll.exit_error.trim().is_empty();
                        let _ = msg_tx.send(super::session::Msg::Exit((reason, ok)));
                        return;
                    }
                    if !emitted_any && !poll.has_more {
                        std::thread::sleep(IDLE_SLEEP);
                    }
                }
                Err(err) => {
                    let msg = err.message();
                    let _ = msg_tx.send(super::session::Msg::Stderr(msg.clone()));
                    let _ = msg_tx.send(super::session::Msg::Exit((msg, false)));
                    return;
                }
            }
        }

        let _ = msg_tx.send(super::session::Msg::Exit((
            if stopped { "stopped" } else { "ended" }.to_string(),
            stopped,
        )));
    })
    .map_err(|e| e.to_string())?;

    ready_rx
        .recv()
        .map_err(|_| "Manvi driver exited before reporting startup status.".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_manvi_mode_enforces_bypass_acknowledgement() {
        assert!(validate_manvi_mode("ask", false).is_ok());
        assert!(validate_manvi_mode("edit", false).is_ok());
        assert!(validate_manvi_mode("bypass", false).is_err());
        assert!(validate_manvi_mode("ask", true).is_err());
        assert!(validate_manvi_mode("bypass", true).is_ok());
        assert!(validate_manvi_mode("unknown", false).is_err());
    }

    #[test]
    fn translate_manvi_event_emits_text_approval_and_result() {
        let ev = MaviEvent {
            turn_id: "t-1".into(),
            text: "Hello from Manvi".into(),
            status: "completed".into(),
            request: Some(MaviApprovalRequest {
                id: "req-1".into(),
                thread_id: "thr-1".into(),
                turn_id: "t-1".into(),
                kind: "command".into(),
                payload: r#"{"command":"ls"}"#.into(),
                digest: "sha256:abc".into(),
            }),
            cost_usd: 0.0125,
            ..Default::default()
        };
        let lines = translate_manvi_event(&ev);
        assert!(lines.iter().any(|l| l.contains("text_delta")));
        assert!(lines.iter().any(|l| l.contains("control_request")));
        assert!(lines
            .iter()
            .any(|l| l.contains("\"type\":\"result\"") && l.contains("0.0125")));
    }

    #[test]
    fn translate_manvi_approval_exposes_edit_and_bash_fields_and_falls_back_on_unsupported_edit() {
        let edit_req = MaviApprovalRequest {
            id: "req-edit".into(),
            thread_id: "thr-1".into(),
            turn_id: "t-1".into(),
            kind: "file_change".into(),
            payload: r#"{"file_path":"/repo/a.rs","old_string":"old","new_string":"new"}"#.into(),
            digest: "sha256:edit".into(),
        };
        let edit_val: Value =
            serde_json::from_str(&translate_manvi_approval(&edit_req)).expect("valid json");
        assert_eq!(edit_val["request"]["tool_name"], "Edit");
        assert_eq!(edit_val["request"]["input"]["file_path"], "/repo/a.rs");
        assert_eq!(edit_val["request"]["input"]["old_string"], "old");
        assert_eq!(edit_val["request"]["input"]["new_string"], "new");
        assert_eq!(
            edit_val["request"]["input"]["_manvi"]["kind"],
            "file_change"
        );

        let patch_req = MaviApprovalRequest {
            id: "req-patch".into(),
            thread_id: "thr-1".into(),
            turn_id: "t-1".into(),
            kind: "patch".into(),
            payload: r#"{"diff":"--- a\n+++ b"}"#.into(),
            digest: "sha256:patch".into(),
        };
        let patch_val: Value =
            serde_json::from_str(&translate_manvi_approval(&patch_req)).expect("valid json");
        assert_eq!(patch_val["request"]["tool_name"], "FileChange");
        assert_eq!(
            patch_val["request"]["input"]["payload"]["diff"],
            "--- a\n+++ b"
        );

        let bash_req = MaviApprovalRequest {
            id: "req-cmd".into(),
            thread_id: "thr-1".into(),
            turn_id: "t-1".into(),
            kind: "command".into(),
            payload: r#"{"command":"cargo test","description":"run tests"}"#.into(),
            digest: "sha256:cmd".into(),
        };
        let bash_val: Value =
            serde_json::from_str(&translate_manvi_approval(&bash_req)).expect("valid json");
        assert_eq!(bash_val["request"]["tool_name"], "Bash");
        assert_eq!(bash_val["request"]["input"]["command"], "cargo test");
        assert_eq!(bash_val["request"]["input"]["description"], "run tests");
    }

    #[test]
    fn translate_manvi_event_reports_truncated_by_steps_as_error_max_turns() {
        let ev = MaviEvent {
            turn_id: "t-limit".into(),
            truncated_by_steps: true,
            ..Default::default()
        };
        let lines = translate_manvi_event(&ev);
        assert_eq!(lines.len(), 1);
        let result: Value = serde_json::from_str(&lines[0]).expect("valid result json");
        assert_eq!(result["type"], "result");
        assert_eq!(result["subtype"], "error_max_turns");
        assert_eq!(result["is_error"], true);
        assert_eq!(result["truncated_by_steps"], true);
    }

    #[cfg(unix)]
    #[test]
    fn manvi_session_drives_all_work_mavi_ops_and_emits_events() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::{Arc, Mutex};

        let serial = crate::harness::sidecar::test_serial();
        let tmp = tempfile::tempdir().expect("tempdir");
        let log_path = tmp.path().join("ops.log");
        let script_path = tmp.path().join("mock-manvi.py");

        let script = format!(
            r#"#!/usr/bin/env python3
import json, sys

log_path = {log_path:?}
state = {{"sent": False, "answered": False, "interrupted": False, "stopped": False, "seq": 0}}

def log_op(op, params):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps({{"op": op, "params": params}}) + "\n")

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    req = json.loads(raw)
    rid = req.get("id", "")
    op = req.get("op", "")
    params = req.get("params") or {{}}
    log_op(op, params)
    if op == "hello":
        res = {{
            "protocol": 1,
            "ops": [
                "work.mavi.start",
                "work.mavi.send",
                "work.mavi.poll",
                "work.mavi.answer",
                "work.mavi.interrupt",
                "work.mavi.stop",
            ],
            "posture": "local",
        }}
    elif op == "work.mavi.start":
        res = {{
            "session_id": params.get("session_id", "sess-1"),
            "process_id": 4242,
            "provider_thread_id": "manvi-thr-1",
            "model": params.get("model") or "manvi-default",
        }}
    elif op == "work.mavi.send":
        state["sent"] = True
        res = {{"ok": True}}
    elif op == "work.mavi.answer":
        state["answered"] = True
        res = {{"ok": True}}
    elif op == "work.mavi.interrupt":
        state["interrupted"] = True
        res = {{"ok": True}}
    elif op == "work.mavi.stop":
        state["stopped"] = True
        res = {{"ok": True}}
    elif op == "work.mavi.poll":
        events = []
        if state["sent"] and state["seq"] == 0:
            state["seq"] = 1
            events.append({{
                "turn_id": "turn-1",
                "text": "Mock Manvi reply",
                "request": {{
                    "id": "appr-1",
                    "thread_id": "manvi-thr-1",
                    "turn_id": "turn-1",
                    "kind": "command",
                    "payload": "{{\"command\":\"echo ok\"}}",
                    "digest": "sha256:1234",
                }},
            }})
        elif state["answered"] and state["seq"] == 1:
            state["seq"] = 2
            events.append({{
                "turn_id": "turn-1",
                "status": "completed",
                "cost_usd": 0.02,
            }})
        res = {{
            "events": events,
            "ended": False,
            "next_seq": state["seq"],
            "has_more": False,
            "resource_hint": "eco" if state["seq"] >= 1 else "",
        }}
    else:
        res = {{"ok": True}}
    sys.stdout.write(json.dumps({{"id": rid, "ok": True, "result": res}}) + "\n")
    sys.stdout.flush()
"#,
            log_path = log_path.to_string_lossy()
        );
        std::fs::write(&script_path, script).expect("write mock manvi");
        let mut perms = std::fs::metadata(&script_path).expect("stat").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script_path, perms).expect("chmod");

        let _binding = crate::harness::sidecar::bind_test_binary(
            &serial,
            script_path.to_string_lossy().to_string(),
        );

        let emitted: Arc<Mutex<Vec<(&'static str, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let emitted_cb = Arc::clone(&emitted);
        let emit: super::super::session::Emit = Arc::new(move |name, payload| {
            emitted_cb
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push((name, payload));
        });

        let session = super::super::session::Session::spawn_manvi(
            "mavi-test-1".to_string(),
            super::super::session::MaviTarget::Local {
                root: tmp.path().to_string_lossy().to_string(),
            },
            "ask".to_string(),
            Some("manvi-pro".to_string()),
            tmp.path().to_string_lossy().to_string(),
            false,
            emit,
            None,
        )
        .expect("spawn_manvi");

        assert_eq!(
            session.summary().backend,
            super::super::session::MaviBackend::Manvi
        );

        session.send("Run the check").expect("send turn");

        // Wait until the approval request is received and registered in Session.
        assert!(
            crate::test_support::wait_until(Duration::from_secs(5), || {
                emitted
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .iter()
                    .any(|(name, payload)| {
                        *name == super::super::session::EVENT
                            && payload.to_string().contains("appr-1")
                    })
            }),
            "expected approval request appr-1 to be emitted"
        );

        session
            .answer("appr-1", super::super::wire::Decision::Allow, None)
            .expect("answer approval");

        // Wait until completion result arrives.
        assert!(
            crate::test_support::wait_until(Duration::from_secs(5), || {
                emitted
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .iter()
                    .any(|(name, payload)| {
                        *name == super::super::session::EVENT
                            && payload.to_string().contains("0.02")
                    })
            }),
            "expected completion result to be emitted"
        );

        // Start a second turn so the session is in `Working` phase when testing interrupt.
        session
            .send("Second turn to interrupt")
            .expect("send second turn");
        session.interrupt().expect("interrupt");
        assert!(
            crate::test_support::wait_until(Duration::from_secs(5), || {
                std::fs::read_to_string(&log_path)
                    .map(|text| text.contains("work.mavi.interrupt"))
                    .unwrap_or(false)
            }),
            "expected work.mavi.interrupt to be dispatched before stop"
        );
        session.stop();

        assert!(
            crate::test_support::wait_until(Duration::from_secs(5), || session.has_exited()),
            "session should exit after stop"
        );

        let log_text = std::fs::read_to_string(&log_path).expect("read ops log");
        let ops: Vec<Value> = log_text
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .collect();
        let op_names: Vec<&str> = ops
            .iter()
            .filter_map(|v| v.get("op").and_then(Value::as_str))
            .collect();

        for required in [
            "work.mavi.start",
            "work.mavi.send",
            "work.mavi.poll",
            "work.mavi.answer",
            "work.mavi.interrupt",
            "work.mavi.stop",
        ] {
            assert!(
                op_names.contains(&required),
                "expected op {required} in {op_names:?}"
            );
        }

        let start_call = ops
            .iter()
            .find(|v| v.get("op").and_then(Value::as_str) == Some("work.mavi.start"))
            .expect("work.mavi.start logged");
        assert_eq!(
            start_call
                .pointer("/params/provider")
                .and_then(Value::as_str),
            Some("manvi")
        );
        assert_eq!(
            start_call.pointer("/params/mode").and_then(Value::as_str),
            Some("ask")
        );
        assert!(
            start_call.pointer("/params/model").is_none(),
            "model must not be sent until Manvi re-vendors MaviStartParams.model"
        );

        let events = emitted.lock().unwrap_or_else(|p| p.into_inner());
        assert!(
            events
                .iter()
                .any(|(name, _)| *name == super::super::session::EVENT),
            "expected mavi-event emissions"
        );
        assert!(
            events
                .iter()
                .any(|(name, _)| *name == super::super::session::STATUS_EVENT),
            "expected mavi-status emissions"
        );
    }
}
