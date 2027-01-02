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
    call_daemon_rpc, call_daemon_rpc_structured, call_daemon_rpc_with_timeout, default_socket_path,
    resolve_socket_path, DaemonRpcError, DAEMON_SOCKET_ENV,
};
pub use handlers::{collect_capabilities, resolve_trusted_repo};
pub use protocol::{
    BestOfNRaceParams, CampaignCancelParams, CampaignCreateParams, CampaignLandParams,
    CampaignStartParams, CampaignStatusParams, CodeintelImpactParams, CodeintelSearchParams,
    DaemonCapabilities, DaemonLifecyclePhase, DaemonWorkloadStatusResult, DrainAndShutdownParams,
    DrainAndShutdownResult, HandshakeParams, HandshakeResult, HostPressureSummary,
    LegacyPtydSummary, PingResult, PtydAvailability, PtydSessionsResult, RepoParams, RpcError,
    RpcRequest, RpcResponse, ToolAvailability, UpdaterApplyStagedParams, UpdaterApplyStagedResult,
    WorktreesResult, DEFAULT_TIMEOUT_MS, MAX_FRAME_BYTES, MAX_TIMEOUT_MS, MIN_TIMEOUT_MS,
    PROTOCOL_VERSION, SUPPORTED_METHODS,
};

use crate::ndjson::{read_frame, FrameError};
use serde_json::Value;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Exit code emitted when `wayloded --listen` completes a staged suite update
/// under systemd supervision so systemd restarts the unit onto the swapped binary.
pub const SYSTEMD_UPDATE_RESTART_EXIT_CODE: i32 = 75;

/// Whether systemd started this very process, and so restarts it.
///
/// `NOTIFY_SOCKET` and `INVOCATION_ID` alone do not say so: a shell in a
/// systemd session passes them on to all it starts, and a daemon started there
/// that exited for a restart would stay down. `SYSTEMD_EXEC_PID` (systemd 248)
/// names the process systemd started; the other two decide only without it.
pub fn is_systemd_supervised() -> bool {
    if let Some(pid) = std::env::var_os("SYSTEMD_EXEC_PID") {
        return pid.to_str().and_then(|p| p.trim().parse().ok()) == Some(std::process::id());
    }
    std::env::var_os("NOTIFY_SOCKET").is_some() || std::env::var_os("INVOCATION_ID").is_some()
}

/// Transport carrying NDJSON JSON-RPC frames into `wayloded`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonTransport {
    UnixSocket,
    Stdio,
}

/// Details needed to self-exec onto the swapped `wayloded` binary after a
/// verified `updater.apply_staged` completes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRestart {
    pub binary_path: PathBuf,
    pub target_version: String,
}

/// Outcome returned when `serve_unix_socket_with_outcome` exits cleanly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonServeOutcome {
    Shutdown,
    Restart(PendingRestart),
}

struct LifecycleInner {
    phase: DaemonLifecyclePhase,
    active_rpcs: usize,
    shutdown_requested: bool,
    pending_restart: Option<PendingRestart>,
}

/// Shared lifecycle coordinator for `wayloded` that tracks in-flight RPC
/// handlers, blocks new non-status requests while draining, and serializes
/// `updater.apply_staged` against concurrent daemon work.
pub struct DaemonLifecycle {
    inner: Mutex<LifecycleInner>,
    idle_cv: Condvar,
}

impl Default for DaemonLifecycle {
    fn default() -> Self {
        Self::new()
    }
}

