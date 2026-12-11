//! Wire protocol for the standalone checkpoint daemon.
//!
//! Every frame is a single bounded NDJSON line (`\n`-terminated). The daemon
//! greets every authenticated connection with [`Hello`] carrying its protocol
//! version, PID, and build version so clients can detect older daemons and
//! retire them cleanly during upgrades.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Wire protocol version. Bumped on any incompatible frame change; a client
/// that meets a daemon with a lower version sends [`Request::Retire`] and
/// spawns a fresh daemon speaking this version.
pub const PROTOCOL: u32 = 1;

/// Lockfile name in the profile directory.
pub const LOCK_FILE: &str = "checkpointd.lock";
/// Unix socket name in the profile directory.
pub const SOCKET_FILE: &str = "checkpointd.sock";

/// Maximum encoded size of one NDJSON line on the wire.
pub const MAX_FRAME: usize = 64 * 1024;
/// Maximum byte length of a repository/worktree path.
pub const MAX_PATH_BYTES: usize = 1024;
/// Maximum byte length of a request or session identifier.
pub const MAX_ID_BYTES: usize = 256;
/// Maximum byte length of a turn checkpoint label.
pub const MAX_LABEL_BYTES: usize = 4 * 1024;

/// Maximum concurrent turn checkpoint captures in flight across all processes.
///
/// Two lets one worktree's `turn_start` and another worktree's `turn_end`
/// overlap; a third concurrent request is answered `"the turn checkpoint is busy"`
/// immediately so a burst of parallel agents cannot saturate git/CPU. Captures
/// of the same worktree already coalesce via `CaptureGuard`.
pub const MAX_CHECKPOINT_HANDLERS: usize = 2;

/// Default idle duration before the daemon exits cleanly when no captures are
/// in flight.
pub const DEFAULT_IDLE_EXIT: Duration = Duration::from_secs(300);
/// Minimum configurable idle timeout (low enough for fast integration tests).
pub const MIN_IDLE_EXIT: Duration = Duration::from_millis(100);
/// Maximum configurable idle timeout (1 hour).
pub const MAX_IDLE_EXIT: Duration = Duration::from_secs(60 * 60);

/// How long the daemon waits for a connected client to finish sending its
/// single request frame.
pub const READ_TIMEOUT: Duration = Duration::from_secs(2);

/// Platform-independent payload for recording one turn checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckpointRequest {
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub event: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl TurnCheckpointRequest {
    /// Validates bounds and invariants before any filesystem or git work runs.
    pub fn validate(&self) -> Result<(), String> {
        if self.cwd.is_empty()
            || self.cwd.len() > MAX_PATH_BYTES
            || self.cwd.contains('\0')
            || !Path::new(&self.cwd).is_absolute()
        {
            return Err("checkpoint cwd must be an absolute path".into());
        }
        if !matches!(self.event.as_str(), "turn_start" | "turn_end") {
            return Err("checkpoint event must be turn_start or turn_end".into());
        }
        if let Some(sid) = self.session_id.as_deref() {
            if sid.len() > MAX_ID_BYTES || sid.chars().any(char::is_control) {
                return Err("checkpoint session_id is too long or not printable".into());
            }
        }
        if self
            .label
            .as_deref()
            .is_some_and(|l| l.len() > MAX_LABEL_BYTES)
        {
            return Err("checkpoint label is too long".into());
        }
        Ok(())
    }
}

/// First line written by the daemon to every authenticated connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    pub v: u32,
    pub pid: u32,
    pub version: String,
}

/// Client-to-daemon request frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// Capture a turn checkpoint (`turn_start` or `turn_end`) for `cwd`.
    RecordTurnCheckpoint {
        id: String,
        cwd: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        event: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// Liveness and version probe.
    Ping { id: String },
    /// Ask the daemon to stop accepting new work and exit cleanly (used during
    /// protocol upgrades and deterministic test teardown).
    Retire { id: String },
}

impl Request {
    /// Request identifier echoed in [`Reply::id`].
    pub fn id(&self) -> &str {
        match self {
            Request::RecordTurnCheckpoint { id, .. }
            | Request::Ping { id }
            | Request::Retire { id } => id,
        }
    }

    /// Validates wire bounds before dispatching.
    pub fn validate(&self) -> Result<(), String> {
        let id = self.id();
        if id.is_empty() || id.len() > MAX_ID_BYTES || id.chars().any(char::is_control) {
            return Err("checkpoint request id is empty, too long or not printable".into());
        }
        match self {
            Request::RecordTurnCheckpoint {
                cwd,
                session_id,
                event,
                label,
                ..
            } => TurnCheckpointRequest {
                cwd: cwd.clone(),
                session_id: session_id.clone(),
                event: event.clone(),
                label: label.clone(),
            }
            .validate(),
            Request::Ping { .. } | Request::Retire { .. } => Ok(()),
        }
    }

    /// Converts a `RecordTurnCheckpoint` variant into [`TurnCheckpointRequest`].
    pub fn as_checkpoint(&self) -> Option<TurnCheckpointRequest> {
        match self {
            Request::RecordTurnCheckpoint {
                cwd,
                session_id,
                event,
                label,
                ..
            } => Some(TurnCheckpointRequest {
                cwd: cwd.clone(),
                session_id: session_id.clone(),
                event: event.clone(),
                label: label.clone(),
            }),
            _ => None,
        }
    }
}

/// Versioned request envelope sent by the client after reading [`Hello`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub v: u32,
    pub request: Request,
}

/// Single-line response written by the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
}

impl Reply {
    pub fn ok(id: String, result: serde_json::Value) -> Self {
        Self {
            ok: true,
            id: Some(id),
            reason: None,
            result: Some(result),
        }
    }

    pub fn err(id: Option<String>, reason: impl Into<String>) -> Self {
        Self {
            ok: false,
            id,
            reason: Some(reason.into()),
            result: None,
        }
    }
}

/// Formats a bounded, single-line, redacted checkpoint label.
pub fn sanitize_label(text: &str, max_bytes: usize) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let clean: String = crate::ledger::redact::text(line)
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let mut end = clean.len().min(max_bytes);
    while !clean.is_char_boundary(end) {
        end -= 1;
    }
    clean[..end].to_string()
}
