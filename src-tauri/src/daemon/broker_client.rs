//! Local IPC client for routing `waylode-mcp` storage requests through the
//! `wayloded` SQLite storage broker with bounded timeouts and automatic local
//! fallback.
//!
//! Security boundary:
//! - Transport failures (absent socket, connection refused, timeout, broken
//!   pipe) return [`BrokerOutcome::Unavailable`], allowing `waylode-mcp` to
//!   degrade cleanly to direct local execution.
//! - Semantic JSON-RPC errors returned by the daemon (such as
//!   `repository_trust_required`, `path_traversal_refused`, `invalid_params`,
//!   or `internal_error` from workbench/ledger) return [`BrokerOutcome::RpcError`]
//!   and MUST be propagated directly rather than falling back.

use super::protocol::{RpcError, RpcRequest, RpcResponse, MAX_FRAME_BYTES, PROTOCOL_VERSION};
use serde_json::Value;
use std::path::PathBuf;
use std::time::Duration;

/// Default bounded IPC timeout for a broker round-trip so a stalled daemon
/// degrades to local execution rather than hanging an MCP tool call.
pub const DEFAULT_BROKER_IPC_TIMEOUT: Duration = Duration::from_secs(5);

/// Result of attempting to route a storage call through `wayloded`.
#[derive(Debug)]
pub enum BrokerOutcome {
    /// The broker executed the RPC and returned a JSON result value.
    Ok(Value),
    /// The broker was reachable and returned a semantic RPC error (must NOT
    /// trigger local fallback).
    RpcError(RpcError),
    /// The broker is not running, unreachable, or timed out (safe to fall back
    /// to direct local execution).
    Unavailable,
}

#[cfg(test)]
thread_local! {
    static TEST_SOCKET_OVERRIDE: std::cell::RefCell<Option<(PathBuf, Duration)>> =
        const { std::cell::RefCell::new(None) };
}

/// Installs a thread-local broker socket path and IPC timeout for tests so
/// unit tests never touch a developer's live `wayloded` socket.
#[cfg(test)]
pub(crate) fn with_test_broker_socket<R>(
    socket_path: Option<PathBuf>,
    timeout: Duration,
    f: impl FnOnce() -> R,
) -> R {
    struct Guard(Option<(PathBuf, Duration)>);
    impl Drop for Guard {
        fn drop(&mut self) {
            let prev = self.0.take();
            TEST_SOCKET_OVERRIDE.with(|cell| {
                *cell.borrow_mut() = prev;
            });
        }
    }
    let next = socket_path.map(|p| (p, timeout));
    let prev = TEST_SOCKET_OVERRIDE.with(|cell| std::mem::replace(&mut *cell.borrow_mut(), next));
    let _guard = Guard(prev);
    f()
}

fn resolved_socket_and_timeout() -> Option<(PathBuf, Duration)> {
    #[cfg(test)]
    {
        TEST_SOCKET_OVERRIDE.with(|cell| cell.borrow().clone())
    }
    #[cfg(not(test))]
    {
        #[cfg(unix)]
        {
            let path = super::socket_server::default_socket_path()?;
            Some((path, DEFAULT_BROKER_IPC_TIMEOUT))
        }
        #[cfg(not(unix))]
        {
            None
        }
    }
}

/// Sends one `waylode-daemon/v1` RPC request to the local `wayloded` storage
/// broker if available.
pub fn call_broker(method: &str, params: Value) -> BrokerOutcome {
    let Some((socket_path, timeout)) = resolved_socket_and_timeout() else {
        return BrokerOutcome::Unavailable;
    };
    call_broker_at(&socket_path, method, params, timeout)
}

/// Sends one `waylode-daemon/v1` RPC request to a specific broker socket path
/// with a bounded I/O timeout.
#[cfg(unix)]
pub fn call_broker_at(
    socket_path: &std::path::Path,
    method: &str,
    params: Value,
    timeout: Duration,
) -> BrokerOutcome {
    use crate::ndjson::read_frame;
    use std::cell::RefCell;
    use std::io::{BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct CachedConn {
        path: PathBuf,
        stream: UnixStream,
    }

    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    thread_local! {
        static CONN: RefCell<Option<CachedConn>> = const { RefCell::new(None) };
    }

    if !socket_path.exists() {
        return BrokerOutcome::Unavailable;
    }

    let req_id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let request = RpcRequest {
        protocol: Some(PROTOCOL_VERSION.to_string()),
        id: Value::from(req_id),
        method: method.to_string(),
        params,
        timeout_ms: Some(u64::try_from(timeout.as_millis()).unwrap_or(5_000)),
    };
    let Ok(mut payload) = serde_json::to_string(&request) else {
        return BrokerOutcome::Unavailable;
    };
    payload.push('\n');

    CONN.with(|pool| {
        // Attempt once on a pooled connection, then reconnect once on broken pipe/EOF.
        for attempt in 0..2 {
            let mut guard = pool.borrow_mut();
            let needs_connect = guard.as_ref().is_none_or(|c| c.path != socket_path);
            if needs_connect {
                *guard = None;
                let Ok(stream) = UnixStream::connect(socket_path) else {
                    return BrokerOutcome::Unavailable;
                };
                *guard = Some(CachedConn {
                    path: socket_path.to_path_buf(),
                    stream,
                });
            }

            let Some(cached) = guard.as_mut() else {
                return BrokerOutcome::Unavailable;
            };
            let _ = cached.stream.set_read_timeout(Some(timeout));
            let _ = cached.stream.set_write_timeout(Some(timeout));

            if cached.stream.write_all(payload.as_bytes()).is_err()
                || cached.stream.flush().is_err()
            {
                *guard = None;
                if attempt == 0 && !needs_connect {
                    continue;
                }
                return BrokerOutcome::Unavailable;
            }

            let Ok(read_stream) = cached.stream.try_clone() else {
                *guard = None;
                return BrokerOutcome::Unavailable;
            };
            let mut reader = BufReader::new(read_stream);
            match read_frame(&mut reader, MAX_FRAME_BYTES) {
                Ok(Some(line)) => {
                    let Ok(resp) = serde_json::from_str::<RpcResponse>(line.trim()) else {
                        *guard = None;
                        return BrokerOutcome::Unavailable;
                    };
                    if let Some(err) = resp.error {
                        return BrokerOutcome::RpcError(err);
                    }
                    if let Some(result) = resp.result {
                        return BrokerOutcome::Ok(result);
                    }
                    return BrokerOutcome::Unavailable;
                }
                Ok(None) => {
                    *guard = None;
                    if attempt == 0 && !needs_connect {
                        continue;
                    }
                    return BrokerOutcome::Unavailable;
                }
                Err(err) => {
                    *guard = None;
                    let is_timeout = matches!(
                        err,
                        crate::ndjson::FrameError::Io(ref io_err)
                            if matches!(
                                io_err.kind(),
                                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                            )
                    );
                    if attempt == 0 && !needs_connect && !is_timeout {
                        continue;
                    }
                    return BrokerOutcome::Unavailable;
                }
            }
        }

        BrokerOutcome::Unavailable
    })
}

#[cfg(not(unix))]
pub fn call_broker_at(
    _socket_path: &std::path::Path,
    _method: &str,
    _params: Value,
    _timeout: Duration,
) -> BrokerOutcome {
    BrokerOutcome::Unavailable
}
