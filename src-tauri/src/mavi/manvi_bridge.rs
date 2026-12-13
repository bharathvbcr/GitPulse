//! Interactive local Mavi supervisor bridge (`work.mavi.*`).
//!
//! Routes local `MaviBackend::Claude` and `MaviBackend::Codex` sessions through
//! `manvi serve`'s progress-aware supervisor whenever `HelloResult.ops`
//! advertises `work.mavi.start` and `HelloResult::managed_adapter(provider)`
//! returns [`ManagedAdapter::Present`].
//!
//! Preserves direct process spawning for SSH targets (`MaviTarget::Ssh`),
//! custom ACP launchers (`MaviBackend::Acp`), and legacy Manvi binaries lacking
//! `work.mavi.start`. For SSH and ACP targets, performs a pre-flight budget
//! check through `work.budget.status` when advertised.

use super::codex::BackendControl;
use super::session::{MaviBackend, MaviTarget, Msg};
use super::wire::Decision;
use crate::harness::protocol::{
    HelloResult, ManagedAdapter, MaviAnswerParams, MaviApprovalRequest, MaviEvent, MaviStartParams,
    ERR_BUDGET_EXCEEDED, OP_BUDGET_STATUS, OP_MAVI_START,
};
use crate::harness::sidecar::{self, HarnessError};
use serde_json::{json, Value};
use std::sync::mpsc::Sender;
use std::time::Duration;

/// Bounded wait per `work.mavi.poll` round-trip (Manvi clamps to 100 ms).
const MAVI_POLL_WAIT_MS: i64 = 50;

/// Maps a local `MaviBackend` to the Manvi managed provider name.
pub fn managed_provider_name(backend: MaviBackend) -> Option<&'static str> {
    match backend {
        MaviBackend::Claude => Some("claude"),
        MaviBackend::Codex => Some("codex"),
        MaviBackend::Acp => None,
    }
}

/// Returns `true` iff this Mavi session should be routed through Manvi's
/// `work.mavi.*` supervisor rather than direct process spawning.
///
/// Requirements 6 & 8:
/// - Only local (`MaviTarget::Local`) `Claude` and `Codex` sessions.
/// - `HelloResult.ops` must advertise `work.mavi.start`.
/// - `HelloResult::managed_adapter(provider)` must return `ManagedAdapter::Present`.
pub fn should_use_manvi_bridge(
    backend: MaviBackend,
    target: &MaviTarget,
    hello: &HelloResult,
) -> bool {
    if !matches!(target, MaviTarget::Local { .. }) {
        return false;
    }
    let Some(provider) = managed_provider_name(backend) else {
        return false;
    };
    sidecar::serves(hello, OP_MAVI_START)
        && hello.managed_adapter(provider) == ManagedAdapter::Present
}

/// Runs a pre-flight budget check through `work.budget.status` before launching
/// a direct-spawned SSH or ACP session.
///
/// - When `budget_group` is `None` or empty, returns `Ok(())`.
/// - When the sidecar is unavailable or predates `work.budget.status`, degrades
///   gracefully so older Manvi binaries keep working.
/// - When the budget group is exhausted (or Manvi refuses with `E_BUDGET_EXCEEDED`),
///   fails closed with a clear error message.
pub fn preflight_budget_check(budget_group: Option<&str>) -> Result<(), String> {
    let Some(group_id) = budget_group.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let hello = match sidecar::handshake() {
        Ok((_, h)) => h,
        Err(_) => return Ok(()),
    };
    if !sidecar::serves(&hello, OP_BUDGET_STATUS) {
        return Ok(());
    }
    preflight_budget_check_with(group_id, sidecar::budget_status)
}

