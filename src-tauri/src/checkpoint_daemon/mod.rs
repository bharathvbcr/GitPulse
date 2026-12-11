//! Standalone, cross-platform, user-scoped turn checkpoint daemon.
//!
//! Turn checkpoints used to live behind macOS's desktop single-instance mailbox
//! (`desktop::instance`), which meant Linux, Windows, and headless CLI sessions
//! without an open Waylode window could never capture turn boundaries.
//!
//! This module moves checkpoint ownership into a lightweight background daemon
//! (`waylode-hook daemon`) that:
//!
//! * listens on a user-private local IPC endpoint (Unix domain socket via
//!   [`crate::local_socket`] on macOS/Linux; current-user SID DACL named pipe
//!   on Windows);
//! * authenticates every peer to the same OS user before reading a single byte;
//! * holds a single-owner PID/lockfile (`checkpointd.lock`) via
//!   [`crate::daemon_lock`];
//! * enforces `turn_checkpoints.enabled`, [`crate::repository_trust::require`],
//!   per-worktree `CaptureGuard`, global concurrency caps
//!   ([`MAX_CHECKPOINT_HANDLERS`]), and
//!   [`crate::ledger::record_turn_checkpoint_event`];
//! * negotiates protocol versions on connect so upgrades cleanly retire older
//!   daemons and auto-spawn the current build;
//! * exits cleanly after an idle period with no in-flight captures.

pub mod cli;
pub mod client;
pub mod protocol;
pub mod server;
pub mod transport;

pub use protocol::{
    TurnCheckpointRequest, DEFAULT_IDLE_EXIT, LOCK_FILE, MAX_CHECKPOINT_HANDLERS, MAX_IDLE_EXIT,
    MAX_LABEL_BYTES, MIN_IDLE_EXIT, PROTOCOL, SOCKET_FILE,
};

#[cfg(test)]
mod tests;
