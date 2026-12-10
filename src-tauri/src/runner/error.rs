//! Coded refusals and errors for remote runners (100% Primary / sign-in-free).

use crate::ipc_error::CommandError;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    InvalidConfig,
    SecretsFound,
    SnapshotRefused,
    StateUnusable,
    Declined,
    UnknownRunner,
    UnknownSession,
    SshUnavailable,
    HostKeyUnknown,
    HostKeyChanged,
    HostKeyAlgorithm,
    SshAuthFailed,
    RunnerUnreachable,
    RunnerNotReady,
    MacSigninUnavailable,
    RemoteFailed,
    SessionRunning,
    ModeNotAllowedRemotely,
    AlreadyAdded,
    BudgetRequired,
    BudgetExceeded,
    ProvisionFailed,
    /// This OS does not run remote runners (`service::platform_supported`).
    PlatformUnsupported,
    /// No valid local approval exists for this runner.
    ApprovalRequired,
    /// The approved remote folder changed or could not be verified; re-approve it.
    ApprovalReask,
}

impl Code {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidConfig => "invalid_config",
            Self::SecretsFound => "secrets_found",
            Self::SnapshotRefused => "snapshot_refused",
            Self::StateUnusable => "state_unusable",
            Self::Declined => "declined",
            Self::UnknownRunner => "unknown_runner",
            Self::UnknownSession => "unknown_session",
            Self::SshUnavailable => "ssh_unavailable",
            Self::HostKeyUnknown => "host_key_unknown",
            Self::HostKeyChanged => "host_key_changed",
            Self::HostKeyAlgorithm => "host_key_algorithm",
            Self::SshAuthFailed => "ssh_auth_failed",
            Self::RunnerUnreachable => "runner_unreachable",
            Self::RunnerNotReady => "runner_not_ready",
            Self::MacSigninUnavailable => "mac_signin_unavailable",
            Self::RemoteFailed => "remote_failed",
            Self::SessionRunning => "session_running",
            Self::ModeNotAllowedRemotely => "mode_not_allowed_remotely",
            Self::AlreadyAdded => "already_added",
            Self::BudgetRequired => "budget_required",
            Self::BudgetExceeded => "budget_exceeded",
            Self::ProvisionFailed => "provision_failed",
            Self::PlatformUnsupported => "platform_unsupported",
            Self::ApprovalRequired => "approval_required",
            Self::ApprovalReask => "approval_reask",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerRefusal {
    pub code: Code,
    pub message: String,
}

impl RunnerRefusal {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// What a runner operation returns when it refuses or fails.
#[derive(Debug)]
pub enum RunnerError {
    Refused(RunnerRefusal),
    Command(CommandError),
}

impl From<RunnerRefusal> for RunnerError {
    fn from(refusal: RunnerRefusal) -> Self {
        Self::Refused(refusal)
    }
}

impl From<CommandError> for RunnerError {
    fn from(command: CommandError) -> Self {
        Self::Command(command)
    }
}

impl RunnerError {
    pub fn code(&self) -> Option<Code> {
        match self {
            Self::Refused(refusal) => Some(refusal.code),
            Self::Command(_) => None,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Refused(refusal) => &refusal.message,
            Self::Command(command) => command.message(),
        }
    }

    pub fn into_command_error(self) -> CommandError {
        match self {
            Self::Refused(refusal) => {
                CommandError::plain(format!("[{}] {}", refusal.code.as_str(), refusal.message))
            }
            Self::Command(command) => command,
        }
    }
}

impl From<RunnerError> for CommandError {
    fn from(error: RunnerError) -> Self {
        error.into_command_error()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coded_refusal_converts_to_command_error_preserving_code_and_message() {
        let err = RunnerError::Refused(RunnerRefusal::new(
            Code::HostKeyUnknown,
            "Host key is not pinned yet.",
        ));
        let cmd: CommandError = err.into();
        assert!(cmd.message().contains("host_key_unknown"));
        assert!(cmd.message().contains("Host key is not pinned yet."));
    }
}
