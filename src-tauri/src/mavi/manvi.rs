//! Native local-LLM backend driver (`MaviBackend::Manvi`) for Mavi.
//!
//! Runs multi-turn coding chats against a local loopback OpenAI-compatible
//! model server (Ollama, vLLM, LM Studio, llama.cpp) discovered by Manvi's
//! `local.scan` and probed with `capability.probe`. Every turn is wrapped in
//! `chat.prepare` and `chat.settle`, every mutating tool call (`Bash`, `Edit`,
//! `Write`) is routed through Mavi's `control_request` (`can_use_tool`) flow
//! so it receives the same Manvi policy middleware verdict as Claude, Codex,
//! and ACP threads, and `chat.forget` cleans up session state on stop.
//!
//! Strictly loopback-only: all model HTTP requests pass through
//! `crate::ai::http::parse_base_url` and `crate::ai::http::request`, which
//! refuse non-loopback hosts, HTTPS, and embedded credentials.

use super::codex::BackendControl;
use super::session::Msg;
use super::wire::Decision;
use crate::ai::http;
use crate::harness::protocol::{
    PrepareResult, ProbeResult, ScanResult, SettleResult, OP_CAPABILITY_PROBE, OP_CHAT_FORGET,
    OP_CHAT_PREPARE, OP_CHAT_SETTLE,
};
use crate::harness::sidecar;
use serde_json::{json, Value};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const COMPLETION_TIMEOUT: Duration = Duration::from_secs(120);
const TOOL_COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_CONTEXT_WINDOW: i64 = 16_384;
const DEFAULT_RESERVED_OUTPUT: i64 = 2_048;
const MAX_TOOL_ROUNDS: usize = 8;
const MAX_READ_BYTES: usize = 256 * 1024;
const SUBSYSTEM: &str = "mavi";

/// Launch parameters for a `MaviBackend::Manvi` session.
#[derive(Debug, Clone)]
pub(crate) struct ManviLaunchConfig {
    pub root: String,
    pub mode: String,
    pub model: Option<String>,
    pub base_url: Option<String>,
}

/// One OpenAI-compatible completion response from a local loopback server.
#[derive(Debug, Clone, Default)]
pub(crate) struct LocalCompletion {
    pub content: String,
    pub reasoning: String,
    pub finish_reason: String,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub tool_calls: Vec<LocalToolCall>,
}

/// One tool call returned by the local model server.
#[derive(Debug, Clone)]
pub(crate) struct LocalToolCall {
    pub id: String,
    pub name: String,
    pub input: Value,
}

/// One message kept in the multi-turn local-LLM conversation.
#[derive(Debug, Clone)]
pub(crate) struct ChatMessage {
    pub role: String,
    pub content: String,
    pub tool_call_id: Option<String>,
    pub tool_calls: Option<Value>,
}

/// Sidecar + loopback HTTP seam, abstracted for deterministic unit tests.
pub(crate) trait ManviRuntime: Send + Sync + 'static {
    fn scan_local(&self) -> Result<ScanResult, String>;
    fn probe_model(&self, base_url: &str, model: &str) -> Result<ProbeResult, String>;
    fn chat_prepare(
        &self,
        session_id: &str,
        system: &str,
        messages: &[ChatMessage],
        context_window: i64,
        reserved_output: i64,
        observed_prompt_tokens: i64,
    ) -> Result<PrepareResult, String>;
    fn complete(
        &self,
        base_url: &str,
        model: &str,
        system: &str,
        messages: &[ChatMessage],
        max_tokens: i64,
        with_tools: bool,
    ) -> Result<LocalCompletion, String>;
    fn chat_settle(
        &self,
        completion: &LocalCompletion,
        max_output: i64,
    ) -> Result<SettleResult, String>;
    fn chat_forget(&self, session_id: &str);
}

/// Live runtime backed by `manvi serve` sidecar ops and loopback HTTP.
pub(crate) struct LiveManviRuntime;

impl ManviRuntime for LiveManviRuntime {
    fn scan_local(&self) -> Result<ScanResult, String> {
        crate::ai::scan_local_servers()
    }

