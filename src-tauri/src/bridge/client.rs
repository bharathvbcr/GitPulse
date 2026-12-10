//! Desktop client and auto-launch bootstrap for the local `wayloded` bridge.
//!
//! Provides:
//! - Versioned handshake check (`BridgeConnectStatus::Connected`,
//!   `VersionMismatch`, `Unavailable`).
//! - Optional auto-launch of the sibling `wayloded --bridge` binary when the
//!   socket is absent (never blocks UI startup, falls back cleanly when
//!   `wayloded` is not installed).
//! - Fast request/response proxy helpers used by `commands/runners.rs` and
//!   `mavi/ssh.rs`.

use super::protocol::{BridgeMaviProbe, BridgeRequest, BridgeResponse, MAX_BRIDGE_FRAME_BYTES};
use super::{BRIDGE_BINARY, BRIDGE_BINARY_ENV, BRIDGE_PROTOCOL_VERSION};
use crate::remote::ptyd_handoff::{TakeoverAck, TakeoverPtydRequest};
use crate::runner::transport::supervisor::MachineStatusSnapshot;
use crate::runner::types::{RunnerSession, RunnerStatus};
use base64::Engine as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Default I/O timeout for ordinary bridge requests (status, cached sessions, handshake).
const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum wait after auto-launching `wayloded --bridge` for its socket to appear.
const AUTO_LAUNCH_DEADLINE: Duration = Duration::from_secs(3);

/// Outcome of probing or connecting to the local `wayloded` bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeConnectStatus {
    Connected {
        daemon_version: String,
        daemon_pid: u32,
        relay_active: bool,
    },
    VersionMismatch {
        daemon_version: String,
        desktop_version: String,
        daemon_pid: u32,
        relay_active: bool,
    },
    Unavailable(String),
}

/// Synchronous client talking to a single `wayloded` bridge Unix socket path.
#[derive(Debug, Clone)]
pub struct BridgeClient {
    socket_path: PathBuf,
    timeout: Duration,
}

impl BridgeClient {
    pub fn new(socket_path: PathBuf) -> Self {
        Self {
            socket_path,
            timeout: DEFAULT_CALL_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Sends one [`BridgeRequest`] and reads one [`BridgeResponse`].
    #[cfg(unix)]
    pub fn call(&self, request: &BridgeRequest) -> Result<BridgeResponse, String> {
        self.call_with_timeout(request, self.timeout)
    }

    #[cfg(unix)]
    pub fn call_with_timeout(
        &self,
        request: &BridgeRequest,
        timeout: Duration,
    ) -> Result<BridgeResponse, String> {
        use crate::ndjson::read_frame;
        use std::io::{BufReader, Write};
        use std::os::unix::net::UnixStream;

        let mut stream = UnixStream::connect(&self.socket_path).map_err(|e| {
            format!(
                "bridge socket unavailable ({}): {e}",
                self.socket_path.display()
            )
        })?;
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));

        let mut encoded = serde_json::to_vec(request)
            .map_err(|e| format!("failed to encode bridge request: {e}"))?;
        encoded.push(b'\n');
        stream
            .write_all(&encoded)
            .and_then(|()| stream.flush())
            .map_err(|e| format!("bridge socket write failed: {e}"))?;

        let mut reader = BufReader::new(stream);
        let line = match read_frame(&mut reader, MAX_BRIDGE_FRAME_BYTES) {
            Ok(Some(line)) => line,
            Ok(None) => return Err("bridge closed connection without replying".into()),
            Err(err) => return Err(format!("bridge read failed: {err:?}")),
        };
        serde_json::from_str::<BridgeResponse>(line.trim())
            .map_err(|e| format!("invalid bridge response JSON: {e}"))
    }

    #[cfg(not(unix))]
    pub fn call(&self, _request: &BridgeRequest) -> Result<BridgeResponse, String> {
        Err("local Unix socket bridge is only supported on Unix platforms".into())
    }

    #[cfg(not(unix))]
    pub fn call_with_timeout(
        &self,
        _request: &BridgeRequest,
        _timeout: Duration,
    ) -> Result<BridgeResponse, String> {
        Err("local Unix socket bridge is only supported on Unix platforms".into())
    }

