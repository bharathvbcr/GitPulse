//! Client transport for reaching (and auto-spawning) the checkpoint daemon.
//!
//! Every caller — hooks (`hooks/turn_checkpoint.rs`), MCP tools
//! (`waylode_checkpoint_record`), and local Mavi sessions (`mavi/session.rs`) —
//! routes through [`record_turn_checkpoint`] or [`record_turn_checkpoint_default`].
//!
//! Cold daemon launches and protocol upgrades are strictly bounded inside the
//! caller's `deadline` (1000 ms for hooks) so no agent prompt is ever blocked.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use super::protocol::{Envelope, Hello, Reply, Request, TurnCheckpointRequest, PROTOCOL};
use super::transport;

const RETRY_SLEEP: Duration = Duration::from_millis(15);

fn next_request_id(prefix: &str) -> String {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{}-{n}", std::process::id())
}

/// Sends one turn checkpoint request to the daemon owning the default Waylode
/// config directory, auto-spawning it if needed.
pub fn record_turn_checkpoint_default(
    request: &TurnCheckpointRequest,
    deadline: Duration,
) -> Result<serde_json::Value, String> {
    let dir = crate::tool_config::default_config_dir()
        .ok_or_else(|| "Waylode config directory is unavailable".to_string())?;
    record_turn_checkpoint(&dir, request, deadline)
}

/// Sends one turn checkpoint request to the daemon owning `dir`, auto-spawning
/// `waylode-hook daemon --dir <dir>` if not running and upgrading cleanly if an
/// older protocol daemon answers.
pub fn record_turn_checkpoint(
    dir: &Path,
    request: &TurnCheckpointRequest,
    deadline: Duration,
) -> Result<serde_json::Value, String> {
    record_turn_checkpoint_with_spawner(dir, request, deadline, spawn_daemon)
}

/// Injectable variant of [`record_turn_checkpoint`] for tests that supply a
/// custom daemon spawner (e.g. an in-process daemon or test binary).
pub fn record_turn_checkpoint_with_spawner<F>(
    dir: &Path,
    request: &TurnCheckpointRequest,
    deadline: Duration,
    mut spawner: F,
) -> Result<serde_json::Value, String>
where
    F: FnMut(&Path) -> Result<(), String>,
{
    request.validate()?;
    let started = Instant::now();
    let mut spawned = false;
    let mut retired_old = false;

    loop {
        let remaining = deadline.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err("checkpoint daemon deadline exceeded".into());
        }

        match try_exchange(dir, request, remaining) {
            Ok(value) => return Ok(value),
            Err(ExchangeError::Answered(reason)) => return Err(reason),
            Err(ExchangeError::NewerProtocol { daemon_v }) => {
                return Err(format!(
                    "checkpoint daemon speaks newer protocol v{daemon_v} (client speaks v{PROTOCOL})"
                ));
            }
            Err(ExchangeError::OlderProtocol { daemon_v }) => {
                if retired_old {
                    return Err(format!(
                        "older checkpoint daemon (v{daemon_v}) did not retire in time"
                    ));
                }
                retired_old = true;
                let _ = send_retire(dir, daemon_v, remaining.min(Duration::from_millis(250)));
                std::thread::sleep(RETRY_SLEEP.min(remaining));
                if !spawned {
                    spawner(dir)?;
                    spawned = true;
                }
            }
            Err(ExchangeError::Unreachable(why)) => {
                if !spawned {
                    spawner(dir)?;
                    spawned = true;
                }
                let left = deadline.saturating_sub(started.elapsed());
                if left <= RETRY_SLEEP {
                    return Err(why);
                }
                std::thread::sleep(RETRY_SLEEP);
            }
        }
    }
}

/// Sends a `Ping` to a running daemon in `dir` without auto-spawning.
pub fn ping(dir: &Path, timeout: Duration) -> Result<Hello, String> {
    let mut stream = transport::platform::connect(dir, timeout)?;
    let hello = read_hello(&mut stream)?;
    let id = next_request_id("ping");
    let env = Envelope {
        v: hello.v,
        request: Request::Ping { id: id.clone() },
    };
    transport::write_frame(&mut stream, &env)?;
    let reply = read_reply(&mut stream)?;
    if !reply.ok {
        return Err(reply.reason.unwrap_or_else(|| "ping refused".into()));
    }
    if reply.id.as_deref() != Some(id.as_str()) {
        return Err("ping reply id mismatch".into());
    }
    Ok(hello)
}

/// Asks a running daemon in `dir` to retire cleanly.
pub fn retire(dir: &Path, timeout: Duration) -> Result<(), String> {
    let mut stream = transport::platform::connect(dir, timeout)?;
    let hello = read_hello(&mut stream)?;
    let id = next_request_id("retire");
    let env = Envelope {
        v: hello.v,
        request: Request::Retire { id },
    };
    transport::write_frame(&mut stream, &env)?;
    let _ = read_reply(&mut stream);
    Ok(())
}

enum ExchangeError {
    Unreachable(String),
    OlderProtocol { daemon_v: u32 },
    NewerProtocol { daemon_v: u32 },
    Answered(String),
}