    fn probe_model(&self, base_url: &str, model: &str) -> Result<ProbeResult, String> {
        let endpoint = http::parse_base_url(base_url)?;
        let params = json!({
            "base_url": endpoint.base_url(),
            "model": model,
            "timeout_ms": 3000,
        });
        sidecar::call_typed::<ProbeResult>(
            OP_CAPABILITY_PROBE,
            params,
            sidecar::DEFAULT_CALL_TIMEOUT,
        )
        .map_err(|e| e.message())
    }

    fn chat_prepare(
        &self,
        session_id: &str,
        system: &str,
        messages: &[ChatMessage],
        context_window: i64,
        reserved_output: i64,
        observed_prompt_tokens: i64,
    ) -> Result<PrepareResult, String> {
        let wire_messages: Vec<Value> = messages
            .iter()
            .map(|m| json!({ "role": m.role, "text": m.content }))
            .collect();
        let params = json!({
            "session_id": session_id,
            "system": system,
            "messages": wire_messages,
            "context_window": context_window,
            "reserved_output": reserved_output,
            "observed_prompt_tokens": observed_prompt_tokens,
        });
        sidecar::call_typed::<PrepareResult>(OP_CHAT_PREPARE, params, sidecar::DEFAULT_CALL_TIMEOUT)
            .map_err(|e| e.message())
    }

    fn complete(
        &self,
        base_url: &str,
        model: &str,
        system: &str,
        messages: &[ChatMessage],
        max_tokens: i64,
        with_tools: bool,
    ) -> Result<LocalCompletion, String> {
        // Strictly loopback: refuses remote hosts, HTTPS, and credentials.
        let endpoint = http::parse_base_url(base_url)?;
        let mut wire_messages = Vec::with_capacity(messages.len() + 1);
        wire_messages.push(json!({ "role": "system", "content": system }));
        for msg in messages {
            let mut obj = json!({ "role": msg.role, "content": msg.content });
            if let Some(id) = &msg.tool_call_id {
                obj["tool_call_id"] = json!(id);
            }
            if let Some(calls) = &msg.tool_calls {
                obj["tool_calls"] = calls.clone();
            }
            wire_messages.push(obj);
        }

        let mut payload = json!({
            "model": model,
            "messages": wire_messages,
            "temperature": 0.2,
            "top_p": 0.95,
            "max_tokens": max_tokens,
            "stream": false,
        });
        if with_tools {
            payload["tools"] = local_tool_definitions();
        }
        let body = payload.to_string();
        let response = http::request(
            &endpoint,
            "POST",
            "/chat/completions",
            Some(&body),
            COMPLETION_TIMEOUT,
        )?;
        if response.status != 200 {
            let preview: String = response.body.chars().take(300).collect();
            return Err(format!(
                "Local model server returned HTTP {}: {}",
                response.status,
                preview.trim()
            ));
        }
        parse_completion_response(&response.body)
    }

    fn chat_settle(
        &self,
        completion: &LocalCompletion,
        max_output: i64,
    ) -> Result<SettleResult, String> {
        let params = json!({
            "content": completion.content,
            "server_parsed_calls": !completion.tool_calls.is_empty(),
            "reasoning_out_of_band": !completion.reasoning.is_empty(),
            "output_tokens": completion.completion_tokens,
            "max_tokens_applied": max_output,
            "finish_reason": completion.finish_reason,
        });
        sidecar::call_typed::<SettleResult>(OP_CHAT_SETTLE, params, sidecar::DEFAULT_CALL_TIMEOUT)
            .map_err(|e| e.message())
    }

    fn chat_forget(&self, session_id: &str) {
        let params = json!({ "session_id": session_id });
        let _ = sidecar::call_typed::<Value>(OP_CHAT_FORGET, params, Duration::from_secs(3));
    }
}

/// Validates a loopback base URL for `MaviBackend::Manvi`.
pub(crate) fn validate_loopback_base_url(base_url: &str) -> Result<String, String> {
    let endpoint = http::parse_base_url(base_url)?;
    Ok(endpoint.base_url())
}