pub(crate) fn preflight_budget_check_with<F>(
    group_id: &str,
    mut query_status: F,
) -> Result<(), String>
where
    F: FnMut(&str) -> Result<Option<crate::harness::protocol::BudgetGroupStatus>, HarnessError>,
{
    match query_status(group_id) {
        Ok(Some(status)) if status.exhausted => Err(format!(
            "{ERR_BUDGET_EXCEEDED}: budget group '{group_id}' reached its ${:.4} ceiling (spent ${:.4})",
            status.max_budget_usd, status.spent_usd
        )),
        Ok(_) => Ok(()),
        Err(HarnessError::Refused(err)) if err.code == ERR_BUDGET_EXCEEDED => Err(err.to_string()),
        // Unregistered group or transient sidecar unavailability does not block
        // standalone SSH/ACP launches unless explicitly exhausted.
        Err(_) => Ok(()),
    }
}

/// Translates one [`MaviApprovalRequest`] into Mavi's standard `control_request`
/// NDJSON line so the existing inline approval UI and `wire::Pending` work unchanged.
pub fn translate_mavi_approval(req: &MaviApprovalRequest) -> String {
    let tool_name = match req.kind.as_str() {
        "file_change" | "edit" | "write" => "Edit",
        "command" | "bash" | "shell" => "Bash",
        other if !other.is_empty() => other,
        _ => "Tool",
    };
    let parsed_payload = serde_json::from_str::<Value>(&req.payload)
        .unwrap_or_else(|_| Value::String(req.payload.clone()));
    let input = json!({
        "kind": req.kind,
        "thread_id": req.thread_id,
        "turn_id": req.turn_id,
        "digest": req.digest,
        "payload": parsed_payload,
    });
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

/// Translates one [`MaviEvent`] from `work.mavi.poll` into Mavi's standard
/// NDJSON timeline lines consumed by `Session::process`.
pub fn translate_mavi_event(ev: &MaviEvent) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(text) = ev.text.as_deref().filter(|t| !t.is_empty()) {
        lines.push(
            json!({
                "type": "stream_event",
                "event": {
                    "type": "content_block_delta",
                    "delta": { "type": "text_delta", "text": text }
                }
            })
            .to_string(),
        );
    }
    for tool in &ev.tools {
        let name = tool.name.as_deref().unwrap_or("tool");
        if tool.output.is_none() {
            let input_val = tool
                .input
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .unwrap_or_else(|| json!({ "raw": tool.input }));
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
        } else if let Some(output) = tool.output.as_deref() {
            lines.push(
                json!({
                    "type": "user",
                    "message": {
                        "role": "user",
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": tool.id,
                            "content": output,
                            "is_error": tool.status.as_deref() == Some("failed"),
                        }]
                    }
                })
                .to_string(),
            );
        }
    }
    if let Some(req) = &ev.request {
        lines.push(translate_mavi_approval(req));
    }
    if let Some(status) = ev.status.as_deref() {
        if matches!(status, "completed" | "failed" | "interrupted") {
            lines.push(
                json!({
                    "type": "result",
                    "subtype": if status == "completed" { "success" } else { status },
                    "is_error": status == "failed",
                    "total_cost_usd": ev.cost_usd,
                })
                .to_string(),
            );
        }
    }
    lines
}

