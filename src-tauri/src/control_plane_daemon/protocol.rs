//! Wire protocol for `wayloded`'s local control-plane IPC endpoint
//! (`control-plane.sock` on Unix, Named Pipe with current-user DACL on Windows).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::time::Duration;

/// Socket filename inside the profile/config directory.
pub const CONTROL_PLANE_SOCKET_NAME: &str = "control-plane.sock";

/// Wire protocol version.
pub const PROTOCOL_VERSION: u32 = 1;

/// Maximum JSON line size accepted over `control-plane.sock`.
pub const MAX_FRAME_BYTES: usize = 256 * 1024;

/// Maximum path length in bytes.
pub const MAX_PATH_BYTES: usize = 1024;

/// Maximum identifier length in bytes.
pub const MAX_ID_BYTES: usize = 256;

/// Maximum command length for `GateCommand`.
pub const MAX_GATE_COMMAND_BYTES: usize = 48 * 1024;

/// Maximum kickoff prompt length.
pub const MAX_KICKOFF_PROMPT_BYTES: usize = 16 * 1024;

/// Maximum turn-checkpoint label length.
pub const MAX_CHECKPOINT_LABEL_BYTES: usize = 4 * 1024;

/// Deadline budget for `RecordGitOp` (shared by hook asker and daemon server).
pub const OP_RECORD_DEADLINE: Duration = Duration::from_secs(2);

/// Environment variable overriding the control-plane config directory (tests).
pub const CONTROL_PLANE_DIR_ENV: &str = "WAYLODE_CONTROL_PLANE_DIR";

/// Environment variable disabling automatic spawning of `wayloded` on demand.
pub const NO_AUTOSPAWN_ENV: &str = "WAYLODE_CONTROL_PLANE_NO_AUTOSPAWN";