    /// Performs a versioned [`BridgeRequest::Handshake`] against the daemon.
    pub fn handshake(&self) -> BridgeConnectStatus {
        let desktop_version = env!("CARGO_PKG_VERSION").to_string();
        let req = BridgeRequest::Handshake {
            client_version: desktop_version.clone(),
            client_pid: std::process::id(),
        };
        match self.call(&req) {
            Ok(BridgeResponse::Handshake {
                protocol,
                daemon_version,
                daemon_pid,
                relay_active,
                version_match,
            }) => {
                if protocol != BRIDGE_PROTOCOL_VERSION || !version_match {
                    BridgeConnectStatus::VersionMismatch {
                        daemon_version,
                        desktop_version,
                        daemon_pid,
                        relay_active,
                    }
                } else {
                    BridgeConnectStatus::Connected {
                        daemon_version,
                        daemon_pid,
                        relay_active,
                    }
                }
            }
            Ok(BridgeResponse::Error { code, message }) => {
                BridgeConnectStatus::Unavailable(format!("{code}: {message}"))
            }
            Ok(other) => {
                BridgeConnectStatus::Unavailable(format!("unexpected handshake reply: {other:?}"))
            }
            Err(err) => BridgeConnectStatus::Unavailable(err),
        }
    }

    pub fn runner_status(&self) -> Result<(RunnerStatus, Vec<MachineStatusSnapshot>), String> {
        match self.call(&BridgeRequest::RunnerStatus)? {
            BridgeResponse::RunnerStatus { status, machines } => Ok((status.into(), machines)),
            BridgeResponse::Error { code, message } => Err(format!("{code}: {message}")),
            other => Err(format!("unexpected RunnerStatus reply: {other:?}")),
        }
    }

    pub fn runner_sessions(
        &self,
        repo_path: Option<&str>,
    ) -> Result<(Vec<RunnerSession>, Vec<MachineStatusSnapshot>), String> {
        match self.call(&BridgeRequest::RunnerSessions {
            repo_path: repo_path.map(str::to_string),
        })? {
            BridgeResponse::RunnerSessions { sessions, machines } => Ok((sessions, machines)),
            BridgeResponse::Error { code, message } => Err(format!("{code}: {message}")),
            other => Err(format!("unexpected RunnerSessions reply: {other:?}")),
        }
    }

    pub fn machine_snapshots(&self) -> Result<Vec<MachineStatusSnapshot>, String> {
        match self.call(&BridgeRequest::MachineSnapshots)? {
            BridgeResponse::MachineSnapshots { machines } => Ok(machines),
            BridgeResponse::Error { code, message } => Err(format!("{code}: {message}")),
            other => Err(format!("unexpected MachineSnapshots reply: {other:?}")),
        }
    }

    pub fn mavi_ssh_probe(&self, host: &str, dir: &str) -> Result<BridgeMaviProbe, String> {
        match self.call_with_timeout(
            &BridgeRequest::MaviSshProbe {
                host: host.to_string(),
                dir: dir.to_string(),
            },
            Duration::from_secs(25),
        )? {
            BridgeResponse::MaviSshProbe { probe } => Ok(probe),
            BridgeResponse::Error { code, message } => Err(format!("{code}: {message}")),
            other => Err(format!("unexpected MaviSshProbe reply: {other:?}")),
        }
    }

    pub fn mavi_ssh_run_remote(
        &self,
        host: &str,
        remote_script: &str,
        deadline: Duration,
        max_bytes: usize,
    ) -> Result<(bool, Vec<u8>, bool), String> {
        let timeout = deadline.saturating_add(Duration::from_secs(5));
        match self.call_with_timeout(
            &BridgeRequest::MaviSshRunRemote {
                host: host.to_string(),
                remote_script: remote_script.to_string(),
                deadline_ms: u64::try_from(deadline.as_millis()).unwrap_or(20_000),
                max_bytes,
            },
            timeout,
        )? {
            BridgeResponse::MaviSshRunRemote {
                ok,
                stdout_b64,
                truncated,
            } => {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(stdout_b64.as_bytes())
                    .map_err(|e| format!("invalid base64 from bridge: {e}"))?;
                Ok((ok, bytes, truncated))
            }
            BridgeResponse::Error { code, message } => Err(format!("{code}: {message}")),
            other => Err(format!("unexpected MaviSshRunRemote reply: {other:?}")),
        }
    }

