//! Minimal in-sandbox loopback TCP -> Unix domain socket bridge for Linux
//! network-namespace (`--unshare-net` / `--network=none`) isolation.
//!
//! Inside an empty Linux network namespace, standard `HTTP_PROXY` / `HTTPS_PROXY`
//! clients (curl, Node/Bun fetch, Python requests, Go net/http) cannot dial
//! external IPs or host loopback ports, and many do not speak `AF_UNIX` proxy
//! URLs natively. This bridge binds `127.0.0.1:0` inside the sandbox's private
//! `lo` interface and bidirectionally forwards each accepted TCP connection to
//! the single host-mounted session Unix socket (`/run/waylode-egress/proxy.sock`).
//!
//! Requires zero root privileges, zero `CAP_NET_ADMIN`, and zero host firewall
//! mutations.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

/// Fixed in-sandbox mount point for the per-session host egress Unix socket.
pub const SANDBOX_EGRESS_SOCKET_PATH: &str = "/run/waylode-egress/proxy.sock";

/// Environment variable pointing sandboxed clients (e.g. Manvi `fetch.NewWithBroker`)
/// directly at the mounted host egress Unix socket.
pub const EGRESS_SOCKET_ENV_VAR: &str = "WAYLODE_EGRESS_SOCKET";

/// Handle for a running loopback TCP -> Unix domain socket bridge.
pub struct LoopbackUnixBridgeHandle {
    pub addr: SocketAddr,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl LoopbackUnixBridgeHandle {
    pub fn proxy_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for LoopbackUnixBridgeHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

/// Starts a minimal loopback TCP -> Unix domain socket forwarder on `127.0.0.1:0`.
///
/// Every accepted TCP stream on `127.0.0.1:<port>` is forwarded byte-for-byte
/// over `unix_socket_path` to the host `egress_proxy`.
#[cfg(unix)]
pub async fn start_loopback_to_unix_bridge(
    unix_socket_path: PathBuf,
) -> Result<(LoopbackUnixBridgeHandle, tokio::task::JoinHandle<()>), String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("netns bridge failed to bind 127.0.0.1:0: {e}"))?;
    let addr = listener
        .local_addr()
        .map_err(|e| format!("netns bridge failed to read local_addr: {e}"))?;
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

    let task = tokio::spawn(async move {
        let mut conns = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                Some(_) = conns.join_next(), if !conns.is_empty() => {}
                accepted = listener.accept() => {
                    let Ok((mut tcp, _peer)) = accepted else { break };
                    let sock_path = unix_socket_path.clone();
                    conns.spawn(async move {
                        let Ok(mut unix) = tokio::net::UnixStream::connect(&sock_path).await else {
                            let _ = tcp.shutdown().await;
                            return;
                        };
                        let _ = tokio::io::copy_bidirectional(&mut tcp, &mut unix).await;
                    });
                }
            }
        }
    });

    Ok((
        LoopbackUnixBridgeHandle {
            addr,
            shutdown_tx: Some(shutdown_tx),
        },
        task,
    ))
}

