//! Windows Named Pipe server backend for `waylode-ptyd`.
//!
//! Serves protocol v7 over a per-user, SDDL-hardened Windows Named Pipe
//! (`OWNER_AND_SYSTEM_DACL` + mandatory integrity SACL) using
//! [`super::windows_pipe::FramedPipeStream`] and the daemon-owned
//! [`LayoutTreeStore`].

use super::layout::LayoutTreeStore;
use super::proto::{self, Envelope, Hello, HostFrame, Request, Retired, PROTOCOL};
use super::windows_pipe::{self, FramedPipeStream, TransportEndpoint};
use crate::terminal::TerminalListing;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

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
        let pipe = match windows_pipe::native::accept_named_pipe_instance(&endpoint, first_instance)
        {
            Ok(file) => {
                first_instance = false;
                file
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
            let mut stream = FramedPipeStream::new(pipe);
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
        let raw = match stream.read_raw_frame() {
            Ok(Some(bytes)) => bytes,
            Ok(None) => break,
            Err(err) => {
                log::warn!(target: "terminal::host", "named pipe read error: {err}");
                break;
            }
        };
        let env: Envelope = match serde_json::from_slice(&raw) {
            Ok(env) => env,
            Err(err) => {
                log::warn!(target: "terminal::host", "named pipe invalid frame: {err}");
                break;
            }
        };

        let answer: Result<serde_json::Value, String> = match env.request {
            Request::Hello { protocol, .. } | Request::HelloPeer { protocol, .. } => {
                if protocol != PROTOCOL {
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
            Request::Ping => Ok(serde_json::Value::Null),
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
        let encoded = match serde_json::to_vec(&frame) {
            Ok(bytes) => bytes,
            Err(_) => break,
        };
        if encoded.len() > proto::MAX_FRAME {
            break;
        }
        if stream.write_raw_frame(&encoded).is_err() {
            break;
        }
        if retiring.load(Ordering::Acquire) {
            break;
        }
    }
}
