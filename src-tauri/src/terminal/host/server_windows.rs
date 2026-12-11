//! Windows Named Pipe server backend for `waylode-ptyd`.
//!
//! Serves protocol v7 over a per-user, SDDL-hardened Windows Named Pipe
//! (`OWNER_AND_SYSTEM_DACL` + mandatory integrity SACL) using
//! [`super::windows_pipe::FramedPipeStream`] and the daemon-owned
//! [`LayoutTreeStore`].

use super::layout::LayoutTreeStore;
use super::proto::{Envelope, Hello, HostFrame, Request, Retired, PROTOCOL};
use super::windows_pipe::{self, FramedPipeStream, TransportEndpoint};
use crate::terminal::TerminalListing;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Wire error text returned when a host is retiring; matched by value by clients.
pub(super) const RETIRING: &str = "This terminal host is retiring.";

/// How long a write to a peer may block before that peer is taken to be gone.
pub const WRITE_DEADLINE: Duration = Duration::from_secs(5);
/// The default for how long a host with no connected peers and no sessions
/// waits before it exits.
pub const DEFAULT_IDLE_EXIT: Duration = Duration::from_secs(30);

/// How `serve` was started.
#[derive(Debug, Clone)]
pub struct ServeConfig {
    /// The host directory: metadata, receipts, and transcripts.
    pub dir: PathBuf,
    pub idle_exit: Duration,
    /// Optional wakeup counter for tests.
    pub wakeups: Option<Arc<AtomicU64>>,
}

/// Process exit codes for `waylode-ptyd`.
pub mod exit_code {
    pub const OK: i32 = 0;
    pub const FAILED: i32 = 1;
    pub const BUSY: i32 = 3;
}

/// Resolves and validates the canonical `waylode-ptyd` transport endpoint for
/// the current OS (`WindowsNamedPipe` on Windows with `OWNER_AND_SYSTEM_DACL`
/// and mandatory integrity SACL).
pub fn resolve_serve_endpoint(dir: &std::path::Path) -> Result<TransportEndpoint, String> {
    let user_identity = windows_pipe::resolve_current_user_identity()?;
    let endpoint = TransportEndpoint::for_current_platform(dir, &user_identity, PROTOCOL)?;
    endpoint.validate()?;
    Ok(endpoint)
}

/// Runs the Windows Named Pipe `waylode-ptyd` server loop.
pub fn serve(config: ServeConfig) -> i32 {
    if let Err(err) = std::fs::create_dir_all(&config.dir) {
        log::error!(
            target: "terminal::host",
            "waylode-ptyd: failed to create host dir {}: {err}",
            config.dir.display()
        );
        return exit_code::FAILED;
    }

    let endpoint = match resolve_serve_endpoint(&config.dir) {
        Ok(ep) => ep,
        Err(err) => {
            log::error!(target: "terminal::host", "waylode-ptyd: invalid endpoint: {err}");
            return exit_code::FAILED;
        }
    };

    let layouts = Arc::new(LayoutTreeStore::new());
    let retiring = Arc::new(AtomicBool::new(false));
    let mut first_instance = true;

    while !retiring.load(Ordering::Acquire) {
        if let Some(wakeups) = &config.wakeups {
            wakeups.fetch_add(1, Ordering::AcqRel);
        }
        let mut stream =
            match windows_pipe::native::accept_named_pipe_instance(&endpoint, first_instance) {
                Ok(framed) => {
                    first_instance = false;
                    framed
                }
                Err(err) => {
                    log::error!(
                        target: "terminal::host",
                        "waylode-ptyd: failed to accept Windows named pipe instance: {err}"
                    );
                    return if first_instance {
                        exit_code::BUSY
                    } else {
                        exit_code::FAILED
                    };
                }
            };

        let layouts = Arc::clone(&layouts);
        let retiring = Arc::clone(&retiring);
        std::thread::spawn(move || {
            handle_pipe_connection(&mut stream, &layouts, &retiring);
        });
    }

    exit_code::OK
}