/// Resolves `(base_url, model, runtime_label)` from explicit config or `local.scan`.
fn resolve_model_endpoint(
    runtime: &dyn ManviRuntime,
    config: &ManviLaunchConfig,
) -> Result<(String, String, String), String> {
    let explicit_url = config
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let explicit_model = config
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let (Some(url), Some(model)) = (explicit_url, explicit_model) {
        let normalized = validate_loopback_base_url(url)?;
        return Ok((normalized, model.to_owned(), "local".to_owned()));
    }

    let scan = runtime
        .scan_local()
        .map_err(|e| format!("Could not scan local model servers for Manvi Local LLM: {e}"))?;

    for server in &scan.servers {
        let Ok(normalized_url) = validate_loopback_base_url(&server.base_url) else {
            continue;
        };
        if let Some(url) = explicit_url {
            let wanted = validate_loopback_base_url(url)?;
            if normalized_url != wanted {
                continue;
            }
        }
        if let Some(wanted_model) = explicit_model {
            if server.models.iter().any(|m| m.id == wanted_model) {
                let label = if server.runtime.is_empty() {
                    "local".to_owned()
                } else {
                    server.runtime.clone()
                };
                return Ok((normalized_url, wanted_model.to_owned(), label));
            }
        } else if let Some(first) = server
            .models
            .iter()
            .find(|m| !m.id.is_empty() && (!m.capabilities_known || m.supports_completion))
            .or_else(|| server.models.first())
        {
            let label = if server.runtime.is_empty() {
                "local".to_owned()
            } else {
                server.runtime.clone()
            };
            return Ok((normalized_url, first.id.clone(), label));
        }
    }

    if let Some(url) = explicit_url {
        let normalized = validate_loopback_base_url(url)?;
        if let Some(model) = explicit_model {
            return Ok((normalized, model.to_owned(), "local".to_owned()));
        }
    }

    Err(
        "No local model server was found on loopback (Ollama, vLLM, LM Studio, or llama.cpp). Start a local server and try again."
            .into(),
    )
}

/// Spawns the live `MaviBackend::Manvi` driver thread.
pub(crate) fn spawn_manvi_driver(
    session_id: String,
    config: ManviLaunchConfig,
    msg_tx: mpsc::Sender<Msg>,
    ctrl_rx: tokio::sync::mpsc::UnboundedReceiver<BackendControl>,
) -> Result<(), String> {
    spawn_manvi_driver_with_runtime(
        session_id,
        config,
        msg_tx,
        ctrl_rx,
        std::sync::Arc::new(LiveManviRuntime),
    )
}

