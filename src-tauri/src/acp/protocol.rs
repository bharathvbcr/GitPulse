//! Open Agent Client Protocol (ACP) JSON-RPC 2.0 wire types and bounded NDJSON
//! framing.
//!
//! Covers the core ACP lifecycle:
//! - `initialize` (protocol version & client capability negotiation)
//! - `session/new` (workspace cwd + MCP server declarations)
//! - `session/prompt` (structured prompt blocks + stop reason)
//! - `session/update` (streaming agent message/thought chunks, tool calls, plans)
//! - `session/request_permission` (server->client fail-closed approval request)
//! - `session/cancel` (client->server turn cancellation notification)

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Current ACP protocol major version spoken by Waylode.
pub const ACP_PROTOCOL_VERSION: u32 = 1;

/// Hard ceiling for one incoming NDJSON frame (4 MiB). Lines larger than this
/// are skipped to `\n` and reported as oversized rather than buffered into OOM.
pub const MAX_ACP_LINE_BYTES: usize = 4 * 1024 * 1024;

/// Maximum pending permission requests retained simultaneously per ACP client.
pub const MAX_PENDING_PERMISSIONS: usize = 256;

/// Client metadata advertised during `initialize`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AcpClientInfo {
    pub name: String,
    pub version: String,
}

impl Default for AcpClientInfo {
    fn default() -> Self {
        Self {
            name: "waylode".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }
}

/// Client capabilities advertised during `initialize`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AcpClientCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fs: Option<AcpFsCapabilities>,
    #[serde(default)]
    pub terminal: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AcpFsCapabilities {
    #[serde(default)]
    pub read_text_file: bool,
    #[serde(default)]
    pub write_text_file: bool,
}

/// Parameters sent in `initialize`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InitializeParams {
    pub protocol_version: u32,
    pub client_capabilities: AcpClientCapabilities,
    pub client_info: AcpClientInfo,
}

/// Response returned from `initialize`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResult {
    #[serde(default)]
    pub protocol_version: u32,
    #[serde(default)]
    pub agent_info: Option<Value>,
    #[serde(default)]
    pub agent_capabilities: Value,
    #[serde(default)]
    pub auth_methods: Vec<Value>,
}

/// MCP server declaration passed to `session/new`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AcpMcpServer {
    pub name: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<AcpEnvVar>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AcpEnvVar {
    pub name: String,
    pub value: String,
}

/// Parameters sent in `session/new`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NewSessionParams {
    pub cwd: String,
    #[serde(default)]
    pub mcp_servers: Vec<AcpMcpServer>,
}

/// Response returned from `session/new`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct NewSessionResult {
    pub session_id: String,
    #[serde(default)]
    pub modes: Option<Value>,
    #[serde(default)]
    pub models: Option<Value>,
}

/// Structured content block in ACP prompts and updates.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Image {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mime_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uri: Option<String>,
    },
    Resource {
        resource: Value,
    },
    #[serde(other)]
    Unknown,
}

impl ContentBlock {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text { text } => Some(text.as_str()),
            _ => None,
        }
    }
}

/// Parameters sent in `session/prompt`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PromptParams {
    pub session_id: String,
    pub prompt: Vec<ContentBlock>,
}

/// Reason an ACP `session/prompt` turn ended.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    #[default]
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Cancelled,
}

/// Structured usage metadata parsed from an ACP `session/prompt` result,
/// including Manvi's authoritative `settled_cost_nano_usd`, `pricing_source`,
/// and `task_id` fields (`manvi/llm/provider.go`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PromptUsage {
    #[serde(default, alias = "inputTokens")]
    pub input_tokens: u64,
    #[serde(default, alias = "outputTokens")]
    pub output_tokens: u64,
    #[serde(default, alias = "cacheReadTokens")]
    pub cache_read_tokens: u64,
    #[serde(default, alias = "cacheWriteTokens")]
    pub cache_write_tokens: u64,
    #[serde(default, alias = "settledCostNanoUsd")]
    pub settled_cost_nano_usd: Option<i64>,
    #[serde(default, alias = "pricingSource")]
    pub pricing_source: Option<String>,
    #[serde(default, alias = "taskId")]
    pub task_id: Option<String>,
}

/// Response returned from `session/prompt`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PromptResult {
    #[serde(default)]
    pub stop_reason: StopReason,
    #[serde(default)]
    pub usage: Option<Value>,
    #[serde(default)]
    pub total_cost_usd: Option<f64>,
}

impl PromptResult {
    /// Parses typed usage fields from `self.usage` when present.
    pub fn parsed_usage(&self) -> Option<PromptUsage> {
        let usage = self.usage.as_ref()?;
        serde_json::from_value::<PromptUsage>(usage.clone()).ok()
    }

