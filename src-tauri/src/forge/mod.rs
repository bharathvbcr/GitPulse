//! Provider-agnostic forge abstraction and local resumable delivery engine.
//!
//! Decouples pull-request, CI, and branch push operations from desktop Tauri
//! commands and GitHub CLI specifics so both `waylode-mcp` and the desktop UI
//! drive stacked delivery, PR retargeting, and ODB conflict proposal landing
//! through a single policy-gated boundary.
//!
//! # Guardrails
//! - Every mutating external Git or forge command emitted by any [`ForgeAdapter`]
//!   passes [`crate::harness::guard_command`] with its exact argv before execution.
//! - Delivery state lives strictly inside `<git-common-dir>/gitpulse/delivery-state.json`
//!   with zero cloud backend dependencies.

pub mod delivery;
pub mod git_push_only;
pub mod github_cli;

use crate::github::{
    PrMergeMethod, PrReviewVerdict, PullRequestDetail, PullRequestInfo, WorkflowRunInfo,
};
use crate::harness::PolicyVerdict;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};

pub use git_push_only::GitPushOnlyAdapter;
pub use github_cli::GitHubCliAdapter;

/// Identifies which [`ForgeAdapter`] implementation is active for a repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForgeAdapterKind {
    GitHubCli,
    GitPushOnly,
}

impl ForgeAdapterKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::GitHubCli => "GitHub CLI (local-first)",
            Self::GitPushOnly => "Git Push-Only",
        }
    }
}

/// Capabilities exposed by a [`ForgeAdapter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeCapabilities {
    pub pull_requests: bool,
    pub ci_status: bool,
    pub review: bool,
    pub merge: bool,
    pub push: bool,
}

/// Parameters for opening a pull request through a [`ForgeAdapter`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatePrRequest {
    pub title: String,
    pub body: String,
    pub base: String,
    pub head: String,
    pub draft: bool,
}

/// Provider-agnostic CI / check-run summary for a repository or branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeCiStatus {
    pub adapter: ForgeAdapterKind,
    pub available: bool,
    pub checked: bool,
    pub branch: Option<String>,
    pub overall: String,
    pub runs: Vec<WorkflowRunInfo>,
    pub workflows_count: usize,
    pub error: Option<String>,
}

/// Output of a policy-gated forge or Git mutation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardedForgeResult<T> {
    pub policy: PolicyVerdict,
    pub argv: Vec<String>,
    pub output: T,
}

/// Provider-agnostic forge interface implemented by [`GitHubCliAdapter`] and
/// [`GitPushOnlyAdapter`].
pub trait ForgeAdapter: Send + Sync {
    fn adapter_kind(&self) -> ForgeAdapterKind;

    fn adapter_label(&self) -> &'static str {
        self.adapter_kind().label()
    }

    fn capabilities(&self) -> ForgeCapabilities;

    fn list_pull_requests(&self, repo_path: &str) -> Result<Vec<PullRequestInfo>, CommandError>;

    fn inspect_pull_request(
        &self,
        repo_path: &str,
        number: u64,
    ) -> Result<PullRequestDetail, CommandError>;

    fn create_pull_request(
        &self,
        repo_path: &str,
        req: &CreatePrRequest,
    ) -> Result<GuardedForgeResult<String>, CommandError>;

    fn retarget_pull_request_base(
        &self,
        repo_path: &str,
        number: u64,
        new_base: &str,
    ) -> Result<GuardedForgeResult<String>, CommandError>;

    fn review_pull_request(
        &self,
        repo_path: &str,
        number: u64,
        verdict: PrReviewVerdict,
        body: &str,
    ) -> Result<GuardedForgeResult<String>, CommandError>;

    fn merge_pull_request(
        &self,
        repo_path: &str,
        number: u64,
        method: PrMergeMethod,
        delete_branch: bool,
        head_oid: &str,
    ) -> Result<GuardedForgeResult<String>, CommandError>;

    fn ci_status(
        &self,
        repo_path: &str,
        branch: Option<&str>,
    ) -> Result<ForgeCiStatus, CommandError>;

    fn push_branch(
        &self,
        repo_path: &str,
        remote: &str,
        branch: &str,
        force_with_lease: bool,
    ) -> Result<GuardedForgeResult<String>, CommandError>;
}