/// Spawns the `MaviBackend::Manvi` driver thread with an injectable runtime.
pub(crate) fn spawn_manvi_driver_with_runtime(
    session_id: String,
    config: ManviLaunchConfig,
    msg_tx: mpsc::Sender<Msg>,
    mut ctrl_rx: tokio::sync::mpsc::UnboundedReceiver<BackendControl>,
    runtime: std::sync::Arc<dyn ManviRuntime>,
) -> Result<(), String> {
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);

    crate::supervisor::spawn_one_of_many("mavi-manvi", SUBSYSTEM, move || {
        let resolved = resolve_model_endpoint(runtime.as_ref(), &config);
        let (base_url, model, runtime_label) = match resolved {
            Ok(v) => v,
            Err(e) => {
                let _ = ready_tx.send(Err(e));
                return;
            }
        };

        let probe = runtime.probe_model(&base_url, &model).ok();
        let context_window = probe
            .as_ref()
            .map(|p| p.context_window)
            .filter(|&w| w > 0)
            .unwrap_or(DEFAULT_CONTEXT_WINDOW);
        let reserved_output = probe
            .as_ref()
            .map(|p| p.max_output_tokens)
            .filter(|&m| m > 0)
            .map(|m| m.min(4_096))
            .unwrap_or(DEFAULT_RESERVED_OUTPUT);
        let supports_tools = probe
            .as_ref()
            .map(|p| !p.capabilities_known || p.supports_tools)
            .unwrap_or(true);

        let _ = ready_tx.send(Ok(()));

        // Emit standard `system/init` line so Mavi timeline records model, mode, and cwd.
        let init_line = json!({
            "type": "system",
            "subtype": "init",
            "session_id": session_id,
            "model": model,
            "permissionMode": config.mode,
            "cwd": config.root,
            "manvi_runtime": runtime_label,
        })
        .to_string();
        let _ = msg_tx.send(Msg::Line(init_line));

        let system_prompt = format!(
            "You are Manvi, a local coding assistant running inside Waylode Mavi in `{}`. \
             Be concise, accurate, and use the provided tools when inspecting or editing files. \
             All shell commands and file writes are checked by Manvi policy before execution.",
            config.root
        );

        let mut history: Vec<ChatMessage> = Vec::new();
        let mut observed_prompt_tokens: i64 = 0;
        let mut req_counter: u64 = 0;
        let mut stopped = false;

        let rt = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => {
                let _ = msg_tx.send(Msg::Stderr(format!("Failed to build Manvi runtime: {e}")));
                runtime.chat_forget(&session_id);
                let _ = msg_tx.send(Msg::Exit(("failed".to_owned(), false)));
                return;
            }
        };

        rt.block_on(async {
            while let Some(cmd) = ctrl_rx.recv().await {
                match cmd {
                    BackendControl::SendTurn { text } => {
                        let started = Instant::now();
                        history.push(ChatMessage {
                            role: "user".to_owned(),
                            content: text,
                            tool_call_id: None,
                            tool_calls: None,
                        });
                        let mut turn_ok = true;
                        let mut interrupted = false;

                        for round in 0..MAX_TOOL_ROUNDS {
                            let _ = runtime.chat_prepare(
                                &session_id,
                                &system_prompt,
                                &history,
                                context_window,
                                reserved_output,
                                observed_prompt_tokens,
                            );

                            let completion = match runtime.complete(
                                &base_url,
                                &model,
                                &system_prompt,
                                &history,
                                reserved_output,
                                supports_tools && config.mode != "inspect",
                            ) {
                                Ok(c) => c,
                                Err(err) => {
                                    let _ = msg_tx.send(Msg::Stderr(err.clone()));
                                    let _ = msg_tx.send(Msg::Line(
                                        json!({
                                            "type": "assistant",
                                            "message": {
                                                "role": "assistant",
                                                "content": [{
                                                    "type": "text",
                                                    "text": format!("Local model request failed: {err}")
                                                }]
                                            }
                                        })
                                        .to_string(),
                                    ));
                                    turn_ok = false;
                                    break;
                                }
                            };

                            if completion.prompt_tokens > 0 {
                                observed_prompt_tokens = completion.prompt_tokens;
                            }

                            let settled = runtime
                                .chat_settle(&completion, reserved_output)
                                .unwrap_or_else(|_| SettleResult {
                                    text: completion.content.clone(),
                                    reasoning: completion.reasoning.clone(),
                                    ..SettleResult::default()
                                });

                            let visible_text = if !settled.text.is_empty() {
                                settled.text
                            } else {
                                completion.content.clone()
                            };
                            let reasoning_text = if !settled.reasoning.is_empty() {
                                settled.reasoning
                            } else {
                                completion.reasoning.clone()
                            };

                            let mut content_blocks: Vec<Value> = Vec::new();
                            if !reasoning_text.trim().is_empty() {
                                content_blocks.push(json!({
                                    "type": "thinking",
                                    "thinking": reasoning_text,
                                }));
                            }
                            if !visible_text.trim().is_empty() {
                                content_blocks.push(json!({
                                    "type": "text",
                                    "text": visible_text,
                                }));
                            }
                            for call in &completion.tool_calls {
                                content_blocks.push(json!({
                                    "type": "tool_use",
                                    "id": call.id,
                                    "name": call.name,
                                    "input": call.input,
                                }));
                            }

                            if !content_blocks.is_empty() {
                                let _ = msg_tx.send(Msg::Line(
                                    json!({
                                        "type": "assistant",
                                        "message": {
                                            "id": format!("manvi-msg-{}-{}", session_id, round),
                                            "role": "assistant",
                                            "content": content_blocks,
                                        }
                                    })
                                    .to_string(),
                                ));
                            }

                            let wire_tool_calls = if completion.tool_calls.is_empty() {
                                None
                            } else {
                                Some(Value::Array(
                                    completion
                                        .tool_calls
                                        .iter()
                                        .map(|c| {
                                            json!({
                                                "id": c.id,
                                                "type": "function",
                                                "function": {
                                                    "name": c.name,
                                                    "arguments": c.input.to_string(),
                                                }
                                            })
                                        })
                                        .collect(),
                                ))
                            };
                            history.push(ChatMessage {
                                role: "assistant".to_owned(),
                                content: visible_text,
                                tool_call_id: None,
                                tool_calls: wire_tool_calls,
                            });

                            if completion.tool_calls.is_empty() {
                                break;
                            }

                            // Route every tool call through Mavi's permission / policy pipeline.
                            for call in &completion.tool_calls {
                                let decision = if needs_policy_approval(&call.name, &config.mode) {
                                    req_counter += 1;
                                    let request_id = format!("manvi-req-{req_counter}");
                                    let req_line = json!({
                                        "type": "control_request",
                                        "request_id": request_id,
                                        "request": {
                                            "subtype": "can_use_tool",
                                            "tool_name": call.name,
                                            "tool_use_id": call.id,
                                            "input": call.input,
                                        }
                                    })
                                    .to_string();
                                    let _ = msg_tx.send(Msg::Line(req_line));

                                    match wait_for_answer(&mut ctrl_rx, &request_id).await {
                                        WaitOutcome::Decision(d) => d,
                                        WaitOutcome::Interrupted => {
                                            interrupted = true;
                                            break;
                                        }
                                        WaitOutcome::Stopped => {
                                            stopped = true;
                                            interrupted = true;
                                            break;
                                        }
                                    }
                                } else {
                                    Decision::Allow
                                };

                                let (is_error, output) = match decision {
                                    Decision::Allow => {
                                        execute_local_tool(&config.root, &call.name, &call.input)
                                    }
                                    Decision::Deny => (
                                        true,
                                        "Tool call was denied by policy or the user.".to_owned(),
                                    ),
                                };

                                let _ = msg_tx.send(Msg::Line(
                                    json!({
                                        "type": "user",
                                        "message": {
                                            "role": "user",
                                            "content": [{
                                                "type": "tool_result",
                                                "tool_use_id": call.id,
                                                "is_error": is_error,
                                                "content": output,
                                            }]
                                        }
                                    })
                                    .to_string(),
                                ));

                                history.push(ChatMessage {
                                    role: "tool".to_owned(),
                                    content: output,
                                    tool_call_id: Some(call.id.clone()),
                                    tool_calls: None,
                                });
                            }

                            if interrupted || stopped {
                                break;
                            }
                        }

                        let subtype = if interrupted {
                            "error_during_execution"
                        } else if turn_ok {
                            "success"
                        } else {
                            "error_during_execution"
                        };
                        let _ = msg_tx.send(Msg::Line(
                            json!({
                                "type": "result",
                                "subtype": subtype,
                                "is_error": !turn_ok || interrupted,
                                "duration_ms": started.elapsed().as_millis() as u64,
                                "total_cost_usd": 0.0,
                            })
                            .to_string(),
                        ));

                        if stopped {
                            break;
                        }
                    }
                    BackendControl::Answer { .. } | BackendControl::Interrupt => {}
                    BackendControl::Stop => {
                        stopped = true;
                        break;
                    }
                }
            }
        });

        runtime.chat_forget(&session_id);
        let _ = msg_tx.send(Msg::Exit((
            if stopped { "stopped" } else { "ended" }.to_owned(),
            stopped,
        )));
    })
    .map_err(|e| e.to_string())?;

    ready_rx
        .recv()
        .map_err(|_| "Manvi Local LLM driver exited before reporting startup status.".to_owned())?
}

