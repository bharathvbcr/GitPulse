//! What the engine says about a session other than its output.
//!
//! The engine (spawn, reader, flow control, kill and reap) used to take a
//! Tauri `AppHandle` and emit `terminal-loss`, `terminal-exit` and
//! `terminal-incident` itself, and call `alerts::offer` from the reader. That
//! tied it to the app process: a PTY could not outlive the app because the code
//! that owns it could not run anywhere else. It now reports through a
//! [`SessionEvents`] its caller supplies. In the app that is [`AppEvents`],
//! which does exactly what the engine used to; in `gitpulse-ptyd` it is a frame
//! to whichever app is connected (`host::server`).

use super::{TerminalExitPayload, TerminalLossPayload};

/// How a session ended, with what the incident recorder needs.
#[derive(Debug, Clone)]
pub struct SessionEnded {
    pub payload: TerminalExitPayload,
    /// The session's `dead` flag as the reader found it: set by Close,
    /// shutdown and the reader's own failure paths, so those never count as
    /// an external death.
    pub ended_by_gitpulse: bool,
    /// The program as it was requested (`claude`, or the user's shell).
    pub program: String,
    /// Where it started.
    pub cwd: String,
}

/// Where the engine reports a session's events. Called from its reader thread;
/// an implementation must not block on anything a reader could be waiting for.
pub trait SessionEvents: Send + Sync {
    /// Output a live view will never see. Emitted as `terminal-loss`.
    fn loss(&self, payload: TerminalLossPayload);
    /// Something the session's output asked attention for.
    fn notice(&self, notice: crate::alerts::Notice);
    /// The output scanner gave up on this many sequences since the last call.
    fn scan_drops(&self, dropped: u64);
    /// The session ended. Called once, after its last byte was sent and its
    /// entry left the session map.
    fn exit(&self, ended: SessionEnded);
    /// A connection to the terminal host listed its sessions: the one moment a
    /// reconcile that could not ask the host earlier can run. Must not block.
    fn host_adopted(&self) {}
    /// A session was recorded in the durable ledger: the recovery view changed.
    fn session_recorded(&self) {}
}