/// Builds the exact `git push` argv validated by both [`GitHubCliAdapter`] and
/// [`GitPushOnlyAdapter`] before policy gating and execution.
pub fn git_push_argv(
    remote: &str,
    branch: &str,
    force_with_lease: bool,
) -> Result<Vec<String>, CommandError> {
    let remote_trimmed = remote.trim();
    if remote_trimmed.is_empty()
        || remote_trimmed.starts_with('-')
        || remote_trimmed.chars().any(char::is_control)
        || remote_trimmed.contains(char::is_whitespace)
    {
        return Err(format!("Invalid Git remote name: {remote:?}").into());
    }
    crate::engine::git_writer::validate_short_ref_name(branch)?;
    let mut argv = vec!["git".to_string(), "push".to_string()];
    if force_with_lease {
        argv.push("--force-with-lease".to_string());
    }
    argv.push(remote_trimmed.to_string());
    argv.push(branch.to_string());
    Ok(argv)
}

/// Executes a policy-gated `git push` with exact argv validation.
pub fn execute_guarded_git_push(
    repo_path: &str,
    remote: &str,
    branch: &str,
    force_with_lease: bool,
) -> Result<GuardedForgeResult<String>, CommandError> {
    let repo = crate::engine::git_cli::validate_repo(repo_path)?;
    let argv = git_push_argv(remote, branch, force_with_lease)?;
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let policy = crate::harness::guard_command(repo_path, &refs).map_err(CommandError::plain)?;
    let git_args: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
    let output = crate::engine::git_cli::git_text(&repo, &git_args)?;
    Ok(GuardedForgeResult {
        policy,
        argv,
        output: output.trim().to_string(),
    })
}

/// Selects the best [`ForgeAdapter`] for `repo_path`:
/// - [`GitHubCliAdapter`] when a GitHub remote is configured and `gh` is present.
/// - [`GitPushOnlyAdapter`] otherwise (plain Git remotes or hosts without `gh`).
pub fn detect_adapter(repo_path: &str) -> Box<dyn ForgeAdapter> {
    if GitHubCliAdapter::is_available_for(repo_path) {
        Box::new(GitHubCliAdapter::new())
    } else {
        Box::new(GitPushOnlyAdapter::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_push_argv_rejects_flag_injection() {
        assert!(git_push_argv("--upload-pack=evil", "main", false).is_err());
        assert!(git_push_argv("origin", "--delete", false).is_err());
        assert!(git_push_argv("", "main", true).is_err());
        assert_eq!(
            git_push_argv("origin", "feat/stack", true).unwrap(),
            vec!["git", "push", "--force-with-lease", "origin", "feat/stack"]
        );
        assert_eq!(
            git_push_argv("origin", "feat/stack", false).unwrap(),
            vec!["git", "push", "origin", "feat/stack"]
        );
    }

    #[test]
    fn push_only_adapter_satisfies_contract_without_gh_cli() {
        let adapter = GitPushOnlyAdapter::new();
        assert_eq!(adapter.adapter_kind(), ForgeAdapterKind::GitPushOnly);
        let caps = adapter.capabilities();
        assert!(caps.push);
        assert!(!caps.pull_requests);
        assert!(!caps.merge);
        assert!(adapter
            .list_pull_requests("/nonexistent")
            .unwrap()
            .is_empty());
        assert!(adapter
            .retarget_pull_request_base("/nonexistent", 1, "main")
            .is_err());
    }

    #[test]
    fn github_cli_adapter_reports_full_capabilities() {
        let adapter = GitHubCliAdapter::new();
        assert_eq!(adapter.adapter_kind(), ForgeAdapterKind::GitHubCli);
        let caps = adapter.capabilities();
        assert!(caps.pull_requests);
        assert!(caps.ci_status);
        assert!(caps.review);
        assert!(caps.merge);
        assert!(caps.push);
    }
}
