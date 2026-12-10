//! Per-session PTY command-line accumulator and redacted ledger capture.
//!
//! Tracks bytes written to a PTY session via [`super::write_input_with_origin`]
//! / [`super::engine_write_pty_bytes_with_origin`], emitting a
//! `terminal.command` ledger event on newline (`\r` / `\n`) submission.
//!
//! Security guardrails:
//! - Skips capture completely whenever the slave TTY has `ECHO` disabled (such
//!   as `sudo`, `ssh`, `gpg`, or passphrase prompts), failing closed when
//!   `tcgetattr` cannot inspect the descriptor.
//! - Truncates oversized command lines at [`MAX_COMMAND_CAPTURE_BYTES`].
//! - Passes every recorded row through `crate::ledger::record` ->
//!   `ledger::prepare` so credentials are redacted before SQLite insertion.

use super::InputOrigin;

/// Maximum bytes retained per accumulated command line before truncation.
pub const MAX_COMMAND_CAPTURE_BYTES: usize = 4096;

/// One submitted terminal command extracted from a PTY input stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedCommand {
    pub command: String,
    pub origin: InputOrigin,
    pub truncated: bool,
}

/// Stateful per-session line accumulator for PTY input bytes.
#[derive(Debug, Default)]
pub struct CommandLineAccumulator {
    buf: Vec<u8>,
    truncated: bool,
    in_escape: bool,
    escape_csi: bool,
}

impl CommandLineAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds `bytes` written with `origin` into the accumulator.
    ///
    /// When `echo_enabled` is `false` (password/passphrase prompt or
    /// unreadable termios), the pending buffer is wiped and no command text is
    /// captured or emitted.
    pub fn feed(
        &mut self,
        bytes: &[u8],
        origin: InputOrigin,
        echo_enabled: bool,
    ) -> Vec<CapturedCommand> {
        if !echo_enabled {
            self.clear();
            return Vec::new();
        }
        let mut emitted = Vec::new();
        for &b in bytes {
            if self.in_escape {
                if !self.escape_csi {
                    if b == b'[' || b == b'O' {
                        self.escape_csi = true;
                        continue;
                    }
                    // Single-byte ESC sequence finished.
                    self.in_escape = false;
                    continue;
                }
                // CSI / SS3 sequence terminates on 0x40..=0x7e.
                if (0x40..=0x7e).contains(&b) {
                    self.in_escape = false;
                    self.escape_csi = false;
                }
                continue;
            }

            match b {
                // ESC starts an ANSI escape sequence (arrow keys, cursor reports).
                0x1b => {
                    self.in_escape = true;
                    self.escape_csi = false;
                }
                // Enter / Return submits the current command line.
                b'\r' | b'\n' => {
                    if !self.buf.is_empty() {
                        let raw = String::from_utf8_lossy(&self.buf);
                        let trimmed = raw.trim();
                        if !trimmed.is_empty() {
                            emitted.push(CapturedCommand {
                                command: trimmed.to_string(),
                                origin,
                                truncated: self.truncated,
                            });
                        }
                    }
                    self.buf.clear();
                    self.truncated = false;
                }
                // Backspace / DEL removes the last character.
                0x08 | 0x7f => {
                    if !self.truncated {
                        pop_utf8_char(&mut self.buf);
                    }
                }
                // Ctrl-C (ETX) or Ctrl-U (NAK) cancels the current line.
                0x03 | 0x15 => {
                    self.buf.clear();
                    self.truncated = false;
                }
                // Printable ASCII, UTF-8 continuation/lead bytes, or Tab.
                0x09 | 0x20..=0x7e | 0x80..=0xff => {
                    if self.buf.len() < MAX_COMMAND_CAPTURE_BYTES {
                        self.buf.push(b);
                    } else {
                        self.truncated = true;
                    }
                }
                // Ignore other control characters (Ctrl-A/E/L, etc.).
                _ => {}
            }
        }
        emitted
    }

    pub fn clear(&mut self) {
        self.buf.clear();
        self.truncated = false;
        self.in_escape = false;
        self.escape_csi = false;
    }
}

fn pop_utf8_char(buf: &mut Vec<u8>) {
    while let Some(b) = buf.pop() {
        // UTF-8 continuation bytes have top two bits 10xxxxxx; keep popping
        // until we remove the leading byte (or ASCII byte).
        if (b & 0b1100_0000) != 0b1000_0000 {
            break;
        }
    }
}