    /// Authoritative settled cost in nano-USD reported by Manvi (`usage.settled_cost_nano_usd`).
    pub fn settled_cost_nano_usd(&self) -> Option<u64> {
        let usage = self.usage.as_ref()?;
        let raw = usage
            .get("settled_cost_nano_usd")
            .or_else(|| usage.get("settledCostNanoUsd"))?;
        if let Some(u) = raw.as_u64() {
            return (u > 0).then_some(u);
        }
        if let Some(i) = raw.as_i64() {
            return (i > 0).then_some(i as u64);
        }
        None
    }

    /// Authoritative pricer identifier (e.g. `"manvi_budget"`).
    pub fn pricing_source(&self) -> Option<String> {
        let usage = self.usage.as_ref()?;
        usage
            .get("pricing_source")
            .or_else(|| usage.get("pricingSource"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    }

    /// Optional task attribution reported on the turn's usage payload.
    pub fn task_id(&self) -> Option<String> {
        let usage = self.usage.as_ref()?;
        usage
            .get("task_id")
            .or_else(|| usage.get("taskId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    }

    /// Authoritative USD cost for this turn: prefers `usage.settled_cost_nano_usd`
    /// from Manvi and falls back to `total_cost_usd` for other ACP agents.
    pub fn effective_cost_usd(&self) -> Option<f64> {
        if let Some(nano) = self.settled_cost_nano_usd() {
            return Some(nano as f64 / 1_000_000_000.0);
        }
        self.total_cost_usd.filter(|c| c.is_finite() && *c >= 0.0)
    }
}

/// Streaming `session/update` notification payload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SessionUpdateNotification {
    pub session_id: String,
    pub update: SessionUpdate,
}

/// Typed ACP `session/update` variants.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "sessionUpdate", rename_all = "snake_case")]
pub enum SessionUpdate {
    UserMessageChunk {
        content: ContentBlock,
    },
    AgentMessageChunk {
        content: ContentBlock,
    },
    AgentThoughtChunk {
        content: ContentBlock,
    },
    ToolCall {
        #[serde(rename = "toolCallId")]
        tool_call_id: String,
        title: String,
        #[serde(default)]
        kind: Option<String>,
        #[serde(default)]
        status: Option<String>,
        #[serde(default, rename = "rawInput")]
        raw_input: Option<Value>,
        #[serde(default)]
        locations: Vec<ToolCallLocation>,
    },
    ToolCallUpdate {
        #[serde(rename = "toolCallId")]
        tool_call_id: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        kind: Option<String>,
        #[serde(default)]
        status: Option<String>,
        #[serde(default)]
        content: Vec<Value>,
        #[serde(default, rename = "rawOutput")]
        raw_output: Option<Value>,
        #[serde(default)]
        locations: Vec<ToolCallLocation>,
    },
    Plan {
        #[serde(default)]
        entries: Vec<Value>,
    },
    AvailableCommandsUpdate {
        #[serde(default, rename = "availableCommands")]
        available_commands: Vec<Value>,
    },
    CurrentModeUpdate {
        #[serde(rename = "currentModeId")]
        current_mode_id: String,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallLocation {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

/// Option offered by an agent in `session/request_permission`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PermissionOption {
    pub option_id: String,
    pub name: String,
    pub kind: PermissionOptionKind,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PermissionOptionKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
    #[serde(other)]
    Other,
}

/// Parameters pushed by an agent in `session/request_permission`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RequestPermissionParams {
    pub session_id: String,
    pub tool_call: PermissionToolCall,
    #[serde(default)]
    pub options: Vec<PermissionOption>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PermissionToolCall {
    #[serde(default)]
    pub tool_call_id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub raw_input: Option<Value>,
    #[serde(default)]
    pub locations: Vec<ToolCallLocation>,
}

/// Outcome returned to the agent for `session/request_permission`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum PermissionOutcome {
    Cancelled,
    Selected {
        #[serde(rename = "optionId")]
        option_id: String,
    },
}

/// Decision produced by an approval callback or UI handler.
///
/// Any timeout, error, dropped channel, or cancellation resolves strictly to
/// [`PermissionOutcome::Cancelled`] (fail-closed, never auto-allowing).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpPermissionDecision {
    /// Explicitly select one of the options presented by the agent.
    SelectOption { option_id: String },
    /// Explicitly deny using the best reject option if present, else `cancelled`.
    Deny,
    /// Cancel / fail closed.
    Cancel,
}

impl AcpPermissionDecision {
    /// Converts a decision into a wire [`PermissionOutcome`], verifying that
    /// any selected `option_id` actually exists in the request's offered
    /// options (otherwise failing closed to `Cancelled`).
    pub fn into_outcome(self, options: &[PermissionOption]) -> PermissionOutcome {
        match self {
            Self::SelectOption { option_id } => {
                if options.iter().any(|opt| opt.option_id == option_id) {
                    PermissionOutcome::Selected { option_id }
                } else {
                    PermissionOutcome::Cancelled
                }
            }
            Self::Deny => {
                if let Some(reject) = options.iter().find(|opt| {
                    matches!(
                        opt.kind,
                        PermissionOptionKind::RejectOnce | PermissionOptionKind::RejectAlways
                    )
                }) {
                    PermissionOutcome::Selected {
                        option_id: reject.option_id.clone(),
                    }
                } else {
                    PermissionOutcome::Cancelled
                }
            }
            Self::Cancel => PermissionOutcome::Cancelled,
        }
    }
}

/// Parameters sent in `session/cancel` notification.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CancelSessionParams {
    pub session_id: String,
}

/// Builds a JSON-RPC 2.0 request frame.
pub fn encode_request(id: u64, method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
}

/// Builds a JSON-RPC 2.0 notification frame.
pub fn encode_notification(method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": method,
        "params": params,
    })
}

/// Builds a JSON-RPC 2.0 result response frame.
pub fn encode_response(id: &Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

/// Builds a JSON-RPC 2.0 error response frame.
pub fn encode_error_response(id: &Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        }
    })
}