/// Synchronous entry point for in-sandbox bridge execution (`waylode-hook --netns-bridge <sock> -- <cmd> [args...]`).
///
/// Starts a `127.0.0.1:0` -> `unix_socket_path` forwarder on a background thread,
/// exports `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY` (and lowercase variants) pointing
/// at `http://127.0.0.1:<port>` (preserving any `WAYLODE_EGRESS_PROXY_AUTH` token),
/// spawns `program` with `args`, and returns the child's exit code.
#[cfg(unix)]
pub fn run_bridge_and_exec(
    unix_socket_path: &Path,
    program: &str,
    args: &[String],
) -> Result<i32, String> {
    use std::net::TcpListener as StdTcpListener;
    use std::os::unix::net::UnixStream as StdUnixStream;

    let listener = StdTcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("netns bridge failed to bind 127.0.0.1:0: {e}"))?;
    let addr = listener
        .local_addr()
        .map_err(|e| format!("netns bridge failed to query local_addr: {e}"))?;
    let sock_path = unix_socket_path.to_path_buf();

    std::thread::Builder::new()
        .name("waylode-netns-bridge".to_owned())
        .spawn(move || {
            for incoming in listener.incoming() {
                let Ok(tcp) = incoming else { break };
                let target = sock_path.clone();
                let _ = std::thread::Builder::new()
                    .name("waylode-netns-conn".to_owned())
                    .spawn(move || {
                        let Ok(unix) = StdUnixStream::connect(&target) else {
                            return;
                        };
                        let Ok(mut tcp_read) = tcp.try_clone() else {
                            return;
                        };
                        let mut tcp_write = tcp;
                        let Ok(mut unix_read) = unix.try_clone() else {
                            return;
                        };
                        let mut unix_write = unix;
                        let t1 = std::thread::spawn(move || {
                            let _ = std::io::copy(&mut tcp_read, &mut unix_write);
                            let _ = unix_write.shutdown(std::net::Shutdown::Write);
                        });
                        let _ = std::io::copy(&mut unix_read, &mut tcp_write);
                        let _ = tcp_write.shutdown(std::net::Shutdown::Write);
                        let _ = t1.join();
                    });
            }
        })
        .map_err(|e| format!("netns bridge failed to spawn accept thread: {e}"))?;

    let proxy_url = format!("http://{addr}");
    let mut cmd = std::process::Command::new(program);
    cmd.args(args);
    for key in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ] {
        cmd.env(key, &proxy_url);
    }
    cmd.env(
        EGRESS_SOCKET_ENV_VAR,
        unix_socket_path.to_string_lossy().as_ref(),
    );

    let status = cmd
        .status()
        .map_err(|e| format!("netns bridge failed to spawn '{program}': {e}"))?;
    Ok(status.code().unwrap_or(1))
}

/// Checks `std::env::args()` for `--netns-bridge <socket_path> -- <program> [args...]`.
/// Returns `Some(exit_code)` when invoked in bridge mode, or `None` for normal hook calls.
#[cfg(unix)]
pub fn maybe_run_from_argv() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) != Some("--netns-bridge") {
        return None;
    }
    let Some(sock) = args.get(2) else {
        eprintln!("waylode-hook --netns-bridge: missing socket path");
        return Some(2);
    };
    if args.get(3).map(String::as_str) != Some("--") {
        eprintln!("waylode-hook --netns-bridge: expected '--' before child command");
        return Some(2);
    }
    let Some(program) = args.get(4) else {
        eprintln!("waylode-hook --netns-bridge: missing child command");
        return Some(2);
    };
    let child_args = &args[5..];
    match run_bridge_and_exec(Path::new(sock), program, child_args) {
        Ok(code) => Some(code),
        Err(err) => {
            eprintln!("waylode-hook --netns-bridge: {err}");
            Some(1)
        }
    }
}

/// Ensures unused imports do not warn on non-unix targets.
#[allow(dead_code)]
async fn _keep_io_traits_used<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    mut s: S,
) -> std::io::Result<()> {
    let mut b = [0u8; 0];
    let _ = s.read(&mut b).await?;
    s.write_all(&b).await
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpStream, UnixListener};

    #[tokio::test]
    async fn loopback_bridge_forwards_bidirectionally_over_unix_socket() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("proxy.sock");
        let unix_listener = UnixListener::bind(&sock_path).unwrap();

        let server = tokio::spawn(async move {
            let (mut stream, _) = unix_listener.accept().await.unwrap();
            let mut buf = [0u8; 64];
            let n = stream.read(&mut buf).await.unwrap();
            stream.write_all(&buf[..n]).await.unwrap();
        });

        let (handle, _task) = start_loopback_to_unix_bridge(sock_path).await.unwrap();
        let mut client = TcpStream::connect(handle.addr).await.unwrap();
        client
            .write_all(b"GET /ping HTTP/1.1\r\n\r\n")
            .await
            .unwrap();
        let mut resp = vec![0u8; 64];
        let n = client.read(&mut resp).await.unwrap();
        assert_eq!(&resp[..n], b"GET /ping HTTP/1.1\r\n\r\n");

        handle.shutdown();
        server.await.unwrap();
    }
}
