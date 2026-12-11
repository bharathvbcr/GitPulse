//! Headless remote workspace daemon (`waylode daemon --serve-stdio`).
//!
//! Serves versioned NDJSON JSON-RPC (`waylode-daemon/v1`) over stdin/stdout so
//! a local Waylode client can inspect repositories, DevMap code intelligence,
//! worktrees, and `waylode-ptyd` terminal sessions over strict SSH using only
//! the single `waylode` binary.

pub mod cron;
pub mod handlers;
pub mod protocol;
pub mod routines_store;
pub mod scheduler;
pub mod service;

#[cfg(test)]
mod tests;

pub use handlers::{collect_capabilities, resolve_trusted_repo};
pub use protocol::{
    CodeintelImpactParams, CodeintelSearchParams, DaemonCapabilities, GitHubTriggerFilter,
    HandshakeParams, HandshakeResult, HostPressureSummary, LegacyPtydSummary, PingResult,
    PtydAvailability, PtydSessionsResult, RepoParams, RoutineRecord, RoutineRunRecord,
    RoutineServiceStatus, RoutinesDeleteParams, RoutinesListParams, RoutinesListResult,
    RoutinesPutParams, RoutinesRunNowParams, RoutinesStatusParams, RoutinesStatusResult, RpcError,
    RpcRequest, RpcResponse, ToolAvailability, WorktreesResult, DEFAULT_TIMEOUT_MS,
    MAX_FRAME_BYTES, MAX_TIMEOUT_MS, MIN_TIMEOUT_MS, PROTOCOL_VERSION, SUPPORTED_METHODS,
};
pub use scheduler::{run_tick_once, serve_scheduler, SchedulerConfig, TickReport};

use crate::ndjson::{read_frame, FrameError};
use serde_json::Value;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::time::Instant;

/// Runtime configuration for a headless stdio daemon instance.
#[derive(Debug, Clone, Default)]
pub struct DaemonConfig {
    /// Optional default repository root (`--repo <path>`), validated at startup.
    pub default_repo: Option<PathBuf>,
    /// Optional `waylode-ptyd` host directory override (primarily for tests).
    pub ptyd_dir: Option<PathBuf>,
    /// Optional profile directory override holding `routines.sqlite` and `workbench.sqlite`.
    pub profile_dir: Option<PathBuf>,
    /// Maximum frame size in bytes (defaults to [`MAX_FRAME_BYTES`]).
    pub max_frame_bytes: usize,
}

impl DaemonConfig {
    pub fn new(default_repo: Option<PathBuf>) -> Self {
        Self {
            default_repo,
            ptyd_dir: None,
            profile_dir: None,
            max_frame_bytes: MAX_FRAME_BYTES,
        }
    }

    pub fn effective_profile_dir(&self) -> Result<PathBuf, String> {
        if let Some(dir) = &self.profile_dir {
            return Ok(dir.clone());
        }
        crate::tool_config::default_config_dir()
            .ok_or_else(|| "Waylode profile directory is unavailable".to_string())
    }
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
    mut reader: R,
    mut writer: W,
    config: &DaemonConfig,
) -> Result<(), String> {
    let started = Instant::now();
    let max_bytes = if config.max_frame_bytes == 0 {
        MAX_FRAME_BYTES
    } else {
        config.max_frame_bytes
    };

    loop {
        let line = match read_frame(&mut reader, max_bytes) {
            Ok(Some(line)) => line,
            Ok(None) => return Ok(()),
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
            return Ok(());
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
