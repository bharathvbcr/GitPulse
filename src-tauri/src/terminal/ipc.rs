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

/// Broadcasts keystrokes to multiple sessions through `waylode-ptyd` (or
/// in-process on non-Unix), dropping any session awaiting prompt approval.
pub async fn broadcast_write_async(
    state: &TerminalSessions,
    sessions: Vec<String>,
    data: String,
    binary: bool,
) -> Result<super::BroadcastWriteReply, String> {
    let bytes = if binary {
        super::binary_input(&data)?
    } else {
        data.into_bytes()
    };
    if bytes.len() > super::MAX_PTY_INPUT_BYTES {
        return Err(format!(
            "Terminal broadcast input is {} bytes; the per-write limit is {}",
            bytes.len(),
            super::MAX_PTY_INPUT_BYTES
        ));
    }
    #[cfg(unix)]
    {
        let host = state.host.clone();
        control_async(state, "terminal_broadcast_write", move |_| {
            host.broadcast_write_blocking(&sessions, &bytes)
        })
        .await
    }
    #[cfg(not(unix))]
    {
        let state_ref = state.clone();
        control_async(state, "terminal_broadcast_write", move |_| {
            let mut reply = super::BroadcastWriteReply::default();
            if bytes.is_empty() || sessions.is_empty() {
                return Ok(reply);
            }
            let mut seen = std::collections::HashSet::with_capacity(sessions.len());
            for session in sessions {
                if !seen.insert(session.clone()) {
                    continue;
                }
                let Some(telemetry) = super::engine_session_telemetry(&state_ref.engine, &session)
                else {
                    reply.skipped.push(super::BroadcastSkipped {
                        session,
                        reason: super::BroadcastSkipReason::NotFound,
                        detail: None,
                    });
                    continue;
                };
                if telemetry.ended {
                    reply.skipped.push(super::BroadcastSkipped {
                        session,
                        reason: super::BroadcastSkipReason::Ended,
                        detail: None,
                    });
                    continue;
                }
                if let Some(prompt) = telemetry.agent_prompt {
                    reply.skipped.push(super::BroadcastSkipped {
                        session,
                        reason: super::BroadcastSkipReason::BlockedPermission,
                        detail: prompt.detail,
                    });
                    continue;
                }
                match super::engine_write_pty_bytes(&state_ref.engine, &session, &bytes) {
                    Ok(()) => reply.delivered.push(session),
                    Err(err) => reply.skipped.push(super::BroadcastSkipped {
                        session,
                        reason: super::BroadcastSkipReason::WriteFailed,
                        detail: Some(err),
                    }),
                }
            }
            Ok(reply)
        })
        .await
    }
}

/// Lists saved split recipes from `waylode-ptyd`.
pub async fn list_recipes_async(
    state: &TerminalSessions,
) -> Result<Vec<serde_json::Value>, String> {
    #[cfg(unix)]
    {
        let host = state.host.clone();
        control_async(state, "terminal_list_recipes", move |_| host.list_recipes()).await
    }
    #[cfg(not(unix))]
    {
        let _ = state;
        Ok(Vec::new())
    }
}

/// Saves or updates a split recipe in `waylode-ptyd`.
pub async fn save_recipe_async(
    state: &TerminalSessions,
    recipe: serde_json::Value,
) -> Result<Vec<serde_json::Value>, String> {
    #[cfg(unix)]
    {
        let host = state.host.clone();
        control_async(state, "terminal_save_recipe", move |_| {
            host.save_recipe(recipe)
        })
        .await
    }
    #[cfg(not(unix))]
    {
        let _ = (state, recipe);
        Ok(Vec::new())
    }
}

/// Deletes a saved split recipe in `waylode-ptyd`.
pub async fn delete_recipe_async(
    state: &TerminalSessions,
    id: String,
) -> Result<Vec<serde_json::Value>, String> {
    #[cfg(unix)]
    {
        let host = state.host.clone();
        control_async(state, "terminal_delete_recipe", move |_| {
            host.delete_recipe(id)
        })
        .await
    }
    #[cfg(not(unix))]
    {
        let _ = (state, id);
        Ok(Vec::new())
    }
}

/// Replaces all saved split recipes in `waylode-ptyd`.
pub async fn replace_recipes_async(
    state: &TerminalSessions,
    recipes: Vec<serde_json::Value>,
) -> Result<Vec<serde_json::Value>, String> {
    #[cfg(unix)]
    {
        let host = state.host.clone();
        control_async(state, "terminal_replace_recipes", move |_| {
            host.replace_recipes(recipes)
        })
        .await
    }
    #[cfg(not(unix))]
    {
        let _ = state;
        Ok(recipes)
    }
}

/// Reads persisted split groups for `scope` from `waylode-ptyd`.
pub async fn get_split_groups_async(
    state: &TerminalSessions,
    scope: String,
) -> Result<Vec<serde_json::Value>, String> {
    #[cfg(unix)]
    {
        let host = state.host.clone();
        control_async(state, "terminal_get_split_groups", move |_| {
            host.get_split_groups(scope)
        })
        .await
    }
    #[cfg(not(unix))]
    {
        let _ = (state, scope);
        Ok(Vec::new())
    }
}

/// Persists split groups for `scope` in `waylode-ptyd`.
pub async fn save_split_groups_async(
    state: &TerminalSessions,
    scope: String,
    groups: Vec<serde_json::Value>,
) -> Result<(), String> {
    #[cfg(unix)]
    {
        let host = state.host.clone();
        control_async(state, "terminal_save_split_groups", move |_| {
            host.save_split_groups(scope, groups)
        })
        .await
    }
    #[cfg(not(unix))]
    {
        let _ = (state, scope, groups);
        Ok(())
    }
}

/// Deletes persisted split groups for `scope` in `waylode-ptyd`.
pub async fn delete_split_groups_async(
    state: &TerminalSessions,
    scope: String,
) -> Result<(), String> {
    #[cfg(unix)]
    {
        let host = state.host.clone();
        control_async(state, "terminal_delete_split_groups", move |_| {
            host.delete_split_groups(scope)
        })
        .await
    }
    #[cfg(not(unix))]
    {
        let _ = (state, scope);
        Ok(())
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
