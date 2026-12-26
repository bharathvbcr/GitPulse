// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The async face of the latency-sensitive terminal commands.
//!
//! `commands::terminals` is the Tauri surface; these are what it awaits. Each
//! looks up the session's lane (or the control pool) and runs the existing
//! blocking function there, so none of them touches tokio's blocking pool, the
//! git admission scope that pool's wrapper sets up, or an async-runtime worker.

use super::TerminalSessions;
#[cfg(not(unix))]
use super::{resize_session, write_binary_to_session, write_to_session};

/// Keystrokes for a session the terminal host holds: the same conversion and
/// bound as in-process, then one request, answered once the host's lane for
/// the session has delivered them. The host queues a session's writes in the
/// order they arrive, so the order of these calls is the order typed.
#[cfg(unix)]
async fn write_to_host(
    host: &super::host::client::HostClient,
    session_id: String,
    data: String,
    binary: bool,
) -> Result<(), String> {
    let bytes = if binary {
        super::binary_input(&data)?
    } else {
        data.into_bytes()
    };
    if bytes.len() > super::MAX_PTY_INPUT_BYTES {
        return Err(format!(
            "Terminal input is {} bytes; the per-write limit is {}",
            bytes.len(),
            super::MAX_PTY_INPUT_BYTES
        ));
    }
    let lane = host.input_lane(&session_id)?;
    let host = host.clone();
    lane.run("terminal_write", move || {
        host.write_blocking(&session_id, &bytes)
    })
    .await
}

/// Delivers keystrokes to a session, in the order the calls were made.
pub async fn write_async(
    state: &TerminalSessions,
    session_id: String,
    data: String,
    binary: bool,
) -> Result<(), String> {
    #[cfg(unix)]
    {
        if let Some(remote) = state.remote_session(&session_id) {
            let bytes = if binary {
                super::binary_input(&data)?
            } else {
                data.into_bytes()
            };
            if bytes.len() > super::MAX_PTY_INPUT_BYTES {
                return Err(format!(
                    "Terminal input is {} bytes; the per-write limit is {}",
                    bytes.len(),
                    super::MAX_PTY_INPUT_BYTES
                ));
            }
            return state
                .control
                .run("terminal_write", move || remote.write(&bytes))
                .await;
        }
        write_to_host(&state.host, session_id, data, binary).await
    }
    #[cfg(not(unix))]
    {
        let lane = state.input_lane(&session_id)?;
        let state = state.clone();
        lane.run("terminal_write", move || {
            if binary {
                write_binary_to_session(&state, &session_id, &data)
            } else {
                write_to_session(&state, &session_id, &data)
            }
        })
        .await
    }
}

/// Verifies unread peer messages exist in `agent_mailbox` (without claiming
/// them) and that `"agy"` is the foreground process before writing
/// [`super::PEER_WAKE_PROMPT`] on the session's input lane.
pub async fn deliver_peer_wake_async(
    state: &TerminalSessions,
    session_id: String,
    provider_session_id: String,
) -> Result<bool, String> {
    #[cfg(unix)]
    let lane = state.host.input_lane(&session_id)?;
    #[cfg(not(unix))]
    let lane = state.input_lane(&session_id)?;
    let state = state.clone();
    lane.run("terminal_deliver_peer", move || {
        super::deliver_peer_wake(&state, &session_id, &provider_session_id)
    })
    .await
}

/// Applies a size to a session's PTY.
pub async fn resize_async(
    state: &TerminalSessions,
    session_id: String,
    rows: u16,
    cols: u16,
) -> Result<(), String> {
    #[cfg(unix)]
    {
        if let Some(remote) = state.remote_session(&session_id) {
            return state
                .control
                .run("terminal_resize", move || remote.resize(rows, cols))
                .await;
        }
        let lane = state.host.geometry_lane(&session_id)?;
        let host = state.host.clone();
        lane.run("terminal_resize", move || {
            host.resize_blocking(&session_id, rows, cols)
        })
        .await
    }
    #[cfg(not(unix))]
    {
        let lane = state.geometry_lane(&session_id)?;
        let state = state.clone();
        lane.run("terminal_resize", move || {
            resize_session(&state, &session_id, rows, cols)
        })
        .await
    }
}

/// Runs a slower terminal command (reading a session's context, closing or
/// attaching one) on the control pool. `operation` is its slow-command label.
pub async fn control_async<T, F>(
    state: &TerminalSessions,
    operation: &'static str,
    body: F,
) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&TerminalSessions) -> Result<T, String> + Send + 'static,
{
    let control = state.control.clone();
    let state = state.clone();
    control.run(operation, move || body(&state)).await
}

/// Releases rendered output bytes so the PTY reader can continue.
///
/// With the terminal host (all Unix platforms) this is a round trip to that
/// process, and a wait does not belong on an async-runtime worker. It goes to
/// the acknowledgement pool: not the control pool, where slow commands (kill,
/// context, attach, transcript) could fill the queue and refuse it, and never
/// the session's input lane, which would hold the release of output behind a
/// write waiting on a stuck child. On non-Unix in-process targets it runs
/// inline under short locks with no I/O.
pub async fn ack_async(
    state: &TerminalSessions,
    session_id: String,
    bytes: usize,
) -> Result<(), String> {
    #[cfg(unix)]
    {
        let ack = state.ack.clone();
        let state = state.clone();
        ack.run("terminal_ack", move || {
            super::acknowledge_output(&state, &session_id, bytes)
        })
        .await
    }
    #[cfg(not(unix))]
    {
        super::acknowledge_output(state, &session_id, bytes)
    }
}