impl DaemonLifecycle {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(LifecycleInner {
                phase: DaemonLifecyclePhase::Running,
                active_rpcs: 0,
                shutdown_requested: false,
                pending_restart: None,
            }),
            idle_cv: Condvar::new(),
        }
    }

    pub fn phase(&self) -> DaemonLifecyclePhase {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .phase
    }

    pub fn active_rpcs(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .active_rpcs
    }

    pub fn is_shutdown_requested(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .shutdown_requested
    }

    pub fn request_shutdown(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.shutdown_requested = true;
    }

    pub fn take_pending_restart(&self) -> Option<PendingRestart> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pending_restart
            .take()
    }

    /// Returns `true` for lightweight read-only status probes that remain
    /// responsive while the daemon is draining for an update.
    pub fn is_allowed_while_draining(method: &str) -> bool {
        matches!(
            method,
            "daemon.ping" | "daemon.capabilities" | "daemon.handshake" | "daemon.workload_status"
        )
    }

    /// Registers an active RPC handler. While the daemon is `Draining` or
    /// `ApplyingUpdate`, all non-status/mutating requests are refused with
    /// [`RpcError::daemon_draining`].
    pub fn try_enter_rpc(
        self: &Arc<Self>,
        method: &str,
    ) -> Result<Option<ActiveRpcGuard>, RpcError> {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if Self::is_allowed_while_draining(method) {
            return Ok(None);
        }
        if guard.phase != DaemonLifecyclePhase::Running {
            return Err(RpcError::daemon_draining(format!(
                "wayloded is {:?} before it stops or restarts; refusing '{method}'",
                guard.phase
            )));
        }
        guard.active_rpcs += 1;
        Ok(Some(ActiveRpcGuard {
            lifecycle: Arc::clone(self),
        }))
    }

    /// Transitions `Running -> Draining` atomically. Dropping the returned
    /// [`DrainGuard`] restores `Running` unless [`DrainGuard::commit_restart`]
    /// is called after a verified swap.
    pub fn begin_drain(self: &Arc<Self>) -> Result<DrainGuard, RpcError> {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.phase != DaemonLifecyclePhase::Running {
            return Err(RpcError::daemon_draining(format!(
                "wayloded is already {:?}; refusing to drain it twice",
                guard.phase
            )));
        }
        guard.phase = DaemonLifecyclePhase::Draining;
        Ok(DrainGuard {
            lifecycle: Arc::clone(self),
            committed: false,
        })
    }

    /// Waits up to `timeout` for all tracked in-flight RPC handlers to finish.
    pub fn wait_for_idle(&self, timeout: Duration) -> Result<(), usize> {
        let deadline = Instant::now() + timeout;
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        while guard.active_rpcs > 0 {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(guard.active_rpcs);
            };
            if remaining.is_zero() {
                return Err(guard.active_rpcs);
            }
            let (next_guard, wait_res) = self
                .idle_cv
                .wait_timeout(guard, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            guard = next_guard;
            if wait_res.timed_out() && guard.active_rpcs > 0 {
                return Err(guard.active_rpcs);
            }
        }
        Ok(())
    }
}

/// RAII guard for a tracked in-flight RPC handler.
pub struct ActiveRpcGuard {
    lifecycle: Arc<DaemonLifecycle>,
}

impl Drop for ActiveRpcGuard {
    fn drop(&mut self) {
        let mut guard = self
            .lifecycle
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.active_rpcs = guard.active_rpcs.saturating_sub(1);
        if guard.active_rpcs == 0 {
            self.lifecycle.idle_cv.notify_all();
        }
    }
}

/// RAII guard for `Draining -> ApplyingUpdate` transitions; restores `Running`
/// on drop if the update was deferred, refused, or rolled back.
pub struct DrainGuard {
    lifecycle: Arc<DaemonLifecycle>,
    committed: bool,
}

impl DrainGuard {
    pub fn enter_applying_update(&self) {
        let mut guard = self
            .lifecycle
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.phase = DaemonLifecyclePhase::ApplyingUpdate;
    }

    /// Keeps refusing new work until the process is gone.
    pub fn commit_shutdown(&mut self) {
        self.lifecycle.request_shutdown();
        self.committed = true;
    }

    pub fn commit_restart(&mut self, pending: PendingRestart) {
        let mut guard = self
            .lifecycle
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.pending_restart = Some(pending);
        guard.shutdown_requested = true;
        self.committed = true;
    }
}

impl Drop for DrainGuard {
    fn drop(&mut self) {
        if !self.committed {
            let mut guard = self
                .lifecycle
                .inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.phase = DaemonLifecyclePhase::Running;
            self.lifecycle.idle_cv.notify_all();
        }
    }
}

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
    // `Stdio`: nothing here may swap the suite this process runs from.
    let response = handlers::dispatch_request(
        request,
        config,
        Instant::now(),
        &Arc::new(DaemonLifecycle::new()),
        DaemonTransport::Stdio,
    )
    .response;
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
    let _ = serve_unix_socket_with_outcome(socket_path, config)?;
    Ok(())
}

