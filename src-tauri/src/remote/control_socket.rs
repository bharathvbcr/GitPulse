//! Private `0600` local Unix control socket for `wayloded --relay`.
//!
//! Allows `wayloded relay grant-pty`, `wayloded relay revoke`, `wayloded relay pair`,
//! and Waylode Desktop status queries to communicate with the running relay daemon:
//! - In-memory `PtyInputConsentToken` leases are granted strictly over this socket
//!   and are NEVER written to disk.
//! - Live device revocations immediately evict active Noise sessions and push
//!   `RevocationListUpdate` frames over the active relay WS.
//! - Socket is bound via [`crate::local_socket::bind_private`] (`0700` dir, `0600`
//!   socket, symlink-refusing) and enforces same-UID peer credentials on every
//!   connection.

use crate::remote::config::KeychainStatus;
use crate::remote::pty_gate::PtyInputConsentToken;
use crate::remote::revocations::{DeviceCertificate, SignedRevocationList};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Socket filename inside `<config_dir>/wayloded/`.
pub const RELAY_CONTROL_SOCKET_FILE: &str = "relay-control.sock";
const MAX_CONTROL_MSG_BYTES: usize = 64 * 1024;
const CONTROL_IO_TIMEOUT: Duration = Duration::from_secs(3);

/// Returns `<config_dir>/wayloded/relay-control.sock`.
pub fn control_socket_path(config_dir: &Path) -> PathBuf {
    config_dir.join("wayloded").join(RELAY_CONTROL_SOCKET_FILE)
}

/// Live runtime status returned by the running `wayloded --relay` daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayDaemonLiveStatus {
    pub daemon_pid: u32,
    pub host_device_id: String,
    pub host_epoch: u64,
    pub relay_url: String,
    pub tier: String,
    pub tunnel_connected: bool,
    pub active_mobile_sessions: usize,
    pub paired_devices_count: usize,
    pub revocation_version: u64,
    pub revocation_stale: bool,
    pub active_pty_leases: usize,
    pub pty_input_entitled: bool,
    pub keychain_status: KeychainStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Request sent from CLI / Desktop to the running `wayloded --relay` daemon.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum RelayControlRequest {
    /// Query live daemon runtime status.
    Status,
    /// Grant an in-memory, time-boxed `PtyInputConsentToken` (max 15 minutes).
    GrantPty {
        session_id: String,
        mobile_device_id: String,
        ttl_secs: i64,
    },
    /// Push a newly signed `SignedRevocationList` to evict a revoked device immediately.
    RevokeDevice {
        device_id: String,
        list: SignedRevocationList,
    },
    /// Enroll a newly signed `DeviceCertificate` into the live `HostNoiseManager`.
    EnrollCert { cert: DeviceCertificate },
    /// Request graceful daemon shutdown.
    Shutdown,
}

/// Response returned by `wayloded --relay` over `relay-control.sock`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RelayControlResponse {
    Status(RelayDaemonLiveStatus),
    PtyGranted {
        token: PtyInputConsentToken,
    },
    DeviceRevoked {
        device_id: String,
        revocation_version: u64,
        evicted_sessions: usize,
    },
    CertEnrolled {
        device_id: String,
    },
    Ack,
    Error {
        message: String,
    },
}

