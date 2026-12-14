//! Cross-platform local IPC client for `wayloded`'s control-plane daemon.
//!
//! Shared by `waylode` (Desktop GUI), `waylode-mcp`, and `waylode-hook` on
//! macOS, Linux, and Windows. Automatically starts `wayloded --control-plane`
//! on demand when absent (unless disabled via `WAYLODE_CONTROL_PLANE_NO_AUTOSPAWN`
//! or in unit tests).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::local_ipc::{self, LocalStream};

use super::protocol::{
    ControlPlaneRequest, ControlPlaneResponse, UiEvent, CONTROL_PLANE_DIR_ENV,
    CONTROL_PLANE_SOCKET_NAME, MAX_FRAME_BYTES, NO_AUTOSPAWN_ENV,
};

static REQ_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn next_request_id(prefix: &str) -> String {
    let seq = REQ_SEQ.fetch_add(1, Ordering::Relaxed);
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0));
    format!("{prefix}-{}-{ms}-{seq}", std::process::id())
}

/// Resolves the active control-plane config directory (`WAYLODE_CONTROL_PLANE_DIR`
/// override for tests, otherwise `tool_config::default_config_dir()`).
pub fn default_config_dir() -> Option<PathBuf> {
    if let Some(override_dir) = std::env::var_os(CONTROL_PLANE_DIR_ENV) {
        let p = PathBuf::from(override_dir);
        if !p.as_os_str().is_empty() {
            return Some(p);
        }
    }
    crate::tool_config::default_config_dir()
}

pub fn control_socket_path(config_dir: &Path) -> PathBuf {
    config_dir.join(CONTROL_PLANE_SOCKET_NAME)
}

fn autospawn_allowed() -> bool {
    if std::env::var_os(NO_AUTOSPAWN_ENV).is_some_and(|v| !v.is_empty() && v != "0") {
        return false;
    }
    // Never silently spawn a real background daemon into $HOME during unit tests.
    !cfg!(test)
}

