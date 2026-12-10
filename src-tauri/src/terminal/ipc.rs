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

/// Sends a one-way output acknowledgement to the terminal host on the
/// dedicated ack worker, so it never queues behind slow control commands and
/// never blocks an async-runtime worker if the Unix socket write buffer fills.
#[cfg(unix)]
pub async fn ack_async(
    state: &TerminalSessions,
    session_id: String,
    bytes: usize,
) -> Result<(), String> {
    let ack = state.ack.clone();
    let state = state.clone();
    ack.run("terminal_ack", move || {
        super::acknowledge_output(&state, &session_id, bytes)
    })
    .await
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

#[cfg(all(unix, test))]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::time::Duration;

    /// `ack_async` uses its own dedicated executor so output acknowledgements
    /// still complete promptly even if every worker and slot of the shared
    /// `control` pool is occupied by slow commands.
    #[test]
    fn ack_async_does_not_queue_behind_a_saturated_control_pool() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let state = TerminalSessions::default();
        // Saturate a separate small control executor? No: test directly on
        // `state.ack` while blocking a job on `state.control`, verifying that
        // `ack_async` completes well before the blocked control job finishes.
        let started = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let (s, r) = (started.clone(), release.clone());
        let control_state = state.clone();
        let ack_state = state.clone();
        rt.block_on(async move {
            let control_task = tokio::spawn(async move {
                control_async(&control_state, "slow_control", move |_| {
                    s.wait();
                    r.wait();
                    Ok(())
                })
                .await
            });
            // Wait until the slow control job is running on the control pool.
            tokio::task::spawn_blocking(move || started.wait())
                .await
                .unwrap();

            // `ack_async` must complete promptly via its dedicated ack worker.
            let ack_result = tokio::time::timeout(
                Duration::from_secs(2),
                ack_async(&ack_state, "no-such-session".into(), 128),
            )
            .await
            .expect("ack_async must not block behind slow control commands");
            assert!(ack_result.is_ok(), "ack_async failed: {ack_result:?}");

            tokio::task::spawn_blocking(move || release.wait())
                .await
                .unwrap();
            control_task.await.unwrap().unwrap();
        });
    }
}