fn try_exchange(
    dir: &Path,
    request: &TurnCheckpointRequest,
    timeout: Duration,
) -> Result<serde_json::Value, ExchangeError> {
    let mut stream =
        transport::platform::connect(dir, timeout).map_err(ExchangeError::Unreachable)?;
    let hello = read_hello(&mut stream).map_err(ExchangeError::Unreachable)?;
    if hello.v < PROTOCOL {
        return Err(ExchangeError::OlderProtocol { daemon_v: hello.v });
    }
    if hello.v > PROTOCOL {
        return Err(ExchangeError::NewerProtocol { daemon_v: hello.v });
    }
    let id = next_request_id("turn");
    let env = Envelope {
        v: PROTOCOL,
        request: Request::RecordTurnCheckpoint {
            id: id.clone(),
            cwd: request.cwd.clone(),
            session_id: request.session_id.clone(),
            event: request.event.clone(),
            label: request.label.clone(),
        },
    };
    transport::write_frame(&mut stream, &env).map_err(ExchangeError::Unreachable)?;
    let reply = read_reply(&mut stream).map_err(ExchangeError::Answered)?;
    if !reply.ok {
        return Err(ExchangeError::Answered(
            reply
                .reason
                .unwrap_or_else(|| "checkpoint daemon refused request".into()),
        ));
    }
    if reply.id.as_deref() != Some(id.as_str()) {
        return Err(ExchangeError::Answered(
            "checkpoint daemon reply id mismatch".into(),
        ));
    }
    reply
        .result
        .ok_or_else(|| ExchangeError::Answered("checkpoint daemon returned no result".into()))
}

fn send_retire(dir: &Path, daemon_v: u32, timeout: Duration) -> Result<(), String> {
    let mut stream = transport::platform::connect(dir, timeout)?;
    let _ = read_hello(&mut stream)?;
    let env = Envelope {
        v: daemon_v,
        request: Request::Retire {
            id: next_request_id("upgrade"),
        },
    };
    transport::write_frame(&mut stream, &env)?;
    let _ = read_reply(&mut stream);
    Ok(())
}

fn read_hello(stream: &mut transport::platform::Stream) -> Result<Hello, String> {
    let line = transport::read_line_bounded(stream)?
        .ok_or_else(|| "checkpoint daemon closed before hello".to_string())?;
    serde_json::from_str(&line).map_err(|e| format!("invalid daemon hello: {e}"))
}

fn read_reply(stream: &mut transport::platform::Stream) -> Result<Reply, String> {
    let line = transport::read_line_bounded(stream)?
        .ok_or_else(|| "checkpoint daemon closed without answering".to_string())?;
    serde_json::from_str(&line).map_err(|e| format!("invalid daemon reply: {e}"))
}

/// Locates the `waylode-hook` executable to spawn `waylode-hook daemon`.
pub fn find_hook_binary() -> Result<PathBuf, String> {
    let exe_name = if cfg!(windows) {
        "waylode-hook.exe"
    } else {
        "waylode-hook"
    };
    let legacy_name = if cfg!(windows) {
        "gitpulse-hook.exe"
    } else {
        "gitpulse-hook"
    };

    if let Ok(exe) = std::env::current_exe() {
        if let Some(stem) = exe.file_stem().and_then(|s| s.to_str()) {
            if matches!(stem, "waylode-hook" | "gitpulse-hook") {
                return Ok(exe);
            }
        }
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(exe_name);
            if sibling.is_file() {
                return Ok(sibling);
            }
            let legacy = dir.join(legacy_name);
            if legacy.is_file() {
                return Ok(legacy);
            }
        }
    }

    if let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
    {
        let local_bin = home.join(".local").join("bin").join(exe_name);
        if local_bin.is_file() {
            return Ok(local_bin);
        }
    }

    // Fall back to PATH resolution.
    Ok(PathBuf::from(exe_name))
}

/// Spawns `waylode-hook daemon --dir <dir>` detached in its own session so it
/// outlives the calling hook or MCP process without holding stdio pipes open.
pub fn spawn_daemon(dir: &Path) -> Result<(), String> {
    let binary = find_hook_binary()?;
    spawn_daemon_binary(&binary, dir, None)
}

/// Spawns a specific `waylode-hook` binary in daemon mode.
pub fn spawn_daemon_binary(
    binary: &Path,
    dir: &Path,
    idle_exit: Option<Duration>,
) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let canon_dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let mut cmd = Command::new(binary);
    cmd.arg("daemon")
        .arg("--dir")
        .arg(&canon_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(idle) = idle_exit {
        cmd.arg("--idle-exit-ms").arg(idle.as_millis().to_string());
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: `setsid` is async-signal-safe and detaches the daemon into
        // its own session so killing the parent hook never kills the daemon.
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }

    crate::procguard::with_inheritance_lock(|| cmd.spawn())
        .map(|_child| ())
        .map_err(|e| format!("failed to spawn {}: {e}", binary.display()))
}