/// Sends a single request over `<config_dir>/wayloded/relay-control.sock` and
/// reads the JSON response.
#[cfg(unix)]
pub fn send_control_request(
    config_dir: &Path,
    request: &RelayControlRequest,
) -> Result<RelayControlResponse, String> {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::os::unix::net::UnixStream;

    let sock_path = control_socket_path(config_dir);
    let mut stream = UnixStream::connect(&sock_path).map_err(|e| {
        format!(
            "wayloded --relay control socket unavailable at {}: {e}",
            sock_path.display()
        )
    })?;
    let _ = stream.set_read_timeout(Some(CONTROL_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(CONTROL_IO_TIMEOUT));

    let mut payload =
        serde_json::to_vec(request).map_err(|e| format!("serialize control request: {e}"))?;
    payload.push(b'\n');
    stream
        .write_all(&payload)
        .map_err(|e| format!("write control request: {e}"))?;
    let _ = stream.shutdown(std::net::Shutdown::Write);

    let mut limited = BufReader::new(stream.take((MAX_CONTROL_MSG_BYTES + 1) as u64));
    let mut line = String::new();
    limited
        .read_line(&mut line)
        .map_err(|e| format!("read control response: {e}"))?;
    if line.len() > MAX_CONTROL_MSG_BYTES {
        return Err("control socket response exceeded 64 KiB cap".into());
    }
    if line.trim().is_empty() {
        return Err("control socket closed without a response".into());
    }
    serde_json::from_str(line.trim()).map_err(|e| format!("parse control response: {e}"))
}

#[cfg(not(unix))]
pub fn send_control_request(
    _config_dir: &Path,
    _request: &RelayControlRequest,
) -> Result<RelayControlResponse, String> {
    Err("local relay control socket is only supported on Unix platforms".into())
}

/// Binds the private `0600` local control listener on Unix and runs an async
/// accept loop invoking `handler` for every same-UID peer request until
/// `shutdown` becomes `true`.
#[cfg(unix)]
pub async fn serve_control_socket<F>(
    config_dir: PathBuf,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
    handler: F,
) -> Result<(), String>
where
    F: Fn(RelayControlRequest) -> RelayControlResponse + Send + Sync + 'static,
{
    use std::sync::Arc;
    use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
    use tokio::net::UnixListener as TokioUnixListener;

    let sock_path = control_socket_path(&config_dir);
    let std_listener = crate::local_socket::bind_private(&sock_path, "relay control socket")?;
    let listener = TokioUnixListener::from_std(std_listener)
        .map_err(|e| format!("wrap relay control listener: {e}"))?;

    // SAFETY: `geteuid` is always safe and returns the current process effective UID.
    let expected_uid = unsafe { libc::geteuid() };
    let handler = Arc::new(handler);

    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                let (stream, _) = match accepted {
                    Ok(pair) => pair,
                    Err(e) => {
                        log::warn!(target: "wayloded", "relay control socket accept error: {e}");
                        continue;
                    }
                };
                // Enforce same-UID peer check via tokio peer_cred().
                let peer_ok = stream
                    .peer_cred()
                    .map(|cred| cred.uid() == expected_uid)
                    .unwrap_or(false);
                if !peer_ok {
                    log::warn!(target: "wayloded", "refused relay control socket connection from mismatched UID");
                    continue;
                }
                let h = Arc::clone(&handler);
                tokio::spawn(async move {
                    let (read_half, mut write_half) = stream.into_split();
                    let mut reader = BufReader::new(read_half.take((MAX_CONTROL_MSG_BYTES + 1) as u64));
                    let mut line = String::new();
                    let resp = match tokio::time::timeout(CONTROL_IO_TIMEOUT, reader.read_line(&mut line)).await {
                        Ok(Ok(0)) => return,
                        Ok(Ok(_)) if line.len() > MAX_CONTROL_MSG_BYTES => RelayControlResponse::Error {
                            message: "request exceeded 64 KiB cap".into(),
                        },
                        Ok(Ok(_)) => match serde_json::from_str::<RelayControlRequest>(line.trim()) {
                            Ok(req) => h(req),
                            Err(e) => RelayControlResponse::Error {
                                message: format!("invalid control request: {e}"),
                            },
                        },
                        Ok(Err(e)) => RelayControlResponse::Error {
                            message: format!("read error: {e}"),
                        },
                        Err(_) => RelayControlResponse::Error {
                            message: "control request timed out".into(),
                        },
                    };
                    if let Ok(mut bytes) = serde_json::to_vec(&resp) {
                        bytes.push(b'\n');
                        let _ = tokio::time::timeout(CONTROL_IO_TIMEOUT, write_half.write_all(&bytes)).await;
                        let _ = write_half.shutdown().await;
                    }
                });
            }
        }
    }

    let _ = std::fs::remove_file(&sock_path);
    Ok(())
}

#[cfg(not(unix))]
pub async fn serve_control_socket<F>(
    _config_dir: PathBuf,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
    _handler: F,
) -> Result<(), String>
where
    F: Fn(RelayControlRequest) -> RelayControlResponse + Send + Sync + 'static,
{
    while !*shutdown.borrow() {
        if shutdown.changed().await.is_err() {
            break;
        }
    }
    Ok(())
}
