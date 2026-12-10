//! Coded refusals and errors for remote runners (100% Primary / sign-in-free).

use crate::ipc_error::{CommandError, IpcError, IpcErrorKind};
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
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerRefusal {
    pub code: Code,
    pub message: String,
    /// Sanitized underlying diagnostic detail (for example redacted OpenSSH stderr).
    pub diagnostic: Option<String>,
    /// Backend-owned recovery hint shown by the UI instead of duplicating static strings.
    pub recovery_hint: Option<String>,
}

impl RunnerRefusal {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            diagnostic: None,
            recovery_hint: None,
        }
    }

    pub fn with_diagnostic(mut self, diagnostic: impl Into<String>) -> Self {
        let trimmed = diagnostic.into().trim().to_string();
        if !trimmed.is_empty() {
            self.diagnostic = Some(trimmed);
        }
        self
    }

    pub fn with_recovery_hint(mut self, hint: impl Into<String>) -> Self {
        let trimmed = hint.into().trim().to_string();
        if !trimmed.is_empty() {
            self.recovery_hint = Some(trimmed);
        }
        self
    }

    pub fn detail_json(&self) -> serde_json::Value {
        let mut detail = serde_json::Map::new();
        detail.insert("code".into(), serde_json::json!(self.code.as_str()));
        if let Some(diagnostic) = &self.diagnostic {
            detail.insert("diagnostic".into(), serde_json::json!(diagnostic));
        }
        if let Some(recovery_hint) = &self.recovery_hint {
            detail.insert("recovery_hint".into(), serde_json::json!(recovery_hint));
        }
        serde_json::Value::Object(detail)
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
                let detail = refusal.detail_json();
                CommandError::typed_with_detail(
                    IpcErrorKind::RunnerRefused,
                    refusal.message,
                    detail,
                )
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

impl From<RunnerError> for IpcError {
    fn from(error: RunnerError) -> Self {
        match error {
            RunnerError::Refused(refusal) => {
                let detail = refusal.detail_json();
                IpcError::new(IpcErrorKind::RunnerRefused, refusal.message).with_detail(detail)
            }
            RunnerError::Command(command) => {
                match crate::ipc_error::run_command_as(None, || Err::<(), _>(command)) {
                    Err(typed) => typed,
                    Ok(()) => IpcError::from("The command failed."),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coded_refusal_converts_to_command_error_preserving_code_and_message() {
        let err = RunnerError::Refused(
            RunnerRefusal::new(Code::HostKeyUnknown, "Host key is not pinned yet.")
                .with_diagnostic("ssh: host key verification failed")
                .with_recovery_hint("Re-add the host and confirm its fingerprint."),
        );
        let ipc: IpcError = err.into();
        assert_eq!(ipc.kind, IpcErrorKind::RunnerRefused);
        assert_eq!(ipc.message, "Host key is not pinned yet.");
        let detail = ipc.detail.expect("runner refusal detail present");
        assert_eq!(detail["code"], "host_key_unknown");
        assert_eq!(detail["diagnostic"], "ssh: host key verification failed");
        assert_eq!(
            detail["recovery_hint"],
            "Re-add the host and confirm its fingerprint."
        );
    }

    #[test]
    fn mac_signin_unavailable_code_serializes_in_detail() {
        let refusal = RunnerRefusal::new(
            Code::MacSigninUnavailable,
            "No saved Mac Claude sign-in token was found in Keychain.",
        )
        .with_recovery_hint("Save a Claude setup-token in Runners on this Mac, then try again.");
        let ipc = IpcError::from(RunnerError::Refused(refusal));
        assert_eq!(ipc.kind, IpcErrorKind::RunnerRefused);
        let detail = ipc.detail.expect("detail present");
        assert_eq!(detail["code"], "mac_signin_unavailable");
        assert!(detail.get("diagnostic").is_none());
        assert_eq!(
            detail["recovery_hint"],
            "Save a Claude setup-token in Runners on this Mac, then try again."
        );
    }
}
