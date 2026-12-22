//! Minimal in-sandbox loopback-to-Unix-socket proxy bridge for Linux `bwrap`.
//!
//! When `bwrap` runs with `--unshare-net`, the sandboxed process has its own
//! private network namespace with no external routes and no access to host
//! loopback or host abstract `AF_UNIX` sockets. The host binds a per-session
//! `EgressProxyServer` on a `0700`-protected Unix socket and bind-mounts ONLY
//! that socket into the sandbox at [`SANDBOX_EGRESS_BRIDGE_SOCKET`].
//!
//! `waylode-ptyd egress-bridge` runs inside the unshared network namespace
//! before the user command: it binds `127.0.0.1:0` inside the private netns,
//! exports `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` (carrying the per-session
//! `Proxy-Authorization` token from [`EGRESS_BRIDGE_TOKEN_ENV`]), relays bytes
//! bidirectionally to the bind-mounted Unix socket, and runs the target
//! command as its child.

use std::path::PathBuf;

/// Fixed in-sandbox directory (under `--tmpfs /tmp`) holding the bind-mounted
/// egress proxy socket.
pub const SANDBOX_EGRESS_BRIDGE_DIR: &str = "/tmp/.waylode-egress";

/// Fixed in-sandbox path where the host per-session Unix socket is bind-mounted.
pub const SANDBOX_EGRESS_BRIDGE_SOCKET: &str = "/tmp/.waylode-egress/egress.sock";

/// Subcommand name on `waylode-ptyd` that runs this bridge inside `bwrap`.
pub const EGRESS_BRIDGE_SUBCOMMAND: &str = "egress-bridge";

/// Environment variable used to pass the per-session `Proxy-Authorization`
/// token into the bridge without exposing it in `/proc/<pid>/cmdline`.
/// The bridge removes this variable before spawning the user command.
pub const EGRESS_BRIDGE_TOKEN_ENV: &str = "WAYLODE_EGRESS_BRIDGE_TOKEN";

#[cfg(unix)]
const MAX_CONCURRENT_BRIDGE_CONNS: usize = 128;

/// Parsed arguments for `waylode-ptyd egress-bridge`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeConfig {
    /// Absolute path to the bind-mounted host egress proxy Unix socket.
    pub socket_path: PathBuf,
    /// Target executable to run inside the sandbox once the bridge is listening.
    pub program: String,
    /// Arguments passed to `program`.
    pub args: Vec<String>,
}

/// Parses arguments following the `egress-bridge` subcommand:
/// `--socket <ABS_PATH> -- <PROGRAM> [ARGS...]`.
pub fn parse_bridge_args(argv: &[String]) -> Result<BridgeConfig, String> {
    let mut socket_path: Option<PathBuf> = None;
    let mut idx = 0usize;
    while idx < argv.len() {
        match argv[idx].as_str() {
            "--socket" => {
                idx += 1;
                let raw = argv
                    .get(idx)
                    .ok_or_else(|| "--socket requires an absolute Unix socket path".to_owned())?;
                let path = PathBuf::from(raw);
                if !path.is_absolute() || raw.contains('\0') {
                    return Err(format!("--socket must be an absolute path, not {raw:?}"));
                }
                socket_path = Some(path);
                idx += 1;
            }
            "--" => {
                idx += 1;
                break;
            }
            other => {
                return Err(format!("unexpected egress-bridge argument {other:?}"));
            }
        }
    }

    let socket_path = socket_path
        .ok_or_else(|| "missing required --socket <PATH> before -- <PROGRAM>".to_owned())?;
    let program = argv
        .get(idx)
        .filter(|p| !p.is_empty())
        .cloned()
        .ok_or_else(|| "missing target <PROGRAM> after --".to_owned())?;
    let args = argv[idx + 1..].to_vec();

    Ok(BridgeConfig {
        socket_path,
        program,
        args,
    })
}

/// Entrypoint invoked by `waylode-ptyd egress-bridge ...` before daemon
/// logging or host state initialization so it runs cleanly inside a read-only
/// `bwrap` sandbox.
pub fn run_cli(argv: &[String]) -> i32 {
    let cfg = match parse_bridge_args(argv) {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("waylode-ptyd egress-bridge: Fail-closed: {err}");
            return 2;
        }
    };
    run_bridge(cfg)
}

