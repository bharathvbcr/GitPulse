// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Headless remote workspace daemon (`waylode daemon --serve-stdio`).
//!
//! Serves versioned NDJSON JSON-RPC (`waylode-daemon/v1`) over stdin/stdout so
//! a local Waylode client can inspect repositories, DevMap code intelligence,
//! worktrees, and `waylode-ptyd` terminal sessions over strict SSH using only
//! the single `waylode` binary.

pub mod client;
pub mod handlers;
pub mod protocol;
pub mod ptyd_handoff;

#[cfg(test)]
mod tests;

pub use client::{
    call_daemon_rpc, call_daemon_rpc_with_timeout, default_socket_path, resolve_socket_path,
    DaemonRpcError, DAEMON_SOCKET_ENV,
};
pub use handlers::{collect_capabilities, resolve_trusted_repo};
pub use protocol::{
    BestOfNRaceParams, CodeintelImpactParams, CodeintelSearchParams, DaemonCapabilities,
    DrainAndShutdownParams, DrainAndShutdownResult, HandshakeParams, HandshakeResult,
    HostPressureSummary, LegacyPtydSummary, PingResult, PtydAvailability, PtydSessionsResult,
    RepoParams, RpcError, RpcRequest, RpcResponse, ToolAvailability, WorkloadStatusResult,
    WorktreesResult, DEFAULT_TIMEOUT_MS, MAX_FRAME_BYTES, MAX_TIMEOUT_MS, MIN_TIMEOUT_MS,
    PROTOCOL_VERSION, SUPPORTED_METHODS,
};

use crate::ndjson::{read_frame, FrameError};
use serde_json::Value;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Shared runtime state across all connections served by one daemon instance.
#[derive(Debug, Default)]
pub(crate) struct DaemonRuntime {
    draining: AtomicBool,
    shutdown: AtomicBool,
    active_rpcs: AtomicUsize,
    active_conns: AtomicUsize,
}

pub(crate) struct ActiveRpcGuard<'a>(&'a DaemonRuntime);

impl Drop for ActiveRpcGuard<'_> {
    fn drop(&mut self) {
        self.0.active_rpcs.fetch_sub(1, Ordering::AcqRel);
    }
}

struct ActiveConnGuard(Arc<DaemonRuntime>);

impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        self.0.active_conns.fetch_sub(1, Ordering::AcqRel);
    }
}

impl DaemonRuntime {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn begin_drain(&self) {
        self.draining.store(true, Ordering::Release);
    }

    pub(crate) fn is_draining(&self) -> bool {
        self.draining.load(Ordering::Acquire)
    }

    pub(crate) fn request_shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
    }

    pub(crate) fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::Acquire)
    }

    pub(crate) fn active_rpcs(&self) -> usize {
        self.active_rpcs.load(Ordering::Acquire)
    }

    pub(crate) fn enter_rpc(&self) -> ActiveRpcGuard<'_> {
        self.active_rpcs.fetch_add(1, Ordering::AcqRel);
        ActiveRpcGuard(self)
    }

    fn enter_conn(self: &Arc<Self>) -> ActiveConnGuard {
        self.active_conns.fetch_add(1, Ordering::AcqRel);
        ActiveConnGuard(Arc::clone(self))
    }

    fn active_conns(&self) -> usize {
        self.active_conns.load(Ordering::Acquire)
    }
}

/// Runtime configuration for a headless workspace daemon instance.
#[derive(Debug, Clone, Default)]
pub struct DaemonConfig {
    /// Optional default repository root (`--repo <path>`), validated at startup.
    pub default_repo: Option<PathBuf>,
    /// Optional `waylode-ptyd` host directory override (primarily for tests).
    pub ptyd_dir: Option<PathBuf>,
    /// Maximum frame size in bytes (defaults to [`MAX_FRAME_BYTES`]).
    pub max_frame_bytes: usize,
}

impl DaemonConfig {
    pub fn new(default_repo: Option<PathBuf>) -> Self {
        Self {
            default_repo,
            ptyd_dir: None,
            max_frame_bytes: MAX_FRAME_BYTES,
        }
    }
}

