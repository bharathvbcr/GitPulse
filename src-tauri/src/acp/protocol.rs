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

/// Current schema version for `session/update` `usage_update` notifications.
pub const ACP_USAGE_SCHEMA_VERSION: u32 = 1;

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
    UsageUpdate {
        #[serde(default, rename = "schemaVersion")]
        schema_version: u32,
        #[serde(default)]
        scope: String,
        #[serde(default)]
        provider: String,
        #[serde(default)]
        model: String,
        #[serde(default, rename = "sessionId")]
        session_id: String,
        #[serde(default, rename = "inputTokens")]
        input_tokens: u64,
        #[serde(default, rename = "outputTokens")]
        output_tokens: u64,
        #[serde(default, rename = "reasoningTokens")]
        reasoning_tokens: u64,
        #[serde(default, rename = "cacheReadTokens")]
        cache_read_tokens: u64,
        #[serde(default, rename = "cacheWriteTokens")]
        cache_write_tokens: u64,
        #[serde(default, rename = "webSearchRequests")]
        web_search_requests: u64,
        #[serde(default, rename = "costNanoUsd")]
        cost_nano_usd: i64,
        #[serde(default, rename = "settledCostNanoUsd")]
        settled_cost_nano_usd: i64,
        #[serde(default, rename = "unpricedSteps")]
        unpriced_steps: u64,
        #[serde(
            default,
            rename = "pricingSource",
            skip_serializing_if = "Option::is_none"
        )]
        pricing_source: Option<String>,
        #[serde(
            default,
            rename = "sessionBudget",
            skip_serializing_if = "Option::is_none"
        )]
        session_budget: Option<SessionBudgetHeadroom>,
    },
    #[serde(other)]
    Other,
}

/// Remaining daily and session USD budget headroom reported in ACP `usage_update`
/// notifications and `session/prompt` result metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SessionBudgetHeadroom {
    #[serde(default)]
    pub armed: bool,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub daily_spent_usd: f64,
    #[serde(default)]
    pub session_spent_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_cap_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_remaining_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_cap_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_remaining_usd: Option<f64>,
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

    #[test]
    fn deserializes_versioned_usage_update_notification() {
        let raw = json!({
            "sessionId": "acp-1",
            "update": {
                "sessionUpdate": "usage_update",
                "schemaVersion": ACP_USAGE_SCHEMA_VERSION,
                "scope": "step",
                "provider": "bedrock",
                "model": "us.anthropic.claude-3-7-sonnet-20250219-v1:0",
                "sessionId": "waylode-mavi-1",
                "inputTokens": 1200,
                "outputTokens": 300,
                "reasoningTokens": 50,
                "cacheReadTokens": 800,
                "cacheWriteTokens": 200,
                "webSearchRequests": 0,
                "costNanoUsd": 250_000_000,
                "settledCostNanoUsd": 250_000_000,
                "unpricedSteps": 0,
                "pricingSource": "catalog",
                "sessionBudget": {
                    "armed": true,
                    "sessionId": "waylode-mavi-1",
                    "dailyCapUsd": 10.0,
                    "dailySpentUsd": 0.5,
                    "dailyRemainingUsd": 9.5,
                    "sessionCapUsd": 2.0,
                    "sessionSpentUsd": 0.5,
                    "sessionRemainingUsd": 1.5
                }
            }
        });
        let parsed: SessionUpdateNotification =
            serde_json::from_value(raw).expect("usage_update notification parses");
        match parsed.update {
            SessionUpdate::UsageUpdate {
                schema_version,
                scope,
                provider,
                model,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
                cost_nano_usd,
                settled_cost_nano_usd,
                session_budget,
                ..
            } => {
                assert_eq!(schema_version, ACP_USAGE_SCHEMA_VERSION);
                assert_eq!(scope, "step");
                assert_eq!(provider, "bedrock");
                assert_eq!(model, "us.anthropic.claude-3-7-sonnet-20250219-v1:0");
                assert_eq!(input_tokens, 1200);
                assert_eq!(output_tokens, 300);
                assert_eq!(cache_read_tokens, 800);
                assert_eq!(cache_write_tokens, 200);
                assert_eq!(cost_nano_usd, 250_000_000);
                assert_eq!(settled_cost_nano_usd, 250_000_000);
                let budget = session_budget.expect("sessionBudget present");
                assert!(budget.armed);
                assert_eq!(budget.session_cap_usd, Some(2.0));
                assert_eq!(budget.session_remaining_usd, Some(1.5));
                assert_eq!(budget.daily_cap_usd, Some(10.0));
                assert_eq!(budget.daily_remaining_usd, Some(9.5));
            }
            other => panic!("expected UsageUpdate variant, got {other:?}"),
        }
    }
}