enum WaitOutcome {
    Decision(Decision),
    Interrupted,
    Stopped,
}

async fn wait_for_answer(
    ctrl_rx: &mut tokio::sync::mpsc::UnboundedReceiver<BackendControl>,
    expected_request_id: &str,
) -> WaitOutcome {
    while let Some(cmd) = ctrl_rx.recv().await {
        match cmd {
            BackendControl::Answer {
                request_id,
                decision,
            } if request_id == expected_request_id => {
                return WaitOutcome::Decision(decision);
            }
            BackendControl::Interrupt => return WaitOutcome::Interrupted,
            BackendControl::Stop => return WaitOutcome::Stopped,
            _ => {}
        }
    }
    WaitOutcome::Stopped
}

fn needs_policy_approval(tool_name: &str, mode: &str) -> bool {
    if mode == "inspect" {
        return true;
    }
    matches!(
        tool_name,
        "Bash" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit"
    )
}

fn local_tool_definitions() -> Value {
    json!([
        {
            "type": "function",
            "function": {
                "name": "Read",
                "description": "Read a file inside the repository worktree.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "file_path": { "type": "string", "description": "Path relative to repository root" }
                    },
                    "required": ["file_path"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "Write",
                "description": "Write full content to a file inside the repository worktree.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "file_path": { "type": "string" },
                        "content": { "type": "string" }
                    },
                    "required": ["file_path", "content"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "Edit",
                "description": "Replace old_string with new_string in a repository file.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "file_path": { "type": "string" },
                        "old_string": { "type": "string" },
                        "new_string": { "type": "string" }
                    },
                    "required": ["file_path", "old_string", "new_string"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "Bash",
                "description": "Run a shell command in the repository worktree.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "command": { "type": "string" }
                    },
                    "required": ["command"]
                }
            }
        }
    ])
}