fn locate_wayloded_binary() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let bin_name = if cfg!(windows) {
        "wayloded.exe"
    } else {
        "wayloded"
    };
    let sibling = dir.join(bin_name);
    if sibling.is_file() {
        return Some(sibling);
    }
    // Cargo test binaries live under target/<profile>/deps/.
    if let Some(parent) = dir.parent() {
        let candidate = parent.join(bin_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Spawns `wayloded --control-plane --config-dir <config_dir>` detached in its
/// own session so it outlives short-lived CLI/hook callers and Desktop closes.
pub fn spawn_daemon(config_dir: &Path) -> Result<(), String> {
    let bin = locate_wayloded_binary()
        .ok_or_else(|| "could not locate wayloded binary beside current executable".to_string())?;
    let mut cmd = std::process::Command::new(&bin);
    cmd.arg("--control-plane")
        .arg("--config-dir")
        .arg(config_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: `setsid` is async-signal-safe and detaches the daemon into
        // its own session so terminal signals / parent exit do not kill it.
        unsafe {
            cmd.pre_exec(|| {
                let _ = libc::setsid();
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS | CREATE_NO_WINDOW);
    }

    use crate::procguard::LockedSpawn;
    cmd.spawn_locked()
        .map(|_| ())
        .map_err(|e| format!("failed to spawn {}: {e}", bin.display()))
}

/// Ensures `wayloded --control-plane` is reachable at `config_dir`, auto-starting
/// it on demand when absent (if `allow_autospawn` is true).
pub fn ensure_running(
    config_dir: &Path,
    timeout: Duration,
    allow_autospawn: bool,
) -> Result<LocalStream, String> {
    let sock = control_socket_path(config_dir);
    if let Ok(stream) = local_ipc::connect(&sock, timeout) {
        return Ok(stream);
    }
    if !allow_autospawn {
        return Err("wayloded control-plane is not running".into());
    }
    spawn_daemon(config_dir)?;
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(stream) = local_ipc::connect(&sock, Duration::from_millis(250)) {
            return Ok(stream);
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "wayloded control-plane did not become ready at {} within {:?}",
                sock.display(),
                timeout
            ));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Sends a single request to `wayloded` at `config_dir` and returns the
/// `result` payload on success.
pub fn send_request_at(
    config_dir: &Path,
    request: &ControlPlaneRequest,
    timeout: Duration,
    allow_autospawn: bool,
) -> Result<Value, String> {
    let mut stream = ensure_running(
        config_dir,
        timeout.min(Duration::from_secs(2)),
        allow_autospawn,
    )?;
    let encoded = serde_json::to_value(request).map_err(|e| format!("encode request: {e}"))?;
    local_ipc::write_json_line(&mut stream, &encoded)?;
    let raw = local_ipc::read_json_line(&mut stream, MAX_FRAME_BYTES, timeout)?;
    let resp: ControlPlaneResponse =
        serde_json::from_slice(&raw).map_err(|e| format!("malformed control-plane reply: {e}"))?;
    if resp.ok {
        Ok(resp.result.unwrap_or(Value::Null))
    } else {
        Err(resp
            .error
            .unwrap_or_else(|| "control-plane request refused".into()))
    }
}

/// Sends a request to the default control-plane directory, auto-spawning
/// `wayloded` on demand when permitted.
pub fn send_request(request: &ControlPlaneRequest, timeout: Duration) -> Result<Value, String> {
    let dir = default_config_dir()
        .ok_or_else(|| "Waylode's profile directory is unknown (no HOME)".to_string())?;
    send_request_at(&dir, request, timeout, autospawn_allowed())
}

/// Attempts to reach a running `wayloded` (or auto-spawn one) and send
/// `AgentDeliver`. Returns `None` if `wayloded` is unreachable (offline).
#[allow(clippy::too_many_arguments)]
pub fn agent_deliver(
    repo_root: &str,
    peer_id: &str,
    msg_id: &str,
    spawn: Option<String>,
    provider: Option<String>,
    branch: Option<String>,
    prompt: Option<String>,
    task_id: Option<String>,
) -> Option<Result<Value, String>> {
    let dir = default_config_dir()?;
    let mut stream =
        ensure_running(&dir, Duration::from_millis(1_500), autospawn_allowed()).ok()?;
    let req = ControlPlaneRequest::AgentDeliver {
        id: next_request_id("agtdlv"),
        repo: repo_root.to_string(),
        peer_id: peer_id.to_string(),
        msg_id: msg_id.to_string(),
        spawn,
        provider,
        branch,
        prompt,
        task_id,
    };
    let encoded = match serde_json::to_value(&req) {
        Ok(v) => v,
        Err(e) => return Some(Err(format!("encode request: {e}"))),
    };
    if let Err(e) = local_ipc::write_json_line(&mut stream, &encoded) {
        return Some(Err(e));
    }
    let raw =
        match local_ipc::read_json_line(&mut stream, MAX_FRAME_BYTES, Duration::from_millis(3_200))
        {
            Ok(b) => b,
            Err(e) => return Some(Err(e)),
        };
    let resp: ControlPlaneResponse = match serde_json::from_slice(&raw) {
        Ok(r) => r,
        Err(e) => return Some(Err(format!("malformed control-plane reply: {e}"))),
    };
    if resp.ok {
        Some(Ok(resp.result.unwrap_or(Value::Null)))
    } else {
        Some(Err(resp
            .error
            .unwrap_or_else(|| "control-plane request refused".into())))
    }
}

/// Sends a `TerminalOrchestrate` request to `wayloded`.
pub fn terminal_orchestrate(
    prefix: &str,
    call: crate::terminal::orchestrate::OrchestrateCall,
) -> Result<Value, String> {
    let req = ControlPlaneRequest::TerminalOrchestrate {
        id: next_request_id(prefix),
        call,
    };
    // Orchestrate `Wait` calls can legitimately block up to 60s.
    send_request(&req, Duration::from_secs(65))
}

/// Handle for a background Desktop UI client attached to `wayloded`.
pub struct UiClientHandle {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl UiClientHandle {
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for UiClientHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Attaches Waylode Desktop as a live UI event sink on `wayloded` at
/// `config_dir`, auto-starting `wayloded` if absent (when `allow_autospawn` is
/// true) and invoking `on_event` for each pushed [`UiEvent`].
pub fn attach_ui_client<F>(
    config_dir: PathBuf,
    allow_autospawn: bool,
    on_event: F,
) -> Result<UiClientHandle, String>
where
    F: Fn(UiEvent) + Send + 'static,
{
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();
    let handle = crate::supervisor::spawn_once(
        "waylode-ui-control-plane-client",
        "Desktop UI control-plane subscriber",
        move || {
            while !stop_bg.load(Ordering::SeqCst) {
                match ensure_running(&config_dir, Duration::from_secs(2), allow_autospawn) {
                    Ok(mut stream) => {
                        let req = ControlPlaneRequest::AttachUiClient {
                            pid: std::process::id(),
                            version: env!("CARGO_PKG_VERSION").to_string(),
                        };
                        let Ok(encoded) = serde_json::to_value(&req) else {
                            break;
                        };
                        if local_ipc::write_json_line(&mut stream, &encoded).is_err() {
                            std::thread::sleep(Duration::from_millis(500));
                            continue;
                        }
                        // Read initial ack.
                        let Ok(ack_raw) = local_ipc::read_json_line(
                            &mut stream,
                            MAX_FRAME_BYTES,
                            Duration::from_secs(2),
                        ) else {
                            std::thread::sleep(Duration::from_millis(500));
                            continue;
                        };
                        let Ok(ack) = serde_json::from_slice::<ControlPlaneResponse>(&ack_raw)
                        else {
                            std::thread::sleep(Duration::from_millis(500));
                            continue;
                        };
                        if !ack.ok {
                            std::thread::sleep(Duration::from_millis(500));
                            continue;
                        }
                        // Stream UiEvents until EOF or stop.
                        while !stop_bg.load(Ordering::SeqCst) {
                            match local_ipc::read_json_line(
                                &mut stream,
                                MAX_FRAME_BYTES,
                                Duration::from_secs(1),
                            ) {
                                Ok(bytes) if bytes.is_empty() => break,
                                Ok(bytes) => {
                                    if let Ok(event) = serde_json::from_slice::<UiEvent>(&bytes) {
                                        on_event(event);
                                    }
                                }
                                Err(err)
                                    if err.contains("TimedOut")
                                        || err.contains("WouldBlock")
                                        || err.contains("timed out") =>
                                {
                                    continue;
                                }
                                Err(_) => break,
                            }
                        }
                    }
                    Err(_) => {
                        if !allow_autospawn {
                            std::thread::sleep(Duration::from_millis(250));
                        } else {
                            std::thread::sleep(Duration::from_secs(1));
                        }
                    }
                }
            }
        },
    )
    .map_err(|e| format!("could not spawn UI control-plane client: {e}"))?;

    Ok(UiClientHandle {
        stop,
        handle: Some(handle),
    })
}
