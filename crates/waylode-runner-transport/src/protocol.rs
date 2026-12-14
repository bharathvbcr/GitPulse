//! Wire framing types for the `waylode-daemon/v1` NDJSON protocol.
//!
//! Kept intentionally minimal and schema-compatible with
//! `src-tauri/src/daemon/protocol.rs` without modifying the remote wire format.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Wire protocol identifier exchanged during handshake and on every frame.
pub const PROTOCOL_VERSION: &str = "waylode-daemon/v1";

/// Maximum byte length for one NDJSON frame (2 MiB).
pub const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;

/// Inbound NDJSON JSON-RPC request frame.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RpcRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(default)]
    pub id: Value,
    pub method: String,
    #[serde(default)]
    pub params: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

/// Outbound NDJSON JSON-RPC response frame.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RpcResponse {
    pub protocol: String,
    pub id: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

/// Structured JSON-RPC error payload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RpcError {
    pub code: i64,
    pub kind: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// Reply returned by `daemon.handshake`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandshakeResult {
    pub protocol: String,
    pub client_accepted: bool,
    #[serde(default)]
    pub capabilities: Value,
}
