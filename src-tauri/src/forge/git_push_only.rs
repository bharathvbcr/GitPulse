//! [`ForgeAdapter`] implementation for plain Git remotes without a forge CLI.
//!
//! Supports policy-gated `git push` (with `--force-with-lease`) while degrading
//! PR and CI operations cleanly with zero dependency on `gh`.

use super::{
    execute_guarded_git_push, CreatePrRequest, ForgeAdapter, ForgeAdapterKind, ForgeCapabilities,
    ForgeCiStatus, GuardedForgeResult,
};
use crate::github::{PrMergeMethod, PrReviewVerdict, PullRequestDetail, PullRequestInfo};
use crate::ipc_error::CommandError;

#[derive(Debug, Default, Clone, Copy)]
pub struct GitPushOnlyAdapter;

impl GitPushOnlyAdapter {
    pub fn new() -> Self {
        Self
    }

    fn unsupported(op: &str) -> CommandError {
        CommandError::plain(format!(
            "Operation '{op}' is not supported by the Git push-only adapter (no GitHub remote or gh CLI configured)"
        ))
    }
}

impl ForgeAdapter for GitPushOnlyAdapter {
    fn adapter_kind(&self) -> ForgeAdapterKind {
        ForgeAdapterKind::GitPushOnly
    }

    fn capabilities(&self) -> ForgeCapabilities {
        ForgeCapabilities {
            pull_requests: false,
            ci_status: false,
            review: false,
            merge: false,
            push: true,
        }
    }

    fn list_pull_requests(&self, _repo_path: &str) -> Result<Vec<PullRequestInfo>, CommandError> {
        Ok(Vec::new())
    }

    fn inspect_pull_request(
        &self,
        _repo_path: &str,
        _number: u64,
    ) -> Result<PullRequestDetail, CommandError> {
        Err(Self::unsupported("inspect_pull_request"))
    }

    fn create_pull_request(
        &self,
        _repo_path: &str,
        _req: &CreatePrRequest,
    ) -> Result<GuardedForgeResult<String>, CommandError> {
        Err(Self::unsupported("create_pull_request"))
    }

    fn retarget_pull_request_base(
        &self,
        _repo_path: &str,
        _number: u64,
        _new_base: &str,
    ) -> Result<GuardedForgeResult<String>, CommandError> {
        Err(Self::unsupported("retarget_pull_request_base"))
    }

    fn review_pull_request(
        &self,
        _repo_path: &str,
        _number: u64,
        _verdict: PrReviewVerdict,
        _body: &str,
    ) -> Result<GuardedForgeResult<String>, CommandError> {
        Err(Self::unsupported("review_pull_request"))
    }

    fn merge_pull_request(
        &self,
        _repo_path: &str,
        _number: u64,
        _method: PrMergeMethod,
        _delete_branch: bool,
        _head_oid: &str,
    ) -> Result<GuardedForgeResult<String>, CommandError> {
        Err(Self::unsupported("merge_pull_request"))
    }

    fn ci_status(
        &self,
        _repo_path: &str,
        branch: Option<&str>,
    ) -> Result<ForgeCiStatus, CommandError> {
        Ok(ForgeCiStatus {
            adapter: ForgeAdapterKind::GitPushOnly,
            available: false,
            checked: true,
            branch: branch.map(String::from),
            overall: "local_only".to_string(),
            runs: Vec::new(),
            workflows_count: 0,
            error: None,
        })
    }

    fn push_branch(
        &self,
        repo_path: &str,
        remote: &str,
        branch: &str,
        force_with_lease: bool,
    ) -> Result<GuardedForgeResult<String>, CommandError> {
        execute_guarded_git_push(repo_path, remote, branch, force_with_lease)
    }
}