    pub fn takeover_ptyd(&self, desktop_pid: u32) -> Result<TakeoverAck, String> {
        match self.call(&BridgeRequest::TakeoverPtyd(TakeoverPtydRequest {
            desktop_pid,
        }))? {
            BridgeResponse::TakeoverPtyd(ack) => Ok(ack),
            BridgeResponse::Error { code, message } => Err(format!("{code}: {message}")),
            other => Err(format!("unexpected TakeoverPtyd reply: {other:?}")),
        }
    }

    pub fn notify_desktop_disconnected(&self) -> Result<(), String> {
        match self.call(&BridgeRequest::DesktopDisconnected)? {
            BridgeResponse::Ack => Ok(()),
            BridgeResponse::Error { code, message } => Err(format!("{code}: {message}")),
            other => Err(format!("unexpected DesktopDisconnected reply: {other:?}")),
        }
    }

    pub fn shutdown(&self) -> Result<(), String> {
        match self.call(&BridgeRequest::Shutdown)? {
            BridgeResponse::Ack => Ok(()),
            BridgeResponse::Error { code, message } => Err(format!("{code}: {message}")),
            other => Err(format!("unexpected Shutdown reply: {other:?}")),
        }
    }
}

/// Locates the sibling `wayloded` binary beside `current_exe()`, or via
/// `WAYLODE_DAEMON` when set.
pub fn locate_wayloded_binary() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os(BRIDGE_BINARY_ENV) {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let sibling = exe.parent()?.join(BRIDGE_BINARY);
    if sibling.is_file() {
        return Some(sibling);
    }
    None
}