fn handle_pipe_connection<S: std::io::Read + std::io::Write>(
    stream: &mut FramedPipeStream<S>,
    layouts: &LayoutTreeStore,
    retiring: &AtomicBool,
) {
    loop {
        let env: Envelope = match stream.read_envelope() {
            Ok(Some((env, _payload))) => env,
            Ok(None) => break,
            Err(err) => {
                log::warn!(target: "terminal::host", "named pipe read error: {err}");
                break;
            }
        };

        let answer: Result<serde_json::Value, String> = match env.request {
            Request::Hello { protocol, .. } | Request::HelloPeer { protocol, .. } => {
                if retiring.load(Ordering::Acquire) {
                    Err(RETIRING.to_owned())
                } else if protocol != PROTOCOL {
                    Err(format!(
                        "protocol mismatch: client {protocol}, host {PROTOCOL}"
                    ))
                } else {
                    serde_json::to_value(Hello {
                        protocol: PROTOCOL,
                        build: env!("CARGO_PKG_VERSION").to_owned(),
                        pid: std::process::id(),
                        sessions: 0,
                    })
                    .map_err(|e| e.to_string())
                }
            }
            Request::List => {
                let sessions: Vec<TerminalListing> = Vec::new();
                serde_json::to_value(sessions).map_err(|e| e.to_string())
            }
            Request::CreateWindow {
                workspace_id,
                window_id,
                pane_id,
                session_id,
                title,
            } => layouts
                .create_window(workspace_id, window_id, pane_id, session_id, title)
                .and_then(|res| serde_json::to_value(res).map_err(|e| e.to_string())),
            Request::SplitPane {
                workspace_id,
                window_id,
                target_pane_id,
                new_pane_id,
                session_id,
                direction,
                ratio_permille,
            } => layouts
                .split_pane(
                    &workspace_id,
                    &window_id,
                    &target_pane_id,
                    new_pane_id,
                    session_id,
                    direction,
                    ratio_permille,
                )
                .and_then(|res| serde_json::to_value(res).map_err(|e| e.to_string())),
            Request::ClosePane {
                workspace_id,
                window_id,
                pane_id,
            } => layouts
                .close_pane(&workspace_id, &window_id, &pane_id)
                .and_then(|res| serde_json::to_value(res).map_err(|e| e.to_string())),
            Request::GetLayoutSnapshot { workspace_id } => {
                serde_json::to_value(layouts.snapshot(workspace_id.as_deref()))
                    .map_err(|e| e.to_string())
            }
            Request::Retire => {
                retiring.store(true, Ordering::Release);
                serde_json::to_value(Retired {
                    retired: true,
                    sessions: 0,
                })
                .map_err(|e| e.to_string())
            }
            _ => Err("request not yet supported on Windows named pipe transport".to_owned()),
        };

        let frame = match answer {
            Ok(ok) => HostFrame::Reply {
                id: env.id,
                ok: Some(ok),
                error: None,
            },
            Err(error) => HostFrame::Reply {
                id: env.id,
                ok: None,
                error: Some(error),
            },
        };
        if stream.write_host_frame(&frame, b"").is_err() {
            break;
        }
        if retiring.load(Ordering::Acquire) {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, Cursor, Read, Write};

    struct DuplexBuf {
        input: Cursor<Vec<u8>>,
        output: Vec<u8>,
    }

    impl Read for DuplexBuf {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.input.read(buf)
        }
    }

    impl Write for DuplexBuf {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.output.write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.output.flush()
        }
    }

    #[test]
    fn windows_pipe_handler_serves_hello_layout_and_retire() {
        let mut wire = Vec::new();
        {
            let mut tx = FramedPipeStream::new(&mut wire);
            tx.write_envelope(
                &Envelope {
                    id: 1,
                    request: Request::Hello {
                        protocol: PROTOCOL,
                        build: "test".into(),
                    },
                },
                b"",
            )
            .unwrap();
            tx.write_envelope(
                &Envelope {
                    id: 2,
                    request: Request::CreateWindow {
                        workspace_id: "ws-1".into(),
                        window_id: Some("win-1".into()),
                        pane_id: Some("pane-1".into()),
                        session_id: "term-1".into(),
                        title: Some("Main".into()),
                    },
                },
                b"",
            )
            .unwrap();
            tx.write_envelope(
                &Envelope {
                    id: 3,
                    request: Request::Retire,
                },
                b"",
            )
            .unwrap();
        }

        let layouts = LayoutTreeStore::new();
        let retiring = AtomicBool::new(false);
        let mut stream = FramedPipeStream::new(DuplexBuf {
            input: Cursor::new(wire),
            output: Vec::new(),
        });
        handle_pipe_connection(&mut stream, &layouts, &retiring);
        assert!(retiring.load(Ordering::Acquire));

        let mut rx = FramedPipeStream::new(Cursor::new(stream.into_inner().output));
        let (f1, _) = rx.read_host_frame().unwrap().unwrap();
        assert!(matches!(
            f1,
            HostFrame::Reply {
                id: 1,
                ok: Some(_),
                error: None
            }
        ));
        let (f2, _) = rx.read_host_frame().unwrap().unwrap();
        assert!(matches!(
            f2,
            HostFrame::Reply {
                id: 2,
                ok: Some(_),
                error: None
            }
        ));
        let (f3, _) = rx.read_host_frame().unwrap().unwrap();
        assert!(matches!(
            f3,
            HostFrame::Reply {
                id: 3,
                ok: Some(_),
                error: None
            }
        ));
        assert!(rx.read_host_frame().unwrap().is_none());
    }
}
