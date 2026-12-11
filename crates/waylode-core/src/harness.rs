//! Core policy-verdict types, shell quoting, and pluggable command-guard seam.
//!
//! When running inside `src-tauri`, the desktop/daemon runtime registers its
//! full harness implementation (Manvi policy sidecar, review gate, and ledger
//! recording) via [`crate::host::register_command_guard`]. Standalone headless
//! binaries such as `waylode-worktree` use the default checkout-validation
//! guard with zero desktop or sidecar dependencies.

use serde::{Deserialize, Serialize};
use std::path::Path;

use crate::engine::git_cli;
use crate::ipc_error::CommandError;

pub const UNREADABLE_ONLY_MARKER: &str = "policy.unreadable_only";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PolicyStatus {
    Allowed,
    Demoted,
    Granted,
    Widened,
    Degraded,
    Warned,
    Blocked,
    Unchecked,
}

impl PolicyStatus {
    pub fn blocks(self) -> bool {
        matches!(self, PolicyStatus::Blocked)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyVerdict {
    pub status: PolicyStatus,
    pub checked: bool,
    pub target: String,
    pub rule: String,
    pub severity: String,
    pub reason: String,
    pub demoted: String,
    pub grant_id: String,
    pub granted_by: String,
    pub widened: String,
    pub degraded: Vec<String>,
    pub task_id: String,
    pub detail: String,
    pub detail_code: String,
}

impl PolicyVerdict {
    pub fn unchecked(target: &str, detail_code: &str, detail: impl Into<String>) -> Self {
        Self {
            status: PolicyStatus::Unchecked,
            checked: false,
            target: target.to_string(),
            rule: String::new(),
            severity: String::new(),
            reason: String::new(),
            demoted: String::new(),
            grant_id: String::new(),
            granted_by: String::new(),
            widened: String::new(),
            degraded: Vec::new(),
            task_id: String::new(),
            detail: detail.into(),
            detail_code: detail_code.to_string(),
        }
    }

    pub fn blocks(&self) -> bool {
        self.status.blocks()
    }

    pub fn gate_failed(&self) -> bool {
        !self.checked && self.status == PolicyStatus::Unchecked && !self.detail_code.is_empty()
    }
}

pub mod policy {
    pub use super::{PolicyStatus, PolicyVerdict, UNREADABLE_ONLY_MARKER};

    pub fn render_command(argv: &[&str]) -> String {
        argv.iter()
            .map(|arg| shell_quote(arg))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// `arg` as one POSIX shell word: bare when every character is safe, else
    /// single-quoted with an embedded `'` written `'\''`.
    pub fn shell_quote(arg: &str) -> String {
        let safe = !arg.is_empty()
            && arg.chars().all(|c| {
                c.is_ascii_alphanumeric()
                    || matches!(c, '-' | '_' | '.' | '/' | '=' | ':' | '@' | '+' | ',' | '~')
            });
        if safe {
            return arg.to_string();
        }
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

pub use policy::{render_command, shell_quote};

pub mod review {
    use super::*;

    /// Whether `tip` contains `commit`. Git answers 0 for yes and 1 for no; any
    /// other outcome is an error, not a no.
    pub fn contains(repo: &Path, tip: &str, commit: &str) -> Result<bool, CommandError> {
        let run = git_cli::git_captured(repo, &["merge-base", "--is-ancestor", commit, tip])?;
        match (run.cancelled, run.status_code) {
            (false, 0) => Ok(true),
            (false, 1) => Ok(false),
            (_, code) => Err(format!(
                "could not tell whether {tip} contains {commit} (git exited {code}): {}",
                String::from_utf8_lossy(&run.stderr).trim()
            )
            .into()),
        }
    }
}

/// Core command-guard seam. Delegates to the registered host guard when
/// running inside `src-tauri`; otherwise validates that `repo_path` is an
/// existing checkout and returns an `Unchecked` verdict.
pub fn guard_command(repo_path: &str, argv: &[&str]) -> Result<PolicyVerdict, String> {
    if let Some(hook) = crate::host::command_guard() {
        return hook(repo_path, argv);
    }
    let command = policy::render_command(argv);
    if !Path::new(repo_path).exists() {
        return Err(format!(
            "cannot guard `{command}`: repository path `{repo_path}` does not exist"
        ));
    }
    Ok(PolicyVerdict::unchecked(
        &command,
        "standalone",
        "no desktop harness registered in standalone core",
    ))
}

#[cfg(any(test, feature = "test-support"))]
pub mod sidecar {
    pub fn test_serial() -> crate::test_support::env::EnvGuard {
        crate::test_support::env::env_serial()
    }
}
