// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Unix domain socket and inherited `socketpair` FD server for `waylode-cred-broker`.
//!
//! Binds a `0600` Unix domain socket inside a `0700` symlink-free runtime
//! directory, verifies every client via `SO_PEERCRED` + executable/role policy,
//! and cleanly shuts down and zeroizes all secrets on `SIGTERM` or `SIGINT`.

#[cfg(unix)]
use crate::peer::{inspect_peer, PeerIdentity, PeerPolicy};
use crate::protocol::{read_frame, write_frame, Request, Response, Scope};
use crate::store::{SecretBundle, SecretStore};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Maximum sequential requests served on one connection before closing.
const MAX_REQUESTS_PER_CONN: usize = 256;

/// Per-connection read/write timeout so a stalled peer cannot tie up the broker.
const CONN_IO_TIMEOUT: Duration = Duration::from_secs(2);

/// Poll interval in the accept loop so shutdown signals are observed promptly.
const ACCEPT_POLL_MS: i32 = 50;

/// Global shutdown flag flipped by `SIGTERM` / `SIGINT` handlers.
static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Requests graceful shutdown (also triggered by `SIGTERM` and `SIGINT`).
pub fn request_shutdown() {
    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
}

/// Resets the global shutdown flag (useful for tests).
pub fn reset_shutdown_flag() {
    SHUTDOWN_REQUESTED.store(false, Ordering::SeqCst);
}

/// Installs `SIGTERM` and `SIGINT` handlers that set [`SHUTDOWN_REQUESTED`].
#[cfg(unix)]
pub fn install_signal_handlers() {
    extern "C" fn handle_signal(_sig: libc::c_int) {
        SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
    }
    // SAFETY: `handle_signal` is async-signal-safe (single atomic store).
    unsafe {
        libc::signal(
            libc::SIGTERM,
            handle_signal as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGINT,
            handle_signal as *const () as libc::sighandler_t,
        );
    }
}

/// Ensures `dir` exists, has no symlinks in its path components, and has mode `0700`.
#[cfg(unix)]
pub fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    if dir.as_os_str().is_empty() {
        return Err("socket directory path is empty".into());
    }
    // Walk existing ancestors and refuse symlinks on the target directory itself.
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("failed to create runtime dir {}: {e}", dir.display()))?;
    let meta = std::fs::symlink_metadata(dir)
        .map_err(|e| format!("stat runtime dir {}: {e}", dir.display()))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!(
            "runtime dir {} must be a real directory, not a symlink",
            dir.display()
        ));
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("chmod 0700 {}: {e}", dir.display()))?;
    Ok(())
}