/// Decoded incoming JSON-RPC 2.0 frame from an ACP agent.
#[derive(Debug, Clone, PartialEq)]
pub enum IncomingFrame {
    Response {
        id: u64,
        result: Result<Value, (i64, String)>,
    },
    ServerRequest {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
}

/// Parses one NDJSON line into an [`IncomingFrame`].
pub fn parse_incoming_frame(line: &str) -> Result<IncomingFrame, String> {
    let msg: Value =
        serde_json::from_str(line.trim()).map_err(|e| format!("invalid JSON-RPC frame: {e}"))?;
    let has_method = msg.get("method").and_then(Value::as_str);
    let has_id = msg.get("id");

    match (has_method, has_id) {
        (Some(method), Some(id)) => Ok(IncomingFrame::ServerRequest {
            id: id.clone(),
            method: method.to_string(),
            params: msg.get("params").cloned().unwrap_or(Value::Null),
        }),
        (None, Some(id_val)) => {
            let id = id_val
                .as_u64()
                .ok_or_else(|| "JSON-RPC response missing numeric id".to_string())?;
            if let Some(err) = msg.get("error") {
                let code = err.get("code").and_then(Value::as_i64).unwrap_or(-1);
                let message = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown JSON-RPC error")
                    .to_string();
                Ok(IncomingFrame::Response {
                    id,
                    result: Err((code, message)),
                })
            } else {
                let result = msg.get("result").cloned().unwrap_or(Value::Null);
                Ok(IncomingFrame::Response {
                    id,
                    result: Ok(result),
                })
            }
        }
        (Some(method), None) => Ok(IncomingFrame::Notification {
            method: method.to_string(),
            params: msg.get("params").cloned().unwrap_or(Value::Null),
        }),
        (None, None) => Err("JSON-RPC frame has neither method nor id".to_string()),
    }
}

/// Helper to construct an environment list for `session/new` from a map.
pub fn env_vars_from_map(map: &BTreeMap<String, String>) -> Vec<AcpEnvVar> {
    map.iter()
        .map(|(k, v)| AcpEnvVar {
            name: k.clone(),
            value: v.clone(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prompt_result_prefers_settled_cost_nano_usd_and_preserves_metadata() {
        let result = PromptResult {
            stop_reason: StopReason::EndTurn,
            usage: Some(json!({
                "input_tokens": 1200,
                "output_tokens": 300,
                "settled_cost_nano_usd": 42_500_000_i64,
                "pricing_source": "manvi_budget",
                "task_id": "task-99"
            })),
            total_cost_usd: Some(0.99),
        };
        assert_eq!(result.settled_cost_nano_usd(), Some(42_500_000));
        assert_eq!(result.pricing_source().as_deref(), Some("manvi_budget"));
        assert_eq!(result.task_id().as_deref(), Some("task-99"));
        let effective = result.effective_cost_usd().expect("effective cost");
        assert!((effective - 0.0425).abs() < 1e-9, "got {effective}");
    }

    #[test]
    fn prompt_result_falls_back_to_total_cost_usd_when_unsettled() {
        let result = PromptResult {
            stop_reason: StopReason::EndTurn,
            usage: Some(json!({ "input_tokens": 500, "output_tokens": 100 })),
            total_cost_usd: Some(0.1234),
        };
        assert_eq!(result.settled_cost_nano_usd(), None);
        assert_eq!(result.pricing_source(), None);
        assert_eq!(result.task_id(), None);
        assert_eq!(result.effective_cost_usd(), Some(0.1234));
    }
}