/// Ensures a local `wayloded` bridge is reachable for `config_dir`:
/// 1. Probes the existing socket with [`BridgeClient::handshake`].
/// 2. If already connected with matching version, returns `Connected`.
/// 3. If version-mismatched and NOT in `--relay` mode, requests a clean
///    shutdown and attempts to spawn the matching `wayloded --bridge` binary.
/// 4. If unavailable, attempts to auto-launch `wayloded --bridge --config-dir <dir>`
///    if the sibling binary is present, waiting up to [`AUTO_LAUNCH_DEADLINE`].
pub fn ensure_bridge_running(config_dir: &Path) -> BridgeConnectStatus {
    let sock = super::bridge_socket_path(config_dir);
    let client = BridgeClient::new(sock);

    match client.handshake() {
        status @ BridgeConnectStatus::Connected { .. } => return status,
        status @ BridgeConnectStatus::VersionMismatch {
            relay_active: true, ..
        } => {
            log::warn!(
                target: "wayloded",
                "wayloded --relay version mismatch detected ({status:?}); keeping relay alive"
            );
            return status;
        }
        BridgeConnectStatus::VersionMismatch {
            daemon_version,
            desktop_version,
            daemon_pid,
            relay_active: false,
        } => {
            log::warn!(
                target: "wayloded",
                "local wayloded bridge version mismatch (daemon={daemon_version} pid={daemon_pid}, desktop={desktop_version}); restarting local bridge"
            );
            let _ = client.shutdown();
            std::thread::sleep(Duration::from_millis(100));
        }
        BridgeConnectStatus::Unavailable(_) => {}
    }

    let Some(binary) = locate_wayloded_binary() else {
        return BridgeConnectStatus::Unavailable(
            "wayloded binary not found beside desktop executable".into(),
        );
    };

    if let Err(err) = spawn_local_bridge(&binary, config_dir) {
        return BridgeConnectStatus::Unavailable(format!("failed to auto-launch wayloded: {err}"));
    }

    let deadline = Instant::now() + AUTO_LAUNCH_DEADLINE;
    while Instant::now() < deadline {
        match client.handshake() {
            status @ BridgeConnectStatus::Connected { .. } => return status,
            status @ BridgeConnectStatus::VersionMismatch { .. } => return status,
            BridgeConnectStatus::Unavailable(_) => {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }

    client.handshake()
}

#[cfg(unix)]
fn spawn_local_bridge(binary: &Path, config_dir: &Path) -> Result<(), String> {
    use std::ffi::OsString;
    let args = [
        OsString::from("--bridge"),
        OsString::from("--config-dir"),
        config_dir.as_os_str().to_os_string(),
    ];
    crate::procguard::spawn_detached(binary, &args)
        .map(|_pid| ())
        .map_err(|e| e.to_string())
}

#[cfg(not(unix))]
fn spawn_local_bridge(_binary: &Path, _config_dir: &Path) -> Result<(), String> {
    Err("auto-launch is only supported on Unix platforms".into())
}

/// Desktop startup bootstrap called off-thread from `src-tauri/src/lib.rs`:
/// connects or auto-launches local `wayloded`, verifies version handshake, and
/// completes `TakeoverPtyd` if `wayloded --relay` is active.
pub fn bootstrap_desktop_bridge() -> BridgeConnectStatus {
    let Some(config_dir) = crate::tool_config::default_config_dir() else {
        return BridgeConnectStatus::Unavailable("config directory unavailable".into());
    };
    let status = ensure_bridge_running(&config_dir);
    match &status {
        BridgeConnectStatus::Connected {
            daemon_version,
            daemon_pid,
            relay_active,
        } => {
            log::info!(
                target: "wayloded",
                "connected to local wayloded bridge (pid={daemon_pid}, version={daemon_version}, relay_active={relay_active})"
            );
            if *relay_active {
                let client = BridgeClient::new(super::bridge_socket_path(&config_dir));
                match client.takeover_ptyd(std::process::id()) {
                    Ok(ack) => {
                        log::info!(
                            target: "wayloded",
                            "completed waylode-ptyd takeover from relay daemon (released_prior_link={})",
                            ack.released_prior_link
                        );
                    }
                    Err(err) => {
                        log::warn!(
                            target: "wayloded",
                            "waylode-ptyd takeover request failed: {err}"
                        );
                    }
                }
            }
        }
        BridgeConnectStatus::VersionMismatch {
            daemon_version,
            desktop_version,
            daemon_pid,
            ..
        } => {
            log::warn!(
                target: "wayloded",
                "wayloded bridge version mismatch (daemon={daemon_version} pid={daemon_pid}, desktop={desktop_version})"
            );
        }
        BridgeConnectStatus::Unavailable(reason) => {
            log::debug!(
                target: "wayloded",
                "local wayloded bridge unavailable (falling back to in-process runner service): {reason}"
            );
        }
    }
    status
}

// ---------------------------------------------------------------------------
// Global convenience proxies used by `commands/runners.rs` & `mavi/ssh.rs`
// ---------------------------------------------------------------------------

fn default_client() -> Option<BridgeClient> {
    super::default_socket_path()
        .filter(|p| p.exists())
        .map(BridgeClient::new)
}

/// Attempts to read [`RunnerStatus`] from local `wayloded`; returns `None` if
/// the bridge is not running so callers fall back to in-process `RunnerService`.
pub fn try_runner_status() -> Option<RunnerStatus> {
    let client = default_client()?;
    client.runner_status().ok().map(|(status, _)| status)
}

/// Attempts to read cached [`RunnerSession`] list from local `wayloded`
/// without blocking on serial 30-second SSH calls.
pub fn try_runner_sessions(repo_path: Option<&str>) -> Option<Vec<RunnerSession>> {
    let client = default_client()?;
    client
        .runner_sessions(repo_path)
        .ok()
        .map(|(sessions, _)| sessions)
}

/// Attempts to read [`MachineStatusSnapshot`] entries from local `wayloded`.
pub fn try_machine_snapshots() -> Option<Vec<MachineStatusSnapshot>> {
    let client = default_client()?;
    client.machine_snapshots().ok()
}

/// Attempts to proxy a Mavi SSH probe through local `wayloded`.
pub fn try_mavi_ssh_probe(host: &str, dir: &str) -> Option<BridgeMaviProbe> {
    let client = default_client()?;
    client.mavi_ssh_probe(host, dir).ok()
}

/// Outcome of a bridged Mavi SSH remote command: `(success, stdout, truncated)`.
pub type BridgeMaviRunOutcome = Result<(bool, Vec<u8>, bool), String>;

/// Attempts to proxy a Mavi SSH remote command through local `wayloded`.
pub fn try_mavi_ssh_run_remote(
    host: &str,
    remote_script: &str,
    deadline: Duration,
    max_bytes: usize,
) -> Option<BridgeMaviRunOutcome> {
    let client = default_client()?;
    // Only return Some when the bridge socket is actually reachable; if the
    // socket vanished, return None so caller falls back locally.
    match client.mavi_ssh_run_remote(host, remote_script, deadline, max_bytes) {
        Ok(res) => Some(Ok(res)),
        Err(err) if err.starts_with("bridge socket unavailable") => None,
        Err(err) => Some(Err(err)),
    }
}