/// Runs the Unix socket RPC server and returns whether it exited due to a
/// normal shutdown or a verified `updater.apply_staged` self-restart.
#[cfg(unix)]
pub fn serve_unix_socket_with_outcome(
    socket_path: &std::path::Path,
    config: DaemonConfig,
) -> Result<DaemonServeOutcome, String> {
    let lifecycle = Arc::new(DaemonLifecycle::new());
    serve_unix_socket_with_lifecycle(socket_path, config, lifecycle)
}

/// Runs the Unix socket RPC server with an explicit [`DaemonLifecycle`]
/// instance (allowing tests to observe or coordinate lifecycle state directly).
#[cfg(unix)]
pub fn serve_unix_socket_with_lifecycle(
    socket_path: &std::path::Path,
    config: DaemonConfig,
    lifecycle: Arc<DaemonLifecycle>,
) -> Result<DaemonServeOutcome, String> {
    serve_unix_socket_inner(
        socket_path,
        config,
        lifecycle,
        crate::local_socket::peer_uid,
    )
}

/// Internal seam allowing integration tests to supply deterministic peer UID
/// readings (mismatched UID and unreadable `None`) without changing the
/// production [`serve_unix_socket`] credential check.
#[cfg(unix)]
#[doc(hidden)]
pub fn serve_unix_socket_with_peer_uid<F>(
    socket_path: &std::path::Path,
    config: DaemonConfig,
    read_peer_uid: F,
) -> Result<(), String>
where
    F: FnMut(&std::os::unix::net::UnixStream) -> Option<u32>,
{
    let lifecycle = Arc::new(DaemonLifecycle::new());
    let _ = serve_unix_socket_inner(socket_path, config, lifecycle, read_peer_uid)?;
    Ok(())
}

#[cfg(unix)]
fn serve_unix_socket_inner<F>(
    socket_path: &std::path::Path,
    config: DaemonConfig,
    lifecycle: Arc<DaemonLifecycle>,
    mut read_peer_uid: F,
) -> Result<DaemonServeOutcome, String>
where
    F: FnMut(&std::os::unix::net::UnixStream) -> Option<u32>,
{
    use std::sync::atomic::{AtomicBool, Ordering};

    let listener = crate::local_socket::bind_private(socket_path, "wayloded RPC socket")?;
    let shutdown = Arc::new(AtomicBool::new(false));
    let expected_uid = unsafe { libc::geteuid() };

    while !shutdown.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _addr)) => {
                match read_peer_uid(&stream) {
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
                let lc = Arc::clone(&lifecycle);
                let _ = crate::supervisor::spawn_one_of_many(
                    "wayloded-rpc-conn",
                    "wayloded-rpc-conn",
                    move || {
                        let Ok(writer_stream) = stream.try_clone() else {
                            return;
                        };
                        let reader = BufReader::new(stream);
                        let writer = BufWriter::new(writer_stream);
                        let res = serve_streams_inner(
                            reader,
                            writer,
                            &cfg,
                            &lc,
                            DaemonTransport::UnixSocket,
                        );
                        if let Ok(exited_by_shutdown) = res {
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

    drop(listener);
    // A request still being answered holds its guard until its reply is written.
    let _ = lifecycle.wait_for_idle(Duration::from_millis(500));
    let _ = std::fs::remove_file(socket_path);
    if let Some(pending) = lifecycle.take_pending_restart() {
        Ok(DaemonServeOutcome::Restart(pending))
    } else {
        Ok(DaemonServeOutcome::Shutdown)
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
    reader: R,
    writer: W,
    config: &DaemonConfig,
) -> Result<(), String> {
    let lifecycle = Arc::new(DaemonLifecycle::new());
    let _ = serve_streams_inner(reader, writer, config, &lifecycle, DaemonTransport::Stdio)?;
    Ok(())
}

fn serve_streams_inner<R: BufRead, W: Write>(
    mut reader: R,
    mut writer: W,
    config: &DaemonConfig,
    lifecycle: &Arc<DaemonLifecycle>,
    transport: DaemonTransport,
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

        let outcome = handlers::dispatch_request(request, config, started, lifecycle, transport);
        write_response(&mut writer, &outcome.response)?;
        let should_exit = outcome.should_exit;
        // Only now is the request done: a restart waits for its reply too.
        drop(outcome);
        if should_exit {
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