#[cfg(unix)]
fn verify_bridge_socket(socket_path: &std::path::Path) -> Result<(), String> {
    use std::os::unix::fs::FileTypeExt as _;
    let meta = std::fs::symlink_metadata(socket_path).map_err(|e| {
        format!(
            "egress bridge socket '{}' is unavailable: {e}",
            socket_path.display()
        )
    })?;
    if !meta.file_type().is_socket() {
        return Err(format!(
            "egress bridge path '{}' is not a Unix domain socket",
            socket_path.display()
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn build_proxy_url(port: u16, token: Option<&str>) -> String {
    match token.map(str::trim).filter(|t| !t.is_empty()) {
        Some(tok) => format!("http://waylode:{tok}@127.0.0.1:{port}"),
        None => format!("http://127.0.0.1:{port}"),
    }
}

/// Runs the in-sandbox loopback-to-Unix-socket relay and executes `cfg.program`
/// as a child with proxy environment variables pointing at the local loopback
/// listener. Fails closed if the bridge socket is missing or the loopback
/// listener cannot bind.
#[cfg(unix)]
pub fn run_bridge(cfg: BridgeConfig) -> i32 {
    use crate::procguard::LockedSpawn as _;
    use std::os::unix::process::ExitStatusExt as _;
    use std::sync::Arc;

    if let Err(err) = verify_bridge_socket(&cfg.socket_path) {
        eprintln!("waylode-ptyd egress-bridge: Fail-closed: {err}");
        return 1;
    }

    let std_listener = match std::net::TcpListener::bind("127.0.0.1:0") {
        Ok(l) => l,
        Err(err) => {
            eprintln!("waylode-ptyd egress-bridge: Fail-closed: failed to bind 127.0.0.1:0: {err}");
            return 1;
        }
    };
    let port = match std_listener.local_addr() {
        Ok(addr) => addr.port(),
        Err(err) => {
            eprintln!("waylode-ptyd egress-bridge: Fail-closed: failed to query local_addr: {err}");
            return 1;
        }
    };
    if let Err(err) = std_listener.set_nonblocking(true) {
        eprintln!("waylode-ptyd egress-bridge: Fail-closed: failed to set nonblocking: {err}");
        return 1;
    }

    let token = std::env::var(EGRESS_BRIDGE_TOKEN_ENV).ok();
    let proxy_url = build_proxy_url(port, token.as_deref());

    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let socket_path = cfg.socket_path.clone();

    let relay_thread = match crate::supervisor::spawn_once(
        "waylode-egress-bridge",
        "egress bridge",
        move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("failed to build bridge runtime: {e}")));
                    return;
                }
            };
            rt.block_on(async move {
                let listener = match tokio::net::TcpListener::from_std(std_listener) {
                    Ok(l) => l,
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!("failed to adopt TcpListener: {e}")));
                        return;
                    }
                };
                let _ = ready_tx.send(Ok(()));
                let semaphore = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_BRIDGE_CONNS));
                let mut tasks = tokio::task::JoinSet::new();
                let mut shutdown_rx = shutdown_rx;
                loop {
                    tokio::select! {
                        _ = &mut shutdown_rx => break,
                        Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
                        accepted = listener.accept() => {
                            let Ok((mut tcp, _)) = accepted else { break };
                            let Ok(permit) = Arc::clone(&semaphore).try_acquire_owned() else {
                                drop(tcp);
                                continue;
                            };
                            let sock = socket_path.clone();
                            tasks.spawn(async move {
                                let _permit = permit;
                                if let Ok(mut unix) = tokio::net::UnixStream::connect(&sock).await {
                                    let _ = tokio::io::copy_bidirectional(&mut tcp, &mut unix).await;
                                }
                            });
                        }
                    }
                }
            });
        },
    ) {
        Ok(handle) => handle,
        Err(err) => {
            eprintln!(
                "waylode-ptyd egress-bridge: Fail-closed: failed to spawn relay thread: {err}"
            );
            return 1;
        }
    };

    match ready_rx.recv() {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            eprintln!("waylode-ptyd egress-bridge: Fail-closed: {err}");
            return 1;
        }
        Err(_) => {
            eprintln!("waylode-ptyd egress-bridge: Fail-closed: relay thread exited before ready");
            return 1;
        }
    }

    let mut cmd = std::process::Command::new(&cfg.program);
    cmd.args(&cfg.args);
    cmd.env_remove(EGRESS_BRIDGE_TOKEN_ENV);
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

    let mut child = match cmd.spawn_locked() {
        Ok(child) => child,
        Err(err) => {
            let _ = shutdown_tx.send(());
            let _ = relay_thread.join();
            eprintln!(
                "waylode-ptyd egress-bridge: Fail-closed: failed to spawn '{}': {err}",
                cfg.program
            );
            return 127;
        }
    };

    let code = match child.wait() {
        Ok(status) => status
            .code()
            .or_else(|| status.signal().map(|sig| 128 + sig))
            .unwrap_or(1),
        Err(err) => {
            eprintln!("waylode-ptyd egress-bridge: wait failed: {err}");
            1
        }
    };

    let _ = shutdown_tx.send(());
    let _ = relay_thread.join();
    code
}

/// Non-Unix stub: fails closed because the `bwrap` Unix socket bridge is Linux-only.
#[cfg(not(unix))]
pub fn run_bridge(_cfg: BridgeConfig) -> i32 {
    eprintln!("waylode-ptyd egress-bridge: Fail-closed: unsupported on this platform");
    2
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(list: &[&str]) -> Vec<String> {
        list.iter().map(|v| (*v).to_owned()).collect()
    }

    #[test]
    fn parses_valid_bridge_arguments_and_rejects_malformed() {
        // The bridge runs in a Linux sandbox. Its arguments are read everywhere, by what
        // this platform calls an absolute path.
        let socket = if cfg!(windows) {
            r"C:\egress\egress.sock"
        } else {
            SANDBOX_EGRESS_BRIDGE_SOCKET
        };
        let parsed =
            parse_bridge_args(&s(&["--socket", socket, "--", "/bin/sh", "-c", "echo ok"])).unwrap();
        assert_eq!(
            parsed,
            BridgeConfig {
                socket_path: PathBuf::from(socket),
                program: "/bin/sh".into(),
                args: s(&["-c", "echo ok"]),
            }
        );

        for bad in [
            &[][..],
            &["--socket"][..],
            &["--socket", "relative.sock", "--", "/bin/sh"][..],
            &["--socket", socket][..],
            &["--socket", socket, "--"][..],
            &["--unknown", "1", "--", "/bin/sh"][..],
        ] {
            assert!(parse_bridge_args(&s(bad)).is_err(), "{bad:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn run_bridge_fails_closed_when_socket_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("missing.sock");
        let code = run_bridge(BridgeConfig {
            socket_path: missing,
            program: "/bin/true".into(),
            args: Vec::new(),
        });
        assert_eq!(code, 1);
    }
}
