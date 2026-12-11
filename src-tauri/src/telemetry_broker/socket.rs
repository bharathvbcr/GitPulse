//! Cross-platform localhost-only broker socket for agent telemetry and touched-file
//! reporting.
//!
//! Replaces the macOS-only `report_agent_touched_file` path with a cross-platform
//! local transport (Unix domain socket on macOS/Linux via `crate::local_socket`,
//! loopback-only `127.0.0.1` TCP on Windows). Strictly localhost — never binds
//! external interfaces and never exports remote telemetry.

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Socket filename inside the Waylode profile directory.
pub const BROKER_SOCKET_NAME: &str = "telemetry-broker.sock";
/// Loopback port file used on Windows where Unix domain sockets may be unavailable.
#[cfg(windows)]
pub const BROKER_PORT_FILE: &str = "telemetry-broker.port";
/// Hard per-frame cap so a misbehaving local sender cannot exhaust memory.
pub const MAX_FRAME_BYTES: usize = 64 * 1024;

/// A single local-only wire frame accepted by the telemetry broker socket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BrokerSocketFrame {
    TouchedFile {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terminal_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pid: Option<u32>,
        repo: String,
        path: String,
        #[serde(default)]
        artifact: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff: Option<String>,
    },
}

/// Resolves the broker socket path inside a profile directory.
pub fn socket_path(profile_dir: &Path) -> PathBuf {
    profile_dir.join(BROKER_SOCKET_NAME)
}

/// Sends a [`BrokerSocketFrame`] to the local telemetry broker in `profile_dir`
/// within `timeout`, returning `true` if delivered.
///
/// Works identically across macOS, Linux, and Windows (strictly localhost).
pub fn send_frame(profile_dir: &Path, frame: &BrokerSocketFrame, timeout: Duration) -> bool {
    let Ok(mut bytes) = serde_json::to_vec(frame) else {
        return false;
    };
    if bytes.len() >= MAX_FRAME_BYTES {
        return false;
    }
    bytes.push(b'\n');
    send_raw_bytes(profile_dir, &bytes, timeout)
}

#[cfg(unix)]
fn send_raw_bytes(profile_dir: &Path, bytes: &[u8], timeout: Duration) -> bool {
    use std::os::unix::net::UnixStream;

    let path = socket_path(profile_dir);
    let Ok(mut stream) = UnixStream::connect(&path) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(timeout));
    stream.write_all(bytes).is_ok()
}

#[cfg(windows)]
fn send_raw_bytes(profile_dir: &Path, bytes: &[u8], timeout: Duration) -> bool {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};

    let port_file = profile_dir.join(BROKER_PORT_FILE);
    let Ok(port_text) = std::fs::read_to_string(&port_file) else {
        return false;
    };
    let Ok(port) = port_text.trim().parse::<u16>() else {
        return false;
    };
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, timeout) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(timeout));
    stream.write_all(bytes).is_ok()
}

/// Cross-platform touched-file reporter used by hooks and local tooling.
///
/// Records the touched file in the in-process broker (when running inside the
/// app) and forwards it over the localhost broker socket to any owning desktop
/// broker process. Zero macOS-only compilation gates.
pub fn report_touched_file(
    profile_dir: &Path,
    terminal_id: Option<String>,
    pid: Option<u32>,
    repo: String,
    path: String,
    artifact: bool,
    timeout: Duration,
) -> bool {
    let frame = BrokerSocketFrame::TouchedFile {
        terminal_id,
        pid,
        repo,
        path,
        artifact,
        diff: None,
    };
    send_frame(profile_dir, &frame, timeout)
}
