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

pub use client::{call_daemon_rpc, default_socket_path, resolve_socket_path, DAEMON_SOCKET_ENV};
pub use handlers::{collect_capabilities, resolve_trusted_repo};
pub use protocol::{
    BestOfNRaceParams, CampaignCancelParams, CampaignCreateParams, CampaignLandParams,
    CampaignStartParams, CampaignStatusParams, CodeintelImpactParams, CodeintelSearchParams,
    DaemonCapabilities, HandshakeParams, HandshakeResult, HostPressureSummary, LegacyPtydSummary,
    PingResult, PtydAvailability, PtydSessionsResult, RepoParams, RpcError, RpcRequest,
    RpcResponse, ToolAvailability, WorktreesResult, DEFAULT_TIMEOUT_MS, MAX_FRAME_BYTES,
    MAX_TIMEOUT_MS, MIN_TIMEOUT_MS, PROTOCOL_VERSION, SUPPORTED_METHODS,
};

use crate::ndjson::{read_frame, FrameError};
use serde_json::Value;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::time::Instant;

/// Runtime configuration for a headless workspace daemon instance.
#[derive(Clone, Default)]
pub struct DaemonConfig {
    /// Optional default repository root (`--repo <path>`), validated at startup.
    pub default_repo: Option<PathBuf>,
    /// Optional `waylode-ptyd` host directory override (primarily for tests).
    pub ptyd_dir: Option<PathBuf>,
    /// Maximum frame size in bytes (defaults to [`MAX_FRAME_BYTES`]).
    pub max_frame_bytes: usize,
    /// Optional campaign runner override (defaults to [`crate::campaigns::shared_campaign_runner`]).
    pub campaign_runner: Option<std::sync::Arc<crate::campaigns::CampaignRunner>>,
    /// Optional headless campaign node launcher override (defaults to [`crate::campaigns::HeadlessCampaignLauncher`]).
    pub campaign_launcher: Option<std::sync::Arc<dyn crate::campaigns::CampaignNodeLauncher>>,
}

impl std::fmt::Debug for DaemonConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonConfig")
            .field("default_repo", &self.default_repo)
            .field("ptyd_dir", &self.ptyd_dir)
            .field("max_frame_bytes", &self.max_frame_bytes)
            .field("has_campaign_runner", &self.campaign_runner.is_some())
            .field("has_campaign_launcher", &self.campaign_launcher.is_some())
            .finish()
    }
}

impl DaemonConfig {
    pub fn new(default_repo: Option<PathBuf>) -> Self {
        Self {
            default_repo,
            ptyd_dir: None,
            max_frame_bytes: MAX_FRAME_BYTES,
            campaign_runner: None,
            campaign_launcher: None,
        }
    }
}

/// Answers one RPC in this process, as a daemon with `config` would: for a CLI
/// command that is to work without one.
pub fn call_in_process(
    method: &str,
    params: Value,
    config: &DaemonConfig,
) -> Result<Value, String> {
    let request = RpcRequest {
        protocol: Some(PROTOCOL_VERSION.to_string()),
        id: Value::from(1),
        method: method.to_string(),
        params,
        timeout_ms: None,
    };
    let response = handlers::dispatch_request(request, config, Instant::now()).response;
    if let Some(err) = response.error {
        return Err(format!("{} ({}): {}", err.kind, err.code, err.message));
    }
    response
        .result
        .ok_or_else(|| format!("`{method}` returned neither result nor error"))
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
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    let listener = crate::local_socket::bind_private(socket_path, "wayloded RPC socket")?;
    let shutdown = Arc::new(AtomicBool::new(false));
    let expected_uid = unsafe { libc::geteuid() };

    while !shutdown.load(Ordering::Acquire) {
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
                let flag = Arc::clone(&shutdown);
                let _ = crate::supervisor::spawn_one_of_many(
                    "wayloded-rpc-conn",
                    "wayloded-rpc-conn",
                    move || {
                        let Ok(writer_stream) = stream.try_clone() else {
                            return;
                        };
                        let reader = BufReader::new(stream);
                        let writer = BufWriter::new(writer_stream);
                        if let Ok(exited_by_shutdown) = serve_streams_inner(reader, writer, &cfg) {
                            if exited_by_shutdown {
                                flag.store(true, Ordering::Release);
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
    let _ = serve_streams_inner(reader, writer, config)?;
    Ok(())
}

fn serve_streams_inner<R: BufRead, W: Write>(
    mut reader: R,
    mut writer: W,
    config: &DaemonConfig,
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

        let outcome = handlers::dispatch_request(request, config, started);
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