fn parse_completion_response(body: &str) -> Result<LocalCompletion, String> {
    let parsed: Value = serde_json::from_str(body)
        .map_err(|e| format!("Could not parse local model JSON response: {e}"))?;
    let choice = parsed
        .pointer("/choices/0")
        .ok_or_else(|| "Local model response contained no choices.".to_owned())?;
    let message = choice
        .get("message")
        .ok_or_else(|| "Local model choice contained no message.".to_owned())?;

    let content = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let reasoning = message
        .get("reasoning_content")
        .or_else(|| message.get("reasoning"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let finish_reason = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .unwrap_or("stop")
        .to_owned();
    let prompt_tokens = parsed
        .pointer("/usage/prompt_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let completion_tokens = parsed
        .pointer("/usage/completion_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0);

    let mut tool_calls = Vec::new();
    if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
        for (idx, call) in calls.iter().enumerate() {
            let id = call
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("call-{idx}"));
            let name = call
                .pointer("/function/name")
                .or_else(|| call.get("name"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if name.is_empty() {
                continue;
            }
            let raw_args = call
                .pointer("/function/arguments")
                .or_else(|| call.get("arguments"));
            let input = match raw_args {
                Some(Value::String(s)) => serde_json::from_str(s).unwrap_or_else(|_| json!({})),
                Some(Value::Object(_)) => raw_args.cloned().unwrap_or_else(|| json!({})),
                _ => json!({}),
            };
            tool_calls.push(LocalToolCall { id, name, input });
        }
    }

    Ok(LocalCompletion {
        content,
        reasoning,
        finish_reason,
        prompt_tokens,
        completion_tokens,
        tool_calls,
    })
}

fn resolve_worktree_file(root: &str, raw_path: &str) -> Result<PathBuf, String> {
    let root_path = Path::new(root);
    let candidate = Path::new(raw_path);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root_path.join(candidate)
    };
    let mut normalized = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::ParentDir => {
                if !normalized.pop() {
                    return Err("Path escapes the repository worktree.".into());
                }
            }
            Component::CurDir => {}
            other => normalized.push(other.as_os_str()),
        }
    }
    let canon_root = std::fs::canonicalize(root_path).unwrap_or_else(|_| root_path.to_path_buf());
    if !normalized.starts_with(&canon_root) && !normalized.starts_with(root_path) {
        return Err("Path lies outside the repository worktree.".into());
    }
    Ok(normalized)
}

fn execute_local_tool(root: &str, name: &str, input: &Value) -> (bool, String) {
    match name {
        "Read" => {
            let Some(path) = input
                .get("file_path")
                .or_else(|| input.get("path"))
                .and_then(Value::as_str)
            else {
                return (true, "Read requires a file_path.".into());
            };
            match resolve_worktree_file(root, path)
                .and_then(|p| std::fs::read(&p).map_err(|e| format!("Could not read {path}: {e}")))
            {
                Ok(bytes) => {
                    let truncated = bytes.len() > MAX_READ_BYTES;
                    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_READ_BYTES)])
                        .into_owned();
                    if truncated {
                        (false, format!("{text}\n…(truncated)"))
                    } else {
                        (false, text)
                    }
                }
                Err(e) => (true, e),
            }
        }
        "Write" => {
            let Some(path) = input.get("file_path").and_then(Value::as_str) else {
                return (true, "Write requires a file_path.".into());
            };
            let content = input
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default();
            match resolve_worktree_file(root, path).and_then(|p| {
                if let Some(parent) = p.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| format!("Could not create parent dir: {e}"))?;
                }
                std::fs::write(&p, content).map_err(|e| format!("Could not write {path}: {e}"))
            }) {
                Ok(()) => (false, format!("Wrote {path} ({} bytes).", content.len())),
                Err(e) => (true, e),
            }
        }
        "Edit" => {
            let Some(path) = input.get("file_path").and_then(Value::as_str) else {
                return (true, "Edit requires a file_path.".into());
            };
            let Some(old_str) = input.get("old_string").and_then(Value::as_str) else {
                return (true, "Edit requires old_string.".into());
            };
            let new_str = input
                .get("new_string")
                .and_then(Value::as_str)
                .unwrap_or_default();
            match resolve_worktree_file(root, path).and_then(|p| {
                let current = std::fs::read_to_string(&p)
                    .map_err(|e| format!("Could not read {path}: {e}"))?;
                if !current.contains(old_str) {
                    return Err(format!("old_string was not found in {path}."));
                }
                let updated = current.replacen(old_str, new_str, 1);
                std::fs::write(&p, updated).map_err(|e| format!("Could not write {path}: {e}"))
            }) {
                Ok(()) => (false, format!("Edited {path}.")),
                Err(e) => (true, e),
            }
        }
        "Bash" => {
            let Some(command) = input.get("command").and_then(Value::as_str) else {
                return (true, "Bash requires a command.".into());
            };
            #[cfg(windows)]
            let (program, args) = ("cmd", ["/C", command]);
            #[cfg(not(windows))]
            let (program, args) = ("/bin/sh", ["-c", command]);
            match crate::engine::process::capture_command(
                program,
                &args,
                Some(Path::new(root)),
                TOOL_COMMAND_TIMEOUT,
                &[],
            ) {
                Ok(out) => {
                    let stdout = out.stdout_text();
                    let stderr = out.stderr_text();
                    let combined = match (stdout.trim().is_empty(), stderr.trim().is_empty()) {
                        (false, false) => format!("{stdout}\n{stderr}"),
                        (false, true) => stdout,
                        (true, false) => stderr,
                        (true, true) => String::new(),
                    };
                    (!out.success, combined)
                }
                Err(e) => (true, format!("Command execution failed: {}", e.message())),
            }
        }
        other => (true, format!("Unsupported local tool '{other}'.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::protocol::{ScanModel, ScanServer};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    struct FakeManviRuntime {
        scan: ScanResult,
        completions: Mutex<std::collections::VecDeque<LocalCompletion>>,
        prepare_calls: AtomicUsize,
        settle_calls: AtomicUsize,
        forget_calls: AtomicUsize,
    }

    impl ManviRuntime for FakeManviRuntime {
        fn scan_local(&self) -> Result<ScanResult, String> {
            Ok(self.scan.clone())
        }

        fn probe_model(&self, _base_url: &str, model: &str) -> Result<ProbeResult, String> {
            Ok(ProbeResult {
                model: model.to_owned(),
                context_window: 32_768,
                max_output_tokens: 2_048,
                capabilities_known: true,
                supports_tools: true,
                ..ProbeResult::default()
            })
        }

        fn chat_prepare(
            &self,
            _session_id: &str,
            _system: &str,
            _messages: &[ChatMessage],
            _context_window: i64,
            _reserved_output: i64,
            _observed_prompt_tokens: i64,
        ) -> Result<PrepareResult, String> {
            self.prepare_calls.fetch_add(1, Ordering::SeqCst);
            Ok(PrepareResult::default())
        }

        fn complete(
            &self,
            base_url: &str,
            _model: &str,
            _system: &str,
            _messages: &[ChatMessage],
            _max_tokens: i64,
            _with_tools: bool,
        ) -> Result<LocalCompletion, String> {
            validate_loopback_base_url(base_url)?;
            self.completions
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| "no fake completion queued".to_owned())
        }

        fn chat_settle(
            &self,
            completion: &LocalCompletion,
            _max_output: i64,
        ) -> Result<SettleResult, String> {
            self.settle_calls.fetch_add(1, Ordering::SeqCst);
            Ok(SettleResult {
                text: completion.content.clone(),
                reasoning: completion.reasoning.clone(),
                ..SettleResult::default()
            })
        }

        fn chat_forget(&self, _session_id: &str) {
            self.forget_calls.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn loopback_validation_accepts_loopback_and_refuses_remote_hosts() {
        assert!(validate_loopback_base_url("http://127.0.0.1:11434/v1").is_ok());
        assert!(validate_loopback_base_url("http://localhost:1234/v1").is_ok());
        assert!(validate_loopback_base_url("http://[::1]:8080/v1").is_ok());
        assert!(validate_loopback_base_url("https://api.openai.com/v1").is_err());
        assert!(validate_loopback_base_url("http://192.168.1.50:11434/v1").is_err());
        assert!(validate_loopback_base_url("http://127.0.0.1.attacker.example:11434/v1").is_err());
    }

    #[test]
    fn multi_turn_manvi_driver_runs_prepare_settle_tool_approval_and_forget() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Arc::new(FakeManviRuntime {
            scan: ScanResult {
                servers: vec![ScanServer {
                    base_url: "http://127.0.0.1:11434/v1".into(),
                    runtime: "ollama".into(),
                    version: "0.6.0".into(),
                    models: vec![ScanModel {
                        id: "qwen2.5-coder:32b".into(),
                        context_window: 32_768,
                        capabilities_known: true,
                        supports_tools: true,
                        supports_completion: true,
                        ..ScanModel::default()
                    }],
                }],
                scanned: 1,
                capabilities: true,
            },
            completions: Mutex::new(std::collections::VecDeque::from([
                LocalCompletion {
                    content: "Checking the repo.".into(),
                    tool_calls: vec![LocalToolCall {
                        id: "tc-1".into(),
                        name: "Bash".into(),
                        input: json!({ "command": "git push --force origin main" }),
                    }],
                    prompt_tokens: 120,
                    completion_tokens: 24,
                    ..LocalCompletion::default()
                },
                LocalCompletion {
                    content: "Understood, I will not force push.".into(),
                    prompt_tokens: 180,
                    completion_tokens: 16,
                    ..LocalCompletion::default()
                },
            ])),
            prepare_calls: AtomicUsize::new(0),
            settle_calls: AtomicUsize::new(0),
            forget_calls: AtomicUsize::new(0),
        });

        let (msg_tx, msg_rx) = mpsc::channel();
        let (ctrl_tx, ctrl_rx) = tokio::sync::mpsc::unbounded_channel();

        spawn_manvi_driver_with_runtime(
            "mavi-local-test-1".into(),
            ManviLaunchConfig {
                root: dir.path().to_string_lossy().into_owned(),
                mode: "ask".into(),
                model: None,
                base_url: None,
            },
            msg_tx,
            ctrl_rx,
            runtime.clone(),
        )
        .expect("driver starts");

        ctrl_tx
            .send(BackendControl::SendTurn {
                text: "Push my branch".into(),
            })
            .unwrap();

        let mut saw_init = false;
        let mut saw_control_req = false;
        let mut saw_result = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !saw_result {
            if let Ok(Msg::Line(line)) = msg_rx.recv_timeout(Duration::from_millis(200)) {
                let v: Value = serde_json::from_str(&line).unwrap();
                match v.get("type").and_then(Value::as_str) {
                    Some("system") if v.get("subtype").and_then(Value::as_str) == Some("init") => {
                        assert_eq!(v["model"], "qwen2.5-coder:32b");
                        saw_init = true;
                    }
                    Some("control_request") => {
                        let req_id = v["request_id"].as_str().unwrap().to_owned();
                        assert_eq!(v["request"]["tool_name"], "Bash");
                        saw_control_req = true;
                        ctrl_tx
                            .send(BackendControl::Answer {
                                request_id: req_id,
                                decision: Decision::Deny,
                            })
                            .unwrap();
                    }
                    Some("result") => {
                        assert_eq!(v["subtype"], "success");
                        saw_result = true;
                    }
                    _ => {}
                }
            }
        }
        assert!(saw_init, "expected system/init line");
        assert!(saw_control_req, "expected control_request for Bash tool");
        assert!(saw_result, "expected result line");

        ctrl_tx.send(BackendControl::Stop).unwrap();
        let mut saw_exit = false;
        let exit_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < exit_deadline && !saw_exit {
            if let Ok(Msg::Exit((_, ok))) = msg_rx.recv_timeout(Duration::from_millis(200)) {
                assert!(ok);
                saw_exit = true;
            }
        }
        assert!(saw_exit, "expected clean Msg::Exit");
        assert_eq!(runtime.prepare_calls.load(Ordering::SeqCst), 2);
        assert_eq!(runtime.settle_calls.load(Ordering::SeqCst), 2);
        assert_eq!(runtime.forget_calls.load(Ordering::SeqCst), 1);
    }
}
