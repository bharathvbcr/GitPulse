//! GitHub [`ForgeProvider`] adapter over Waylode's existing `gh` CLI integration.
//!
//! Allows [`super::ForgeRegistry`] to treat GitHub uniformly alongside GitLab,
//! Bitbucket, Gitea, and Forgejo while preserving every existing `gh` behavior
//! (PR velocity, workflow runs, releases, and `--match-head-commit` merges).

use super::{
    ForgeCapabilities, ForgeIssue, ForgeKind, ForgeNoteReceipt, ForgePipelineRun, ForgeProvider,
    ForgePullRequest, ForgeRepoRef,
};
use crate::github::{
    gh_unavailable_reason, probe_gh_cli, PrMergeMethod, PrReviewVerdict, PullRequestDetail,
    PullRequestDiff,
};
use crate::ipc_error::CommandError;

#[derive(Debug, Default, Clone)]
pub struct GitHubProvider;

impl GitHubProvider {
    pub fn new() -> Self {
        Self
    }
}

impl ForgeProvider for GitHubProvider {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitHub
    }

    fn capabilities(&self) -> ForgeCapabilities {
        ForgeCapabilities {
            diffs: true,
            approvals: true,
            merges: true,
            pipelines: true,
            releases: true,
            comments: true,
            checkout: true,
        }
    }

    fn list_pull_requests(
        &self,
        _repo: &ForgeRepoRef,
    ) -> Result<Vec<ForgePullRequest>, CommandError> {
        Err(CommandError::plain(
            "GitHub pull requests are loaded via ForgeRegistry::load_remote_context",
        ))
    }

    fn get_pull_request_detail(
        &self,
        _repo: &ForgeRepoRef,
        _number: u64,
    ) -> Result<PullRequestDetail, CommandError> {
        Err(CommandError::plain(
            "GitHub pull request details are loaded via github::view_pull_request",
        ))
    }

    fn get_pull_request_diff(
        &self,
        _repo: &ForgeRepoRef,
        _number: u64,
    ) -> Result<PullRequestDiff, CommandError> {
        Err(CommandError::plain(
            "GitHub pull request diffs are loaded via github::fetch_pull_request_diff",
        ))
    }

    fn list_pipelines(&self, _repo: &ForgeRepoRef) -> Result<Vec<ForgePipelineRun>, CommandError> {
        Err(CommandError::plain(
            "GitHub workflow runs are loaded via ForgeRegistry::load_remote_context",
        ))
    }

    fn list_issues(&self, _repo: &ForgeRepoRef) -> Result<Vec<ForgeIssue>, CommandError> {
        Err(CommandError::plain(
            "GitHub issues are loaded via ForgeRegistry::load_remote_context",
        ))
    }

    fn post_note(
        &self,
        _repo: &ForgeRepoRef,
        _pr_number: u64,
        _body: &str,
    ) -> Result<ForgeNoteReceipt, CommandError> {
        Err(CommandError::plain(
            "GitHub PR comments are sent through github::run_pr_action",
        ))
    }

    fn submit_review(
        &self,
        _repo: &ForgeRepoRef,
        _pr_number: u64,
        _verdict: PrReviewVerdict,
        _body: &str,
    ) -> Result<String, CommandError> {
        Err(CommandError::plain(
            "GitHub PR reviews are sent through github::run_pr_action",
        ))
    }

    fn merge_pull_request(
        &self,
        _repo: &ForgeRepoRef,
        _pr_number: u64,
        _method: PrMergeMethod,
        _delete_branch: bool,
        _head_oid: &str,
    ) -> Result<String, CommandError> {
        Err(CommandError::plain(
            "GitHub PR merges are sent through github::run_pr_action",
        ))
    }

    fn verify_auth(&self, _host: &str) -> Result<Option<String>, CommandError> {
        let probe = probe_gh_cli();
        if let Some(reason) = gh_unavailable_reason(&probe) {
            return Err(CommandError::from(reason));
        }
        Ok(None)
    }
}
