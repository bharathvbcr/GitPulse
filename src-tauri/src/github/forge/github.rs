//! GitHub [`ForgeProvider`] implementation wrapping the existing `gh` CLI modules.
//!
//! Delegates every operation to `crate::github` and `crate::github::actions` so
//! GitHub retains 100% of its existing CLI semantics, argv parity, and error handling
//! while participating in the unified provider-neutral [`ForgeService`] contract.

use super::{
    ForgeCapabilities, ForgeIssue, ForgeKind, ForgeNoteReceipt, ForgePipelineRun, ForgeProvider,
    ForgePullRequest, ForgeRepoRef,
};
use crate::github::actions::{
    cancel_run_argv, cancel_workflow_run, load_workflows_report, rerun_run_argv,
    rerun_workflow_run, trigger_workflow, trigger_workflow_argv, WorkflowsReport,
};
use crate::github::{
    checkout_pull_request, create_issue, fetch_pull_request_diff, issue_create_argv,
    load_github_context, load_workflow_runs_report, pr_action_argv, pr_checkout_argv,
    run_pr_action, validate_issue_payload, view_pull_request, GitHubContext, GitHubRepoRef,
    GitHubRunsReport, IssueBody, PrAction, PullRequestDetail, PullRequestDiff,
};
use crate::ipc_error::CommandError;

#[derive(Debug, Default, Clone)]
pub struct GitHubProvider;

impl GitHubProvider {
    pub fn new() -> Self {
        Self
    }

    pub fn to_github_ref(repo: &ForgeRepoRef) -> GitHubRepoRef {
        GitHubRepoRef {
            host: repo.host.clone(),
            owner: repo.owner.clone(),
            name: repo.name.clone(),
        }
    }
}

