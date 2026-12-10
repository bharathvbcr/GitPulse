//! Private `0700` local Unix socket IPC server for `wayloded`.
//!
//! Security invariants:
//! - Bound strictly via [`crate::local_socket::bind_private`], which enforces
//!   `0700` parent directory (no symlinks), `0600` socket permissions, and
//!   `sun_path` length validation.
//! - Every accepted connection verifies `peer_uid == Some(geteuid())` before
//!   reading a single byte. Any mismatched or uncheckable peer is dropped
//!   immediately.

use super::protocol::{BridgeRequest, BridgeResponse, MAX_BRIDGE_FRAME_BYTES};
use super::state::BridgeState;
use crate::local_socket;
use std::path::Path;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;

/// Verifies that a connected peer UID matches `expected_uid`.
///
/// Extracted as a pure helper so tests can assert fail-closed behavior for
/// both mismatched UIDs and missing (`None`) credentials.
pub fn verify_peer_uid(actual: Option<u32>, expected_uid: u32) -> Result<(), String> {
    match actual {
        Some(uid) if uid == expected_uid => Ok(()),
        Some(uid) => Err(format!(
            "refused bridge connection from peer uid {uid} (expected {expected_uid})"
        )),
        None => Err("refused bridge connection: peer uid could not be established".into()),
    }
}

fn current_euid() -> u32 {
    // SAFETY: `geteuid` has no preconditions and never fails.
    unsafe { libc::geteuid() }
}

/// Checks a newly accepted Tokio [`UnixStream`]'s peer UID via `local_socket::peer_uid`
/// (using `SO_PEERCRED` on Linux / `getpeereid` on macOS/BSD).
fn check_stream_peer_uid(stream: &UnixStream, expected_uid: u32) -> Result<(), String> {
    use std::os::unix::io::AsRawFd;
    let fd = stream.as_raw_fd();
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    let actual = {
        let mut uid: libc::uid_t = 0;
        let mut gid: libc::gid_t = 0;
        // SAFETY: `fd` is owned by `stream` for the call's duration.
        let ok = unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } == 0;
        ok.then_some(uid)
    };
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let actual = {
        let mut cred = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: `fd` is owned by `stream` for the call's duration.
        let ok = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                std::ptr::addr_of_mut!(cred).cast(),
                &mut len,
            )
        } == 0;
        (ok && len as usize == std::mem::size_of::<libc::ucred>()).then_some(cred.uid)
    };
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "linux",
        target_os = "android"
    )))]
    let actual: Option<u32> = {
        let _ = fd;
        None
    };

    verify_peer_uid(actual, expected_uid)
}

/// Binds the private `0700`/`0600` bridge socket at `socket_path` and serves
/// requests until `shutdown_rx` becomes `true` or a client sends `Shutdown`.
pub async fn serve_bridge_socket(
    socket_path: &Path,
    state: Arc<BridgeState>,
    shutdown_tx: watch::Sender<bool>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<(), String> {
    let std_listener = local_socket::bind_private(socket_path, "wayloded bridge socket")?;
    let listener = UnixListener::from_std(std_listener)
        .map_err(|e| format!("failed to wrap bridge socket in Tokio listener: {e}"))?;
    let expected_uid = current_euid();

    let result = loop {
        tokio::select! {
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _addr)) => {
                        if let Err(reason) = check_stream_peer_uid(&stream, expected_uid) {
                            log::warn!(target: "wayloded", "{reason}");
                            drop(stream);
                            continue;
                        }
                        let st = Arc::clone(&state);
                        let tx = shutdown_tx.clone();
                        tokio::spawn(async move {
                            handle_connection(stream, st, tx).await;
                        });
                    }
                    Err(err) => {
                        log::warn!(target: "wayloded", "bridge socket accept error: {err}");
                    }
                }
            }
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break Ok(());
                }
            }
        }
    };

    let _ = std::fs::remove_file(socket_path);
    result
}

async fn handle_connection(
    stream: UnixStream,
    state: Arc<BridgeState>,
    shutdown_tx: watch::Sender<bool>,
) {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut line_buf = Vec::new();

    loop {
        line_buf.clear();
        let bytes_read =
            match read_bounded_line(&mut reader, &mut line_buf, MAX_BRIDGE_FRAME_BYTES).await {
                Ok(0) => break,
                Ok(n) => n,
                Err(FrameReadErr::TooLarge) => {
                    let err_resp = BridgeResponse::Error {
                        code: "frame_too_large".into(),
                        message: format!("bridge frame exceeds {MAX_BRIDGE_FRAME_BYTES} bytes"),
                    };
                    let _ = write_response(&mut write_half, &err_resp).await;
                    break;
                }
                Err(FrameReadErr::Io) => break,
            };
        if bytes_read == 0 {
            break;
        }
        let Ok(text) = std::str::from_utf8(&line_buf) else {
            let err_resp = BridgeResponse::Error {
                code: "invalid_utf8".into(),
                message: "bridge frame is not valid UTF-8".into(),
            };
            let _ = write_response(&mut write_half, &err_resp).await;
            continue;
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: BridgeRequest = match serde_json::from_str(trimmed) {
            Ok(req) => req,
            Err(err) => {
                let err_resp = BridgeResponse::Error {
                    code: "parse_error".into(),
                    message: format!("malformed bridge request: {err}"),
                };
                if write_response(&mut write_half, &err_resp).await.is_err() {
                    break;
                }
                continue;
            }
        };

        let st = Arc::clone(&state);
        let outcome = tokio::task::spawn_blocking(move || st.handle_request(req)).await;
        let (response, should_shutdown) = match outcome {
            Ok(pair) => pair,
            Err(err) => (
                BridgeResponse::Error {
                    code: "internal_error".into(),
                    message: format!("bridge worker panicked: {err}"),
                },
                false,
            ),
        };

        if write_response(&mut write_half, &response).await.is_err() {
            break;
        }
        if should_shutdown {
            let _ = shutdown_tx.send(true);
            break;
        }
    }
}

enum FrameReadErr {
    TooLarge,
    Io,
}

async fn read_bounded_line<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
    out: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<usize, FrameReadErr> {
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf().await.map_err(|_| FrameReadErr::Io)?;
        if available.is_empty() {
            return Ok(total);
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if total + take > max_bytes {
                reader.consume(take);
                return Err(FrameReadErr::TooLarge);
            }
            out.extend_from_slice(&available[..take]);
            reader.consume(take);
            total += take;
            return Ok(total);
        }
        let len = available.len();
        if total + len > max_bytes {
            reader.consume(len);
            return Err(FrameReadErr::TooLarge);
        }
        out.extend_from_slice(available);
        reader.consume(len);
        total += len;
    }
}

async fn write_response<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    resp: &BridgeResponse,
) -> Result<(), std::io::Error> {
    let mut encoded = serde_json::to_vec(resp).map_err(std::io::Error::other)?;
    encoded.push(b'\n');
    writer.write_all(&encoded).await?;
    writer.flush().await
}