/// Spawns a background driver thread running a supervised local Mavi session
/// over `work.mavi.{start,send,poll,answer,interrupt,stop}` and feeding
/// translated NDJSON lines into `Session::process`.
pub(crate) fn spawn_manvi_driver(
    start_params: MaviStartParams,
    backend: MaviBackend,
    model_hint: Option<String>,
    msg_tx: Sender<Msg>,
    mut ctrl_rx: tokio::sync::mpsc::UnboundedReceiver<BackendControl>,
) -> Result<(), String> {
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
    crate::supervisor::spawn_one_of_many("mavi-manvi", "mavi", move || {
        let session_id = start_params.session_id.clone();
        let started = match sidecar::mavi_start(&start_params) {
            Ok(res) => {
                let _ = ready_tx.send(Ok(()));
                res
            }
            Err(err) => {
                let msg = format!("Could not start supervised Mavi session: {}", err.message());
                let _ = ready_tx.send(Err(msg.clone()));
                let _ = msg_tx.send(Msg::Exit((msg, false)));
                return;
            }
        };

        let backend_name = managed_provider_name(backend).unwrap_or("claude");
        let _ = msg_tx.send(Msg::Line(
            json!({
                "type": "system",
                "subtype": "init",
                "session_id": started.provider_thread_id.as_deref().unwrap_or(&started.session_id),
                "backend": backend_name,
                "model": started.model.or(model_hint),
                "supervised": true,
            })
            .to_string(),
        ));

        loop {
            // Drain any pending host control messages before polling.
            while let Ok(ctrl) = ctrl_rx.try_recv() {
                match ctrl {
                    BackendControl::SendTurn { text } => {
                        if let Err(err) = sidecar::mavi_send(&session_id, &text) {
                            let _ = msg_tx.send(Msg::Stderr(err.message()));
                        }
                    }
                    BackendControl::Answer {
                        request_id,
                        decision,
                    } => {
                        let decision_str = match decision {
                            Decision::Allow => "allow",
                            Decision::Deny => "deny",
                        };
                        let params = MaviAnswerParams {
                            session_id: session_id.clone(),
                            request_id,
                            decision: decision_str.to_string(),
                            answers: None,
                        };
                        if let Err(err) = sidecar::mavi_answer(&params) {
                            let _ = msg_tx.send(Msg::Stderr(err.message()));
                        }
                    }
                    BackendControl::Interrupt => {
                        if let Err(err) = sidecar::mavi_interrupt(&session_id) {
                            let _ = msg_tx.send(Msg::Stderr(err.message()));
                        }
                    }
                    BackendControl::Stop => {
                        let _ = sidecar::mavi_stop(&session_id);
                        let _ = msg_tx.send(Msg::Exit(("Stopped".into(), true)));
                        return;
                    }
                }
            }

            match sidecar::mavi_poll(&session_id, Some(MAVI_POLL_WAIT_MS)) {
                Ok(poll) => {
                    for ev in &poll.events {
                        for line in translate_mavi_event(ev) {
                            if msg_tx.send(Msg::Line(line)).is_err() {
                                let _ = sidecar::mavi_stop(&session_id);
                                return;
                            }
                        }
                    }
                    if poll.ended {
                        let (reason, ok) = if poll.budget_exceeded {
                            (
                                format!("{ERR_BUDGET_EXCEEDED}: session cancelled after exceeding budget"),
                                false,
                            )
                        } else if poll.stalled {
                            ("Session stopped by Manvi supervisor due to stall".into(), false)
                        } else if let Some(err) = poll.exit_error.filter(|e| !e.is_empty()) {
                            (err, false)
                        } else {
                            ("Ended".into(), true)
                        };
                        let _ = msg_tx.send(Msg::Exit((reason, ok)));
                        return;
                    }
                }
                Err(err) => {
                    let msg = err.message();
                    let _ = msg_tx.send(Msg::Stderr(msg.clone()));
                    let _ = msg_tx.send(Msg::Exit((msg, false)));
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    })
    .map_err(|e| e.to_string())?;

    ready_rx
        .recv()
        .map_err(|_| "Manvi Mavi driver terminated before starting".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::protocol::{BudgetGroupStatus, MaviTool, WireError};

    fn hello_with(ops: &[&str], providers: Option<&[&str]>) -> HelloResult {
        HelloResult {
            protocol: 1,
            ops: ops.iter().map(|s| (*s).to_string()).collect(),
            posture: "host".into(),
            managed_providers: providers.map(|p| p.iter().map(|s| (*s).to_string()).collect()),
            ..Default::default()
        }
    }

    #[test]
    fn routing_uses_manvi_only_for_local_claude_and_codex_when_advertised_and_present() {
        let local = MaviTarget::Local {
            root: "/tmp/repo".into(),
        };
        let ssh = MaviTarget::Ssh {
            host: "devbox".into(),
            dir: "/repo".into(),
        };
        let full_hello = hello_with(&[OP_MAVI_START], Some(&["claude", "codex"]));

        assert!(should_use_manvi_bridge(
            MaviBackend::Claude,
            &local,
            &full_hello
        ));
        assert!(should_use_manvi_bridge(
            MaviBackend::Codex,
            &local,
            &full_hello
        ));
        // SSH and ACP always preserve direct spawning.
        assert!(!should_use_manvi_bridge(
            MaviBackend::Claude,
            &ssh,
            &full_hello
        ));
        assert!(!should_use_manvi_bridge(
            MaviBackend::Acp,
            &local,
            &full_hello
        ));

        // Legacy Manvi without work.mavi.start falls back to direct spawn.
        let legacy_hello = hello_with(&["hello"], Some(&["claude", "codex"]));
        assert!(!should_use_manvi_bridge(
            MaviBackend::Claude,
            &local,
            &legacy_hello
        ));
        assert!(!should_use_manvi_bridge(
            MaviBackend::Codex,
            &local,
            &legacy_hello
        ));

        // Manvi with codex-only adapter routes codex but not claude.
        let codex_only = hello_with(&[OP_MAVI_START], Some(&["codex"]));
        assert!(!should_use_manvi_bridge(
            MaviBackend::Claude,
            &local,
            &codex_only
        ));
        assert!(should_use_manvi_bridge(
            MaviBackend::Codex,
            &local,
            &codex_only
        ));

        // Manvi that did not report managed_providers (Unknown) falls back to direct spawn.
        let unknown = hello_with(&[OP_MAVI_START], None);
        assert!(!should_use_manvi_bridge(
            MaviBackend::Claude,
            &local,
            &unknown
        ));
    }

    #[test]
    fn preflight_budget_check_allows_unexhausted_and_refuses_exhausted() {
        let ok = preflight_budget_check_with("grp-1", |_| {
            Ok(Some(BudgetGroupStatus {
                group_id: "grp-1".into(),
                max_budget_usd: 10.0,
                spent_usd: 2.5,
                remaining_usd: 7.5,
                active_runs: 1,
                exhausted: false,
            }))
        });
        assert!(ok.is_ok());

        let exhausted = preflight_budget_check_with("grp-1", |_| {
            Ok(Some(BudgetGroupStatus {
                group_id: "grp-1".into(),
                max_budget_usd: 10.0,
                spent_usd: 10.0,
                remaining_usd: 0.0,
                active_runs: 0,
                exhausted: true,
            }))
        });
        assert!(exhausted.unwrap_err().contains(ERR_BUDGET_EXCEEDED));

        let refused = preflight_budget_check_with("grp-1", |_| {
            Err(HarnessError::Refused(WireError {
                code: ERR_BUDGET_EXCEEDED.into(),
                message: "cap reached".into(),
                retryable: false,
            }))
        });
        assert!(refused.unwrap_err().contains(ERR_BUDGET_EXCEEDED));
    }

    #[test]
    fn translates_mavi_events_into_ndjson_timeline() {
        let ev = MaviEvent {
            turn_id: Some("turn-1".into()),
            text: Some("hello world".into()),
            status: Some("completed".into()),
            tools: vec![MaviTool {
                id: "tool-1".into(),
                name: Some("Bash".into()),
                status: Some("running".into()),
                input: Some(r#"{"command":"ls"}"#.into()),
                ..Default::default()
            }],
            request: Some(MaviApprovalRequest {
                id: "req-1".into(),
                kind: "command".into(),
                payload: r#"{"command":"rm -rf tmp"}"#.into(),
                ..Default::default()
            }),
            cost_usd: 0.42,
            ..Default::default()
        };
        let lines = translate_mavi_event(&ev);
        assert_eq!(lines.len(), 4);
        assert!(lines[0].contains("text_delta"));
        assert!(lines[1].contains("tool_use"));
        assert!(lines[2].contains("control_request"));
        assert!(lines[3].contains("0.42"));
    }
}