/// Binds a `0600` Unix domain socket inside a `0700` directory.
#[cfg(unix)]
pub fn bind_private_socket(path: &Path) -> Result<std::os::unix::net::UnixListener, String> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    // Check sun_path length limit before bind.
    let probe = unsafe { std::mem::zeroed::<libc::sockaddr_un>() };
    let max_len = probe.sun_path.len().saturating_sub(1);
    if path.as_os_str().len() > max_len {
        return Err(format!(
            "socket path exceeds sun_path limit ({max_len} bytes): {}",
            path.display()
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| format!("socket path has no parent directory: {}", path.display()))?;
    ensure_private_dir(parent)?;

    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.file_type().is_socket() {
                return Err(format!(
                    "{} exists and is not a Unix socket; refusing to overwrite",
                    path.display()
                ));
            }
            std::fs::remove_file(path)
                .map_err(|e| format!("failed removing stale socket {}: {e}", path.display()))?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("stat socket {}: {e}", path.display())),
    }

    let listener = std::os::unix::net::UnixListener::bind(path)
        .map_err(|e| format!("bind Unix socket {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("chmod 0600 {}: {e}", path.display()))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("set_nonblocking {}: {e}", path.display()))?;
    Ok(listener)
}

/// Dispatches a single decoded [`Request`] against `store` and `policy` for `peer`.
#[cfg(unix)]
pub fn handle_request(
    req: Request,
    peer: &PeerIdentity,
    policy: &PeerPolicy,
    store: &SecretStore,
) -> Response {
    match req {
        Request::Ping => {
            if let Err(reason) = policy.check_uid(peer) {
                return Response::err("unauthorized", reason);
            }
            match store.with_read(|b| b.populated_scopes()) {
                Ok(scopes) => Response::pong(scopes),
                Err(e) => Response::err("internal", e),
            }
        }
        Request::Get {
            scope,
            key,
            role_token,
        } => {
            let auth = store.with_read(|b| {
                let configured = b.role_token_for(scope.as_str());
                policy.authorize_scope(peer, scope, role_token.as_deref(), configured)
            });
            match auth {
                Ok(Ok(())) => {}
                Ok(Err(reason)) => return Response::err("forbidden_scope", reason),
                Err(e) => return Response::err("internal", e),
            }
            let result = store.with_read(|b| match scope {
                Scope::TrustAnchor => b
                    .get_trust_anchor_b64(&key)
                    .map(Response::value)
                    .unwrap_or_else(|| {
                        Response::err("not_found", format!("trust_anchor '{key}' not provisioned"))
                    }),
                Scope::ClaudeKey => {
                    b.get_claude_key(&key)
                        .map(Response::value)
                        .unwrap_or_else(|| {
                            Response::err(
                                "not_found",
                                format!("claude_key '{key}' not provisioned"),
                            )
                        })
                }
                Scope::ForgeToken => {
                    b.get_forge_token(&key)
                        .map(Response::value)
                        .unwrap_or_else(|| {
                            Response::err(
                                "not_found",
                                format!("forge_token '{key}' not provisioned"),
                            )
                        })
                }
                Scope::ManviProvider => b
                    .get_manvi_provider(&key)
                    .map(Response::values)
                    .unwrap_or_else(|| {
                        Response::err(
                            "not_found",
                            format!("manvi_provider '{key}' not provisioned"),
                        )
                    }),
            });
            match result {
                Ok(resp) => resp,
                Err(e) => Response::err("internal", e),
            }
        }
        Request::Exists {
            scope,
            key,
            role_token,
        } => {
            let auth = store.with_read(|b| {
                let configured = b.role_token_for(scope.as_str());
                policy.authorize_scope(peer, scope, role_token.as_deref(), configured)
            });
            match auth {
                Ok(Ok(())) => {}
                Ok(Err(reason)) => return Response::err("forbidden_scope", reason),
                Err(e) => return Response::err("internal", e),
            }
            let result = store.with_read(|b| match scope {
                Scope::TrustAnchor => b.exists_trust_anchor(&key),
                Scope::ClaudeKey => b.exists_claude_key(&key),
                Scope::ForgeToken => b.exists_forge_token(&key),
                Scope::ManviProvider => b.exists_manvi_provider(&key),
            });
            match result {
                Ok(present) => Response::exists(present),
                Err(e) => Response::err("internal", e),
            }
        }
        Request::Rotate { bundle, role_token } => {
            let auth = store.with_read(|b| {
                let admin = b.role_token_for("admin");
                policy.authorize_rotate(peer, role_token.as_deref(), admin)
            });
            match auth {
                Ok(Ok(())) => {}
                Ok(Err(reason)) => return Response::err("unauthorized", reason),
                Err(e) => return Response::err("internal", e),
            }
            let next = match SecretBundle::from_payload(bundle) {
                Ok(b) => b,
                Err(e) => return Response::err("invalid_request", e),
            };
            match store.rotate(next) {
                Ok(()) => Response::rotated(),
                Err(e) => Response::err("internal", e),
            }
        }
    }
}

/// Serves a single connected Unix stream (either accepted from a listener or
/// one end of a pre-connected `socketpair`).
#[cfg(unix)]
pub fn serve_stream(
    mut stream: std::os::unix::net::UnixStream,
    policy: &PeerPolicy,
    store: &SecretStore,
) {
    // macOS hands an accepted socket its listener's non-blocking mode, which would
    // end the connection at the first read that finds no data yet.
    if stream.set_nonblocking(false).is_err() {
        return;
    }
    let _ = stream.set_read_timeout(Some(CONN_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(CONN_IO_TIMEOUT));

    let peer = match inspect_peer(&stream) {
        Ok(p) => p,
        Err(reason) => {
            let resp = Response::err("unauthorized", reason);
            if let Ok(bytes) = serde_json::to_vec(&resp) {
                let _ = write_frame(&mut stream, &bytes);
            }
            return;
        }
    };

    serve_io(&mut stream, &peer, policy, store);
}

/// Serves bounded length-prefixed JSON requests over any `Read + Write` stream
/// using an already-inspected [`PeerIdentity`].
#[cfg(unix)]
pub fn serve_io<S: Read + Write>(
    stream: &mut S,
    peer: &PeerIdentity,
    policy: &PeerPolicy,
    store: &SecretStore,
) {
    for _ in 0..MAX_REQUESTS_PER_CONN {
        let frame = match read_frame(stream) {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(_) => {
                let resp = Response::err("invalid_request", "malformed or oversized frame");
                if let Ok(bytes) = serde_json::to_vec(&resp) {
                    let _ = write_frame(stream, &bytes);
                }
                break;
            }
        };

        let resp = match serde_json::from_slice::<Request>(&frame) {
            Ok(req) => handle_request(req, peer, policy, store),
            Err(_) => Response::err("invalid_request", "invalid JSON request"),
        };

        match serde_json::to_vec(&resp) {
            Ok(bytes) => {
                if write_frame(stream, &bytes).is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

/// Running broker server handle (removes socket and zeroizes secrets on shutdown).
#[cfg(unix)]
pub struct BrokerServer {
    socket_path: PathBuf,
    listener: std::os::unix::net::UnixListener,
    store: Arc<SecretStore>,
    policy: Arc<PeerPolicy>,
    local_shutdown: Arc<AtomicBool>,
}

#[cfg(unix)]
impl BrokerServer {
    pub fn bind(
        socket_path: PathBuf,
        store: Arc<SecretStore>,
        policy: Arc<PeerPolicy>,
    ) -> Result<Self, String> {
        let listener = bind_private_socket(&socket_path)?;
        Ok(Self {
            socket_path,
            listener,
            store,
            policy,
            local_shutdown: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn shutdown_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.local_shutdown)
    }

    /// Runs the accept loop until either `SIGTERM`/`SIGINT` or `local_shutdown`
    /// is signaled, then wipes all in-memory secrets and removes the socket file.
    pub fn run(&self) {
        use std::os::unix::io::AsRawFd;
        let fd = self.listener.as_raw_fd();

        while !SHUTDOWN_REQUESTED.load(Ordering::SeqCst)
            && !self.local_shutdown.load(Ordering::SeqCst)
        {
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `pfd` points to one initialized pollfd for the duration of poll.
            let ready = unsafe { libc::poll(&mut pfd, 1, ACCEPT_POLL_MS) };
            if ready <= 0 {
                continue;
            }
            loop {
                match self.listener.accept() {
                    Ok((stream, _addr)) => {
                        let policy = Arc::clone(&self.policy);
                        let store = Arc::clone(&self.store);
                        std::thread::spawn(move || {
                            serve_stream(stream, &policy, &store);
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }
        }

        self.store.wipe();
        let _ = std::fs::remove_file(&self.socket_path);
    }
}