/// Checks whether the PTY slave line discipline currently has `ECHO` enabled.
///
/// Fails closed (`false`) if `tcgetattr` fails so password prompts are never
/// logged when termios state cannot be verified.
#[cfg(unix)]
pub fn pty_fd_echo_enabled(fd: std::os::unix::io::RawFd) -> bool {
    let mut termios = std::mem::MaybeUninit::<libc::termios>::uninit();
    // SAFETY: `termios` points to valid uninitialized storage of `libc::termios`.
    let rc = unsafe { libc::tcgetattr(fd, termios.as_mut_ptr()) };
    if rc != 0 {
        return false;
    }
    // SAFETY: `tcgetattr` returned 0, initializing `termios`.
    let termios = unsafe { termios.assume_init() };
    (termios.c_lflag & libc::ECHO) != 0
}

#[cfg(unix)]
pub(super) fn pty_echo_enabled(master: &super::SharedMaster) -> bool {
    let guard = master
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(fd) = guard.as_ref().and_then(|m| m.as_raw_fd()) else {
        return false;
    };
    pty_fd_echo_enabled(fd)
}

#[cfg(not(unix))]
pub(super) fn pty_echo_enabled(_master: &super::SharedMaster) -> bool {
    true
}

pub fn origin_label(origin: InputOrigin) -> &'static str {
    match origin {
        InputOrigin::Human => "human",
        InputOrigin::Orchestrator => "orchestrator",
        InputOrigin::PeerWake => "peer_wake",
    }
}

pub fn origin_from_label(label: Option<&str>) -> InputOrigin {
    match label {
        Some("orchestrator") => InputOrigin::Orchestrator,
        Some("peer_wake") => InputOrigin::PeerWake,
        _ => InputOrigin::Human,
    }
}

/// Records one `terminal.command` event synchronously into the repository's
/// externalized ledger (passing through `ledger::prepare` redaction).
pub fn record_terminal_command_sync(
    repository: &str,
    shell: &str,
    session_id: &str,
    captured: &CapturedCommand,
) {
    let actor_kind = match captured.origin {
        InputOrigin::Human => crate::ledger::ActorKind::Human,
        InputOrigin::Orchestrator | InputOrigin::PeerWake => crate::ledger::ActorKind::Agent,
    };
    let address = crate::ledger::bindings::repository_address(repository).ok();
    let ledger_repo = address
        .as_ref()
        .map(|a| a.anchor.clone())
        .unwrap_or_else(|| repository.to_string());
    let worktree_path = address
        .as_ref()
        .and_then(|a| (a.worktree != a.anchor).then(|| a.worktree.clone()));
    let task_id = address.and_then(|a| {
        crate::ledger::bindings::resolve(&a.anchor, &a.worktree)
            .ok()
            .flatten()
    });
    let command_head = captured
        .command
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();
    let origin_str = origin_label(captured.origin);
    let detail = serde_json::json!({
        "origin": origin_str,
        "shell": shell,
        "truncated": captured.truncated,
    })
    .to_string();
    let argv_json = serde_json::to_string(&[&captured.command]).ok();

    let _ = crate::ledger::record(crate::ledger::Draft {
        repo_path: ledger_repo,
        worktree_path,
        actor_kind: Some(actor_kind),
        actor_id: Some(format!("{shell}:{origin_str}")),
        session_id: Some(session_id.to_string()),
        task_id,
        action: "terminal.command".to_string(),
        object: (!command_head.is_empty()).then_some(command_head),
        argv_json,
        outcome: Some(crate::ledger::Outcome::Ok),
        verdict_json: None,
        before_ref: None,
        after_ref: None,
        duration_ms: None,
        detail_json: Some(detail),
        event_stamp: None,
    });
}

/// Spawns a background task to record `terminal.command` without adding
/// latency to the interactive PTY write path.
pub(super) fn record_terminal_command(
    repository: String,
    shell: String,
    session_id: String,
    captured: CapturedCommand,
) {
    let work = move || {
        record_terminal_command_sync(&repository, &shell, &session_id, &captured);
    };
    if let Err(error) = crate::supervisor::spawn_once(
        "terminal-command-ledger",
        "terminal command ledger record",
        work,
    ) {
        log::warn!(target: "terminal", "terminal.command was not recorded: {error}");
    }
}