/// Requests sent by `waylode-mcp`, `waylode-hook`, `waylode` CLI, or Waylode
/// Desktop to `wayloded`.
///
/// SECURITY INVARIANT: Approval resolution (`resolve_*`) and
/// `record_human_issuance` MUST NEVER be variants of this enum. Any unknown
/// `kind` is rejected with `forbidden_socket_op`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[allow(clippy::large_enum_variant)]
pub enum ControlPlaneRequest {
    /// Health and version probe.
    Ping,
    /// Requests a clean shutdown of the local control-plane daemon (same-UID only).
    Shutdown,
    /// Waylode Desktop attaches as a UI event sink on a long-lived connection.
    AttachUiClient { pid: u32, version: String },
    /// A2A delivery, kickoff spawn, managed peer follow-up, or teardown.
    AgentDeliver {
        id: String,
        repo: String,
        peer_id: String,
        msg_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        spawn: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
    },
    /// Scoped child terminal orchestration (`waylode_terminal_*` / `waylode-hook term`).
    TerminalOrchestrate {
        id: String,
        call: crate::terminal::orchestrate::OrchestrateCall,
    },
    /// `SessionStart` hook binding an agent's conversation ID & artifact dir to its PTY.
    AgentSessionMeta {
        terminal_id: String,
        agent: String,
        conversation_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        artifact_dir: Option<String>,
    },
    /// `PostToolUse` hook reporting a file/artifact touched by an agent for Follow Agent panes.
    AgentTouchedFile {
        terminal_id: String,
        repo: String,
        path: String,
        artifact: bool,
    },
    /// Command-gate hook verdict request.
    GateCommand {
        id: String,
        cwd: String,
        command: String,
    },
    /// Collision-guard hook scan request.
    CollisionScan {
        id: String,
        repo: String,
        path: String,
    },
    /// Memoized git insights read for `waylode_insights`.
    InsightsRead { id: String, repo: String },
    /// Pre-write git op-log snapshot request.
    RecordGitOp {
        id: String,
        cwd: String,
        command: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
    },
    /// Turn-boundary checkpoint capture request.
    RecordTurnCheckpoint {
        id: String,
        cwd: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        event: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// Request to open a loopback URL in Desktop's browser dock.
    Browse { repo: String, url: String },
    /// Read Keep Awake snapshot.
    AwakeStatus { id: String },
    /// Control Keep Awake session (`start` | `extend` | `end`).
    AwakeSession {
        id: String,
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_secs: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auto_agents: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        screen_awake: Option<bool>,
    },
}

fn check_id(id: &str, label: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > MAX_ID_BYTES || id.chars().any(char::is_control) {
        return Err(format!(
            "{label} is empty, too long, or contains control chars"
        ));
    }
    Ok(())
}

fn check_abs_path(path: &str, label: &str) -> Result<(), String> {
    if path.is_empty()
        || path.len() > MAX_PATH_BYTES
        || path.contains('\0')
        || !Path::new(path).is_absolute()
    {
        return Err(format!("{label} must be a valid absolute path"));
    }
    Ok(())
}

impl ControlPlaneRequest {
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Ping | Self::Shutdown => Ok(()),
            Self::AttachUiClient { version, .. } => {
                if version.len() > MAX_ID_BYTES || version.chars().any(char::is_control) {
                    return Err("invalid ui client version".into());
                }
                Ok(())
            }
            Self::AgentDeliver {
                id,
                repo,
                peer_id,
                msg_id,
                prompt,
                ..
            } => {
                check_id(id, "deliver request id")?;
                check_abs_path(repo, "deliver repo")?;
                check_id(peer_id, "deliver peer_id")?;
                check_id(msg_id, "deliver msg_id")?;
                if let Some(p) = prompt {
                    if p.len() > MAX_KICKOFF_PROMPT_BYTES {
                        return Err("kickoff prompt exceeds size limit".into());
                    }
                }
                Ok(())
            }
            Self::TerminalOrchestrate { id, .. } => check_id(id, "orchestrate request id"),
            Self::AgentSessionMeta {
                terminal_id,
                agent,
                conversation_id,
                artifact_dir,
            } => {
                check_id(terminal_id, "terminal_id")?;
                check_id(agent, "agent")?;
                check_id(conversation_id, "conversation_id")?;
                if let Some(dir) = artifact_dir {
                    check_abs_path(dir, "artifact_dir")?;
                }
                Ok(())
            }
            Self::AgentTouchedFile {
                terminal_id,
                repo,
                path,
                ..
            } => {
                check_id(terminal_id, "terminal_id")?;
                check_abs_path(repo, "touched-file repo")?;
                if path.is_empty() || path.len() > MAX_PATH_BYTES || path.contains('\0') {
                    return Err("touched-file path is invalid".into());
                }
                Ok(())
            }
            Self::GateCommand { id, cwd, command } => {
                check_id(id, "gate request id")?;
                check_abs_path(cwd, "gate cwd")?;
                if command.is_empty() || command.len() > MAX_GATE_COMMAND_BYTES {
                    return Err("gate command is empty or too long".into());
                }
                Ok(())
            }
            Self::CollisionScan { id, repo, path } => {
                check_id(id, "scan request id")?;
                check_abs_path(repo, "scan repo")?;
                if path.is_empty() || path.len() > MAX_PATH_BYTES || path.contains('\0') {
                    return Err("scan path is invalid".into());
                }
                Ok(())
            }
            Self::InsightsRead { id, repo } => {
                check_id(id, "insights request id")?;
                check_abs_path(repo, "insights repo")
            }
            Self::RecordGitOp {
                id, cwd, command, ..
            } => {
                check_id(id, "op-record request id")?;
                check_abs_path(cwd, "op-record cwd")?;
                if command.is_empty() || command.len() > MAX_GATE_COMMAND_BYTES {
                    return Err("op-record command is empty or too long".into());
                }
                Ok(())
            }
            Self::RecordTurnCheckpoint {
                id,
                cwd,
                event,
                label,
                ..
            } => {
                check_id(id, "turn-checkpoint request id")?;
                check_abs_path(cwd, "turn-checkpoint cwd")?;
                check_id(event, "turn-checkpoint event")?;
                if let Some(l) = label {
                    if l.len() > MAX_CHECKPOINT_LABEL_BYTES {
                        return Err("turn-checkpoint label exceeds size limit".into());
                    }
                }
                Ok(())
            }
            Self::Browse { repo, url } => {
                check_abs_path(repo, "browse repo")?;
                if url.is_empty() || url.len() > 2048 || url.chars().any(char::is_control) {
                    return Err("browse url is invalid".into());
                }
                Ok(())
            }
            Self::AwakeStatus { id } => check_id(id, "awake status id"),
            Self::AwakeSession { id, action, .. } => {
                check_id(id, "awake session id")?;
                check_id(action, "awake action")
            }
        }
    }
}

/// Standard JSON response envelope from `wayloded`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlPlaneResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ControlPlaneResponse {
    pub fn ok(id: Option<String>, result: Value) -> Self {
        Self {
            ok: true,
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Option<String>, error: impl Into<String>) -> Self {
        Self {
            ok: false,
            id,
            result: None,
            error: Some(error.into()),
        }
    }
}

/// UI-specific events delegated by `wayloded` to an attached Desktop GUI client.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum UiEvent {
    PeerInbox {
        payload: Value,
    },
    AgentKickoff {
        payload: Value,
    },
    TerminalChildSpawned {
        payload: crate::terminal::orchestrate::TerminalChildSpawnedPayload,
    },
    TerminalChildClosed {
        payload: crate::terminal::orchestrate::TerminalChildClosedPayload,
    },
    TerminalOpenFileRequest {
        payload: crate::terminal::orchestrate::TerminalOpenFileRequestPayload,
    },
    AgentSessionMeta {
        payload: crate::terminal::TerminalAgentMetaPayload,
    },
    AgentTouchedFile {
        payload: crate::terminal::TerminalAgentTouchedFilePayload,
    },
    Browse {
        repo: String,
        url: String,
    },
    Ping,
}
