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

/// Validates a programmatic terminal reference write before it enters the PTY.
///
/// Rejects all C0 (`0x00..=0x1F`, except `\t`, and `\r`/`\n` only when `bracketed`
/// is true), DEL (`0x7F`), and C1 (`0x80..=0x9F`) control characters—which also
/// blocks embedded bracketed-paste markers (`ESC[200~` / `ESC[201~`).
///
/// When `bracketed` is `false` (single-line mode), CR and LF are rejected so a
/// programmatic reference can never submit a newline to the PTY. When `bracketed`
/// is `true`, the validated text is wrapped in host-generated bracketed-paste
/// delimiters before writing.
pub fn validate_reference_write(data: &str, bracketed: bool) -> Result<String, String> {
    if data.is_empty() {
        return Err("There is nothing to insert.".into());
    }
    for ch in data.chars() {
        if matches!(ch, '\r' | '\n') {
            if !bracketed {
                return Err(
                    "Single-line programmatic terminal writes cannot contain line breaks.".into(),
                );
            }
            continue;
        }
        if ch == '\t' {
            continue;
        }
        if matches!(ch, '\u{0000}'..='\u{001F}' | '\u{007F}'..='\u{009F}') {
            return Err(
                "The text holds control characters, which would act on the session instead of being typed into it."
                    .into(),
            );
        }
    }
    let payload = if bracketed {
        format!("\x1b[200~{data}\x1b[201~")
    } else {
        data.to_owned()
    };
    if payload.len() > super::MAX_PTY_INPUT_BYTES {
        return Err(format!(
            "Terminal input is {} bytes; the per-write limit is {}",
            payload.len(),
            super::MAX_PTY_INPUT_BYTES
        ));
    }
    Ok(payload)
}

/// Validates and delivers a programmatic reference write (e.g. browser element
/// context or code reference) to a live session's PTY on its ordered input lane.
pub async fn write_reference_async(
    state: &TerminalSessions,
    session_id: String,
    data: String,
    bracketed: bool,
) -> Result<(), String> {
    let payload = validate_reference_write(&data, bracketed)?;
    write_async(state, session_id, payload, false).await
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
/// On Unix, runs on the dedicated acknowledgement pool so slow control
/// commands (`kill`, `context`, `attach`, `transcript`) cannot saturate or
/// delay credit release, and never on the session's input lane. On non-Unix
/// in-process targets, runs inline under short locks with no I/O.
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

#[cfg(test)]
mod tests {
    use super::validate_reference_write;

    #[test]
    fn validate_reference_write_rejects_c0_del_c1_and_single_line_newlines() {
        assert_eq!(
            validate_reference_write(
                "@/tmp/crop.png [untrusted-browser-element-context: <button>] ",
                false
            )
            .unwrap(),
            "@/tmp/crop.png [untrusted-browser-element-context: <button>] "
        );
        // Rejects empty.
        assert!(validate_reference_write("", false).is_err());
        // Rejects newlines when not bracketed (single-line).
        assert!(validate_reference_write("line1\nline2", false).is_err());
        assert!(validate_reference_write("line1\r", false).is_err());
        // Allows newlines when bracketed and wraps in host bracketed-paste delimiters.
        assert_eq!(
            validate_reference_write("line1\nline2", true).unwrap(),
            "\x1b[200~line1\nline2\x1b[201~"
        );
        // Rejects C0 controls (NUL, ETX, BEL, ESC, embedded paste markers).
        assert!(validate_reference_write("ok\x00bad", false).is_err());
        assert!(validate_reference_write("ok\x03bad", false).is_err());
        assert!(validate_reference_write("ok\x07bad", true).is_err());
        assert!(validate_reference_write("ok\x1b[201~rm -rf ~", true).is_err());
        // Rejects DEL (0x7F).
        assert!(validate_reference_write("ok\x7fbad", false).is_err());
        // Rejects C1 controls (0x80..=0x9F, e.g. CSI 0x9B, OSC 0x9D).
        assert!(validate_reference_write("ok\u{0080}bad", false).is_err());
        assert!(validate_reference_write("ok\u{009B}31mbad", false).is_err());
        assert!(validate_reference_write("ok\u{009D}0;title", true).is_err());
        // Allows tab and Unicode.
        assert!(validate_reference_write("a\tb 世界🚀", false).is_ok());
    }
}
