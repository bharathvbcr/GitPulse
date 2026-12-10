//! Local `wayloded` control-plane bridge.
//!
//! Consolidates outbound SSH transport supervision (`MachineSupervisorRegistry`,
//! `RemoteWorkspaceClient` pools, `AuthSockBroker`), parallel runner liveness
//! refreshes, 30-second kill-switch ticks (`RunnerService::tick_once`), Mavi
//! SSH control calls, and `waylode-ptyd` takeover coordination into one
//! long-lived `wayloded` process reachable by the Tauri desktop app over a
//! private `0700` peer-UID-authenticated Unix domain socket.
//!
//! # Security invariants
//!
//! - **Private `0700` directory + `0600` socket + peer-UID check**: every
//!   accepted connection checks `local_socket::peer_uid == Some(geteuid())`
//!   before reading a single byte.
//! - **Zero TOFU & strict OpenSSH flags**: every SSH spawn inside `wayloded`
//!   enforces `StrictHostKeyChecking=yes`, `ForwardAgent=no`, `ForwardX11=no`,
//!   `ClearAllForwardings=yes`, `PermitLocalCommand=no`, and `BatchMode=yes`.
//! - **Local-only mode stays strictly offline for relay traffic**: `--bridge`
//!   never opens outbound relay WebSockets or touches `PlatformTrustAnchor`.
//! - **No credential proxying**: `wayloded` never stores or proxies SSH keys
//!   or provider credentials.

pub mod client;
pub mod protocol;
#[cfg(unix)]
pub mod server;
pub mod state;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

/// Current wire protocol version for the local `wayloded` bridge socket.
pub const BRIDGE_PROTOCOL_VERSION: u32 = 1;

/// Socket file name inside `<config_dir>/wayloded/`.
pub const BRIDGE_SOCKET_NAME: &str = "bridge-v1.sock";

/// Single-owner lock file for local-only `wayloded --bridge` mode.
pub const BRIDGE_LOCK_FILE: &str = "wayloded-bridge.lock";

/// Sibling daemon executable name.
pub const BRIDGE_BINARY: &str = "wayloded";

/// Explicit path override for the `wayloded` binary (tests / dev).
pub const BRIDGE_BINARY_ENV: &str = "WAYLODE_DAEMON";

/// Directory holding the bridge socket and lock inside `config_dir`.
pub fn bridge_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("wayloded")
}

/// Bridge Unix socket path inside `config_dir`.
pub fn bridge_socket_path(config_dir: &Path) -> PathBuf {
    bridge_dir(config_dir).join(BRIDGE_SOCKET_NAME)
}

/// Default bridge Unix socket path in the active Waylode config directory.
pub fn default_socket_path() -> Option<PathBuf> {
    crate::tool_config::default_config_dir().map(|dir| bridge_socket_path(&dir))
}

/// Runs the local-only `wayloded --bridge` daemon mode:
/// - Acquires `wayloded-bridge.lock` (exit `3` if occupied, `1` if unavailable).
/// - Strictly offline for relay traffic (`relay_active = false`).
/// - Runs `MachineSupervisorRegistry`, parallel runner liveness refreshes,
///   30-second kill-switch ticks, and the private `0700` local Unix socket
///   server under one Tokio runtime.
pub fn run_local_bridge_mode(config_dir: &Path, once: bool) -> i32 {
    let lock_dir = bridge_dir(config_dir);
    let _bridge_lock = match crate::daemon_lock::acquire_named(
        &lock_dir,
        BRIDGE_LOCK_FILE,
        env!("CARGO_PKG_VERSION"),
    ) {
        crate::daemon_lock::Acquire::Held(lock) => lock,
        crate::daemon_lock::Acquire::Occupied(owner) => {
            log::error!(
                target: "wayloded",
                "another wayloded --bridge already runs for this profile (pid {}, version {}); not starting a second",
                owner.pid.map_or("unknown".into(), |pid| pid.to_string()),
                owner.version.as_deref().unwrap_or("unknown"),
            );
            return 3;
        }
        crate::daemon_lock::Acquire::Unavailable(reason) => {
            log::error!(
                target: "wayloded",
                "the bridge daemon lock could not be taken: {reason}"
            );
            return 1;
        }
    };

    let state = std::sync::Arc::new(state::BridgeState::new_local());
    let report = serde_json::json!({
        "mode": "bridge",
        "version": env!("CARGO_PKG_VERSION"),
        "protocol": BRIDGE_PROTOCOL_VERSION,
        "relay_active": false,
        "socket": bridge_socket_path(config_dir).to_string_lossy(),
        "status": "ready",
    });
    if let Ok(line) = serde_json::to_string(&report) {
        println!("{line}");
    }

    if once {
        let _ = state.run_tick_cycle();
        return 0;
    }

    #[cfg(not(unix))]
    {
        log::error!(
            target: "wayloded",
            "local Unix socket bridge is only supported on Unix platforms"
        );
        return 1;
    }

    #[cfg(unix)]
    {
        let rt = match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(err) => {
                log::error!(target: "wayloded", "failed to start bridge async runtime: {err}");
                return 1;
            }
        };

        let sock_path = bridge_socket_path(config_dir);
        let code = rt.block_on(async move {
            let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

            let tick_state = std::sync::Arc::clone(&state);
            let tick_shutdown = shutdown_rx.clone();
            let tick_handle = tokio::spawn(async move {
                state::run_background_tick_loop(tick_state, tick_shutdown).await;
            });

            let srv_state = std::sync::Arc::clone(&state);
            let srv_shutdown_tx = shutdown_tx.clone();
            let srv_shutdown_rx = shutdown_rx.clone();
            let server_handle = tokio::spawn(async move {
                server::serve_bridge_socket(&sock_path, srv_state, srv_shutdown_tx, srv_shutdown_rx)
                    .await
            });

            // Wait for SIGINT / SIGTERM or an explicit Shutdown RPC from a client.
            let mut sig_shutdown = shutdown_rx.clone();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {
                    let _ = shutdown_tx.send(true);
                }
                _ = wait_unix_sigterm() => {
                    let _ = shutdown_tx.send(true);
                }
                _ = sig_shutdown.changed() => {}
            }

            let server_res = server_handle.await;
            let _ = tick_handle.await;

            match server_res {
                Ok(Ok(())) => 0,
                Ok(Err(err)) => {
                    log::error!(target: "wayloded", "bridge socket server failed: {err}");
                    1
                }
                Err(err) => {
                    log::error!(target: "wayloded", "bridge socket task panicked: {err}");
                    1
                }
            }
        });
        code
    }
}

#[cfg(unix)]
pub(crate) async fn wait_unix_sigterm() {
    if let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        sig.recv().await;
    } else {
        std::future::pending::<()>().await;
    }
}