/// Runs the NDJSON JSON-RPC server over a private local Unix socket (`0700`
/// dir, `0600` socket, same-UID peer check) so short-lived CLI (`wl`) and MCP
/// (`waylode-mcp`) invocations share one long-lived daemon process. It lists and
/// compares Best-of-N races; it never starts one or changes one.
#[cfg(unix)]
pub fn serve_unix_socket(
    socket_path: &std::path::Path,
    config: DaemonConfig,
) -> Result<(), String> {
    let listener = crate::local_socket::bind_private(socket_path, "wayloded RPC socket")?;
    let runtime = Arc::new(DaemonRuntime::new());
    let expected_uid = unsafe { libc::geteuid() };

    while !runtime.is_shutdown() {
        match listener.accept() {
            Ok((stream, _addr)) => {
                match crate::local_socket::peer_uid(&stream) {
                    Some(uid) if uid == expected_uid => {}
                    Some(_) => {
                        log::warn!(
                            target: "wayloded",
                            "refused RPC socket peer with mismatched user identity"
                        );
                        continue;
                    }
                    None => {
                        log::warn!(
                            target: "wayloded",
                            "refused RPC socket peer whose user identity could not be verified"
                        );
                        continue;
                    }
                }
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(60)));
                let cfg = config.clone();
                let rt = Arc::clone(&runtime);
                let _ = crate::supervisor::spawn_one_of_many(
                    "wayloded-rpc-conn",
                    "wayloded-rpc-conn",
                    move || {
                        let _conn_guard = rt.enter_conn();
                        let Ok(writer_stream) = stream.try_clone() else {
                            return;
                        };
                        let reader = BufReader::new(stream);
                        let writer = BufWriter::new(writer_stream);
                        if let Ok(exited_by_shutdown) =
                            serve_streams_inner(reader, writer, &cfg, &rt)
                        {
                            if exited_by_shutdown {
                                rt.request_shutdown();
                            }
                        }
                    },
                );
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(err) => {
                return Err(format!("daemon socket accept failed: {err}"));
            }
        }
    }

    // Drop listener so no new clients connect, then give active connection
    // handlers a brief bounded window to finish flushing replies before exit.
    drop(listener);
    let flush_deadline = Instant::now() + Duration::from_millis(500);
    while runtime.active_conns() > 0 && Instant::now() < flush_deadline {
        std::thread::sleep(Duration::from_millis(10));
    }

    let _ = std::fs::remove_file(socket_path);
    Ok(())
}

/// Runs the NDJSON JSON-RPC server over the process's stdin and stdout until EOF
/// or `daemon.shutdown`.
pub fn serve_stdio(config: DaemonConfig) -> Result<(), String> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let reader = BufReader::new(stdin.lock());
    let writer = BufWriter::new(stdout.lock());
    serve_streams(reader, writer, &config)
}

/// Runs the NDJSON JSON-RPC loop over arbitrary `BufRead` / `Write` streams.
///
/// Rejects oversized or invalid UTF-8 frames without aborting the stream,
/// rejects malformed JSON with `-32700` parse errors, and exits cleanly on EOF
/// or `daemon.shutdown`.
pub fn serve_streams<R: BufRead, W: Write>(
    reader: R,
    writer: W,
    config: &DaemonConfig,
) -> Result<(), String> {
    let runtime = DaemonRuntime::new();
    let _ = serve_streams_inner(reader, writer, config, &runtime)?;
    Ok(())
}

fn serve_streams_inner<R: BufRead, W: Write>(
    mut reader: R,
    mut writer: W,
    config: &DaemonConfig,
    runtime: &DaemonRuntime,
) -> Result<bool, String> {
    let started = Instant::now();
    let max_bytes = if config.max_frame_bytes == 0 {
        MAX_FRAME_BYTES
    } else {
        config.max_frame_bytes
    };

    loop {
        let line = match read_frame(&mut reader, max_bytes) {
            Ok(Some(line)) => line,
            Ok(None) => return Ok(false),
            Err(err @ FrameError::TooLong(_)) => {
                write_response(
                    &mut writer,
                    &RpcResponse::err(Value::Null, RpcError::frame_too_large(max_bytes)),
                )?;
                let _ = err;
                continue;
            }
            Err(FrameError::NotUtf8) => {
                write_response(
                    &mut writer,
                    &RpcResponse::err(Value::Null, RpcError::invalid_utf8()),
                )?;
                continue;
            }
            Err(FrameError::Io(io_err)) => {
                return Err(format!("daemon stdin read failed: {io_err}"));
            }
        };

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let request: RpcRequest = match serde_json::from_str(trimmed) {
            Ok(req) => req,
            Err(err) => {
                write_response(
                    &mut writer,
                    &RpcResponse::err(
                        Value::Null,
                        RpcError::parse_error(format!("malformed JSON-RPC frame: {err}")),
                    ),
                )?;
                continue;
            }
        };

        let outcome = handlers::dispatch_request(request, config, runtime, started);
        write_response(&mut writer, &outcome.response)?;
        if outcome.should_exit {
            return Ok(true);
        }
    }
}

fn write_response<W: Write>(writer: &mut W, response: &RpcResponse) -> Result<(), String> {
    let encoded = serde_json::to_string(response)
        .map_err(|e| format!("failed to serialize daemon response: {e}"))?;
    writer
        .write_all(encoded.as_bytes())
        .and_then(|()| writer.write_all(b"\n"))
        .and_then(|()| writer.flush())
        .map_err(|e| format!("daemon stdout write failed: {e}"))
}
