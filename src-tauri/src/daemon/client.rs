// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Client transport for forwarding NDJSON JSON-RPC requests from short-lived
//! `wl` CLI and `waylode-mcp` invocations to a running `wayloded` daemon.

use super::protocol::RpcError;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long one call may wait for the daemon unless it says otherwise.
const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(60);

/// Environment variable overriding the `wayloded` local RPC socket path.
pub const DAEMON_SOCKET_ENV: &str = "WAYLODE_DAEMON_SOCKET";

/// Structured error returned by [`call_daemon_rpc_structured`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonRpcError {
    /// No running `wayloded` daemon socket was reachable at the resolved path.
    Unavailable(String),
    /// The daemon replied with a structured JSON-RPC error payload.
    Rpc(RpcError),
    /// Transport, framing, or serialization error after connecting.
    Transport(String),
}

impl std::fmt::Display for DaemonRpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(msg) | Self::Transport(msg) => f.write_str(msg),
            Self::Rpc(err) => write!(f, "{} ({}): {}", err.kind, err.code, err.message),
        }
    }
}

/// Default per-user socket path for `wayloded --listen`.
pub fn default_socket_path() -> Option<PathBuf> {
    crate::path_layout::state_dir().map(|dir| dir.join("wayloded.sock"))
}

/// Resolves the daemon RPC socket path from an explicit override,
/// `WAYLODE_DAEMON_SOCKET`, or [`default_socket_path`].
pub fn resolve_socket_path(explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        return Ok(p.to_path_buf());
    }
    if let Ok(raw) = std::env::var(DAEMON_SOCKET_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    default_socket_path().ok_or_else(|| {
        format!(
            "wayloded daemon socket path unavailable (set {DAEMON_SOCKET_ENV} or start `wayloded --listen`)"
        )
    })
}

/// Sends a single JSON-RPC request to the running `wayloded` daemon over its
/// local socket, waiting up to `timeout` for the reply, and returns the
/// `result` payload or a structured [`DaemonRpcError`].
#[cfg(unix)]
pub fn call_daemon_rpc_with_timeout(
    method: &str,
    params: Value,
    socket_override: Option<&Path>,
    timeout: Duration,
) -> Result<Value, DaemonRpcError> {
    use super::protocol::{RpcRequest, RpcResponse, MAX_FRAME_BYTES, PROTOCOL_VERSION};
    use crate::ndjson::read_frame;
    use std::io::{BufReader, Write};
    use std::os::unix::net::UnixStream;

    let socket_path = resolve_socket_path(socket_override).map_err(DaemonRpcError::Unavailable)?;
    let mut stream = UnixStream::connect(&socket_path).map_err(|err| {
        DaemonRpcError::Unavailable(format!(
            "wayloded daemon is unavailable at {}: {err}. Start it with `wayloded --listen` or set {DAEMON_SOCKET_ENV}.",
            socket_path.display()
        ))
    })?;

    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let req = RpcRequest {
        protocol: Some(PROTOCOL_VERSION.to_string()),
        id: Value::from(1),
        method: method.to_string(),
        params,
        timeout_ms: None,
    };
    let mut encoded = serde_json::to_string(&req).map_err(|e| {
        DaemonRpcError::Transport(format!("failed to serialize daemon RPC request: {e}"))
    })?;
    encoded.push('\n');
    stream
        .write_all(encoded.as_bytes())
        .and_then(|()| stream.flush())
        .map_err(|e| {
            DaemonRpcError::Transport(format!("failed to write request to wayloded daemon: {e}"))
        })?;

    let mut reader = BufReader::new(stream);
    let line = read_frame(&mut reader, MAX_FRAME_BYTES)
        .map_err(|e| {
            DaemonRpcError::Transport(format!(
                "failed reading response from wayloded daemon: {e:?}"
            ))
        })?
        .ok_or_else(|| {
            DaemonRpcError::Transport(
                "wayloded daemon closed the connection without replying".to_string(),
            )
        })?;

    let resp: RpcResponse = serde_json::from_str(line.trim()).map_err(|e| {
        DaemonRpcError::Transport(format!(
            "invalid JSON-RPC response from wayloded daemon: {e}"
        ))
    })?;
    if let Some(err) = resp.error {
        return Err(DaemonRpcError::Rpc(err));
    }
    resp.result.ok_or_else(|| {
        DaemonRpcError::Transport("wayloded daemon returned neither result nor error".to_string())
    })
}

#[cfg(not(unix))]
pub fn call_daemon_rpc_with_timeout(
    method: &str,
    _params: Value,
    socket_override: Option<&Path>,
    _timeout: Duration,
) -> Result<Value, DaemonRpcError> {
    let target = resolve_socket_path(socket_override)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "<unavailable>".to_string());
    Err(DaemonRpcError::Unavailable(format!(
        "wayloded daemon RPC socket ({target}) for `{method}` is not supported on this platform; use `wayloded --serve-stdio`."
    )))
}

/// [`call_daemon_rpc_with_timeout`] with the default limit.
pub fn call_daemon_rpc_structured(
    method: &str,
    params: Value,
    socket_override: Option<&Path>,
) -> Result<Value, DaemonRpcError> {
    call_daemon_rpc_with_timeout(method, params, socket_override, DEFAULT_RPC_TIMEOUT)
}

/// Sends a single JSON-RPC request to the running `wayloded` daemon over its
/// local socket and returns the `result` payload or a clear actionable error.
pub fn call_daemon_rpc(
    method: &str,
    params: Value,
    socket_override: Option<&Path>,
) -> Result<Value, String> {
    call_daemon_rpc_structured(method, params, socket_override).map_err(|e| e.to_string())
}
