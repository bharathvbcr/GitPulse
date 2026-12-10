//! Private local control socket (`wayloded/relay-control.sock`) between
//! Waylode Desktop and the standalone `wayloded --relay` sidecar.
//!
//! Security invariants:
//! - Socket is bound via `crate::local_socket::bind_private` (`0600` in a
//!   `0700` directory with symlink checks and `O_CLOEXEC`).
//! - Every accepted connection verifies `peer_uid == geteuid()` before reading.
//! - `PtyInputConsentToken` leases live strictly in daemon memory and are never
//!   written to disk.

use crate::remote::pty_gate::PtyInputConsentToken;
use crate::remote::ptyd_handoff::{TakeoverAck, TakeoverPtydRequest};
use crate::remote::revocations::{DeviceCertificate, SignedRevocationList};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Maximum request/response line size (256 KiB).
#[cfg(unix)]
const MAX_CONTROL_LINE_BYTES: usize = 256 * 1024;

/// Returns `config_dir/wayloded/relay-control.sock`
/// ([`super::RELAY_CONTROL_SOCKET_FILE`]).
pub fn control_socket_path(config_dir: &Path) -> PathBuf {
    super::relay_control_socket_path(config_dir)
}

/// Request sent from Waylode Desktop to `wayloded --relay` over the private
/// local control socket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum RelayControlRequest {
    Status,
    GrantPtyConsent {
        session_id: String,
        mobile_device_id: String,
        ttl_secs: i64,
    },
    RevokePtyConsent {
        token_id: String,
    },
    ListPtyConsents,
    ApplyRevocationList {
        list: SignedRevocationList,
    },
    RegisterPairedCert {
        cert: DeviceCertificate,
    },
    TakeoverPtyd {
        req: TakeoverPtydRequest,
    },
    Shutdown,
}

/// Response returned by `wayloded --relay` over the private local control socket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RelayControlResponse {
    Status {
        host_device_id: String,
        host_epoch: u64,
        revocation_version: u64,
        connected_devices: Vec<String>,
        active_consents: Vec<PtyInputConsentToken>,
        owns_control_plane: bool,
    },
    PtyConsentGranted {
        token: PtyInputConsentToken,
    },
    PtyConsentRevoked {
        revoked: bool,
    },
    PtyConsents {
        consents: Vec<PtyInputConsentToken>,
    },
    RevocationApplied {
        version: u64,
        evicted_sessions: Vec<String>,
        revoked_consents: usize,
    },
    PairedCertRegistered {
        device_id: String,
    },
    TakeoverAck {
        ack: TakeoverAck,
    },
    ShuttingDown,
    Error {
        message: String,
    },
}

/// Sends a single request to the running `wayloded --relay` control socket.
#[cfg(unix)]
pub fn send_control_request(
    config_dir: &Path,
    req: &RelayControlRequest,
) -> Result<RelayControlResponse, String> {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let path = control_socket_path(config_dir);
    let mut stream = UnixStream::connect(&path)
        .map_err(|e| format!("connect relay control socket {}: {e}", path.display()))?;
    let timeout = Duration::from_secs(3);
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let mut line = serde_json::to_string(req).map_err(|e| format!("encode request: {e}"))?;
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .and_then(|()| stream.flush())
        .map_err(|e| format!("write relay control request: {e}"))?;

    let mut reader = BufReader::new(stream.take(MAX_CONTROL_LINE_BYTES as u64));
    let mut resp_line = String::new();
    let n = reader
        .read_line(&mut resp_line)
        .map_err(|e| format!("read relay control response: {e}"))?;
    if n == 0 {
        return Err("relay control socket closed without response".into());
    }
    serde_json::from_str(resp_line.trim()).map_err(|e| format!("parse relay control response: {e}"))
}

#[cfg(not(unix))]
pub fn send_control_request(
    _config_dir: &Path,
    _req: &RelayControlRequest,
) -> Result<RelayControlResponse, String> {
    Err("relay control socket is only available on Unix platforms".into())
}

/// Handle to a running background Unix control socket listener.
/// Dropping removes the socket file and signals the accept thread to stop.
#[cfg(unix)]
pub struct RelayControlServer {
    socket_path: PathBuf,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
impl RelayControlServer {
    pub fn bind_and_start<F>(config_dir: &Path, handler: F) -> Result<Self, String>
    where
        F: Fn(RelayControlRequest) -> RelayControlResponse + Send + Sync + 'static,
    {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        use std::time::Duration;

        let socket_path = control_socket_path(config_dir);
        let listener = crate::local_socket::bind_private(&socket_path, "relay control socket")?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("set nonblocking on relay control socket: {e}"))?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let handler = Arc::new(handler);

        // SAFETY: `geteuid` has no preconditions and cannot fail.
        let expected_uid = unsafe { libc::geteuid() };

        let handle = std::thread::Builder::new()
            .name("wayloded-relay-ctl".into())
            .spawn(move || {
                while !stop_thread.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let peer = crate::local_socket::peer_uid(&stream);
                            if peer != Some(expected_uid) {
                                log::warn!(
                                    target: "wayloded",
                                    "refused relay control socket connection from uid {peer:?}"
                                );
                                continue;
                            }
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

                            let mut line = String::new();
                            let read_ok = {
                                let mut reader = BufReader::new(
                                    (&stream).take(MAX_CONTROL_LINE_BYTES as u64),
                                );
                                reader.read_line(&mut line)
                            };
                            let resp = match read_ok {
                                Ok(0) => continue,
                                Ok(_) => match serde_json::from_str::<RelayControlRequest>(
                                    line.trim(),
                                ) {
                                    Ok(req) => handler(req),
                                    Err(e) => {
                                        // Legacy framing: a bare `TakeoverPtydRequest`
                                        // line is answered with a bare `TakeoverAck`.
                                        if let Ok(req) =
                                            serde_json::from_str::<TakeoverPtydRequest>(line.trim())
                                        {
                                            if let RelayControlResponse::TakeoverAck { ack } =
                                                handler(RelayControlRequest::TakeoverPtyd { req })
                                            {
                                                if let Ok(mut out) = serde_json::to_string(&ack) {
                                                    out.push('\n');
                                                    let _ = stream.write_all(out.as_bytes());
                                                    let _ = stream.flush();
                                                }
                                                continue;
                                            }
                                        }
                                        RelayControlResponse::Error {
                                            message: format!("invalid control request: {e}"),
                                        }
                                    }
                                },
                                Err(e) => RelayControlResponse::Error {
                                    message: format!("read control request: {e}"),
                                },
                            };
                            if let Ok(mut out) = serde_json::to_string(&resp) {
                                out.push('\n');
                                let _ = stream.write_all(out.as_bytes());
                                let _ = stream.flush();
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(25));
                        }
                        Err(e) => {
                            log::warn!(target: "wayloded", "relay control socket accept error: {e}");
                            std::thread::sleep(Duration::from_millis(100));
                        }
                    }
                }
            })
            .map_err(|e| format!("spawn relay control socket thread: {e}"))?;

        Ok(Self {
            socket_path,
            stop,
            handle: Some(handle),
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }
}

#[cfg(unix)]
impl Drop for RelayControlServer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}