impl ForgeProvider for GitHubProvider {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitHub
    }

    fn capabilities(&self) -> ForgeCapabilities {
        ForgeCapabilities::github()
    }

    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<Vec<ForgePullRequest>, CommandError> {
        let gh_ref = Self::to_github_ref(repo);
        let (prs, _) = crate::github::list_pull_requests(&gh_ref)?;
        Ok(prs
            .into_iter()
            .map(|pr| ForgePullRequest {
                number: pr.number,
                title: pr.title,
                state: pr.state,
                head_ref: pr.head_ref,
                base_ref: pr.base_ref,
                url: pr.url,
                is_draft: pr.is_draft,
                ci_status: pr.ci_status,
                created_at: pr.created_at,
                updated_at: pr.updated_at,
                author: pr.head_owner,
            })
            .collect())
    }

    fn list_pipelines(&self, repo: &ForgeRepoRef) -> Result<Vec<ForgePipelineRun>, CommandError> {
        let gh_ref = Self::to_github_ref(repo);
        let (runs, _) = crate::github::list_workflow_runs(&gh_ref)?;
        Ok(runs
            .into_iter()
            .map(|r| ForgePipelineRun {
                id: r.id,
                name: r.name,
                status: r.status,
                conclusion: r.conclusion,
                branch: r.head_branch,
                sha: r.head_sha,
                url: r.url,
                created_at: r.created_at,
                updated_at: r.updated_at,
            })
            .collect())
    }

    fn list_issues(&self, repo: &ForgeRepoRef) -> Result<Vec<ForgeIssue>, CommandError> {
        let gh_ref = Self::to_github_ref(repo);
        let (issues, _) = crate::github::list_issues(&gh_ref)?;
        Ok(issues
            .into_iter()
            .map(|i| ForgeIssue {
                number: i.number,
                title: i.title,
                state: i.state,
                url: i.url,
                labels: i.labels,
                updated_at: i.updated_at,
                author: i.author,
            })
            .collect())
    }

    fn post_note(
        &self,
        _repo: &ForgeRepoRef,
        _pr_number: u64,
        _body: &str,
    ) -> Result<ForgeNoteReceipt, CommandError> {
        Err(CommandError::plain(
            "Use pull request review comment actions for GitHub pull requests.",
        ))
    }

    fn load_context(&self, repo_path: &str, _repo: &ForgeRepoRef) -> GitHubContext {
        load_github_context(repo_path)
    }

    fn load_runs(&self, repo_path: &str, _repo: &ForgeRepoRef) -> GitHubRunsReport {
        load_workflow_runs_report(repo_path)
    }

    fn load_workflows(&self, repo_path: &str, _repo: &ForgeRepoRef) -> WorkflowsReport {
        load_workflows_report(repo_path)
    }

    fn view_pull_request(
        &self,
        repo_path: &str,
        _repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDetail, CommandError> {
        view_pull_request(repo_path, number)
    }

    fn fetch_pull_request_diff(
        &self,
        repo_path: &str,
        _repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDiff, CommandError> {
        fetch_pull_request_diff(repo_path, number)
    }

    fn pr_action_gate_argv(
        &self,
        repo: &ForgeRepoRef,
        action: &PrAction,
        head_branch: Option<&str>,
    ) -> Result<Vec<String>, CommandError> {
        let gh_ref = Self::to_github_ref(repo);
        pr_action_argv(&gh_ref, action, head_branch)
    }

    fn run_pr_action(
        &self,
        repo_path: &str,
        _repo: &ForgeRepoRef,
        _action: &PrAction,
        _head_branch: Option<&str>,
        gate_argv: &[String],
    ) -> Result<String, CommandError> {
        run_pr_action(repo_path, gate_argv)
    }

    fn checkout_pr_gate_argv(
        &self,
        repo: &ForgeRepoRef,
        _remote_name: &str,
        number: u64,
    ) -> Result<Vec<String>, CommandError> {
        let gh_ref = Self::to_github_ref(repo);
        pr_checkout_argv(&gh_ref, number).map_err(CommandError::from)
    }

    fn checkout_pr(
        &self,
        repo_path: &str,
        repo: &ForgeRepoRef,
        _remote_name: &str,
        number: u64,
    ) -> Result<String, CommandError> {
        let gh_ref = Self::to_github_ref(repo);
        checkout_pull_request(repo_path, &gh_ref, number)
    }

    fn create_issue_gate_argv(
        &self,
        repo: &ForgeRepoRef,
        title: &str,
        body: &str,
        labels: &[String],
    ) -> Result<Vec<String>, CommandError> {
        validate_issue_payload(title, body, labels)?;
        let gh_ref = Self::to_github_ref(repo);
        Ok(issue_create_argv(
            &gh_ref,
            title,
            IssueBody::Inline(body),
            labels,
        ))
    }

    fn create_issue(
        &self,
        repo_path: &str,
        repo: &ForgeRepoRef,
        title: &str,
        body: &str,
        labels: &[String],
    ) -> Result<String, CommandError> {
        let gh_ref = Self::to_github_ref(repo);
        create_issue(repo_path, &gh_ref, title, body, labels)
    }

    fn trigger_pipeline_gate_argv(
        &self,
        repo: &ForgeRepoRef,
        workflow: &str,
        git_ref: &str,
    ) -> Result<Vec<String>, CommandError> {
        let gh_ref = Self::to_github_ref(repo);
        trigger_workflow_argv(&gh_ref, workflow, git_ref)
    }

    fn trigger_pipeline(
        &self,
        repo_path: &str,
        repo: &ForgeRepoRef,
        workflow: &str,
        git_ref: &str,
    ) -> Result<String, CommandError> {
        let gh_ref = Self::to_github_ref(repo);
        trigger_workflow(repo_path, &gh_ref, workflow, git_ref)
    }

    fn rerun_pipeline_gate_argv(
        &self,
        repo: &ForgeRepoRef,
        run_id: u64,
    ) -> Result<Vec<String>, CommandError> {
        let gh_ref = Self::to_github_ref(repo);
        rerun_run_argv(&gh_ref, run_id).map_err(CommandError::from)
    }

    fn rerun_pipeline(
        &self,
        repo_path: &str,
        repo: &ForgeRepoRef,
        run_id: u64,
    ) -> Result<String, CommandError> {
        let gh_ref = Self::to_github_ref(repo);
        rerun_workflow_run(repo_path, &gh_ref, run_id)
    }

    fn cancel_pipeline_gate_argv(
        &self,
        repo: &ForgeRepoRef,
        run_id: u64,
    ) -> Result<Vec<String>, CommandError> {
        let gh_ref = Self::to_github_ref(repo);
        cancel_run_argv(&gh_ref, run_id).map_err(CommandError::from)
    }

    fn cancel_pipeline(
        &self,
        repo_path: &str,
        repo: &ForgeRepoRef,
        run_id: u64,
    ) -> Result<String, CommandError> {
        let gh_ref = Self::to_github_ref(repo);
        cancel_workflow_run(repo_path, &gh_ref, run_id)
    }
}
