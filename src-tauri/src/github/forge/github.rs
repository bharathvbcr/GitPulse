//! GitHub [`ForgeProvider`] wrapping the existing `gh` CLI implementation so
//! GitHub, GitLab, and Bitbucket share a single capability-aware dispatch layer.

use super::{
    ForgeIssue, ForgeKind, ForgeNoteReceipt, ForgePipelineRun, ForgeProvider, ForgePullRequest,
    ForgeRepoRef,
};
use crate::github::{
    actions, create_issue, fetch_pull_request_diff, load_github_context, pr_action_argv,
    run_pr_action, view_pull_request, GitHubRepoRef, PrAction, PrMergeMethod, PrReviewVerdict,
    PullRequestDetail, PullRequestDiff,
};
use crate::ipc_error::CommandError;

/// GitHub CLI-backed [`ForgeProvider`] delegating to the existing `gh` workflows.
#[derive(Debug, Clone)]
pub struct GitHubProvider {
    repo_path: String,
}

impl GitHubProvider {
    pub fn new(repo_path: impl Into<String>) -> Self {
        Self {
            repo_path: repo_path.into(),
        }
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

    fn list_pull_requests(
        &self,
        _repo: &ForgeRepoRef,
    ) -> Result<Vec<ForgePullRequest>, CommandError> {
        let ctx = load_github_context(&self.repo_path);
        if let Some(err) = ctx.prs_error.or(ctx.error) {
            return Err(CommandError::plain(err));
        }
        Ok(ctx
            .pull_requests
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

    fn list_pipelines(&self, _repo: &ForgeRepoRef) -> Result<Vec<ForgePipelineRun>, CommandError> {
        let report = crate::github::load_workflow_runs_report(&self.repo_path);
        if !report.checked {
            return Err(CommandError::plain(
                report
                    .error
                    .unwrap_or_else(|| "GitHub workflow runs unavailable".to_string()),
            ));
        }
        Ok(report
            .runs
            .into_iter()
            .map(|run| ForgePipelineRun {
                id: run.id,
                name: run.name,
                status: run.status,
                conclusion: run.conclusion,
                branch: run.head_branch,
                sha: run.head_sha,
                url: run.url,
                created_at: run.created_at,
                updated_at: run.updated_at,
            })
            .collect())
    }

    fn list_issues(&self, _repo: &ForgeRepoRef) -> Result<Vec<ForgeIssue>, CommandError> {
        let ctx = load_github_context(&self.repo_path);
        if let Some(err) = ctx.issues_error.or(ctx.error) {
            return Err(CommandError::plain(err));
        }
        Ok(ctx
            .issues
            .into_iter()
            .map(|issue| ForgeIssue {
                number: issue.number,
                title: issue.title,
                state: issue.state,
                url: issue.url,
                labels: issue.labels,
                updated_at: issue.updated_at,
                author: issue.author,
            })
            .collect())
    }

    fn post_note(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        body: &str,
    ) -> Result<ForgeNoteReceipt, CommandError> {
        let output = self.review_pull_request(repo, pr_number, PrReviewVerdict::Comment, body)?;
        Ok(ForgeNoteReceipt {
            id: pr_number.to_string(),
            url: Some(format!("{}/pull/{pr_number}", repo.html_url())),
            body: if output.is_empty() {
                body.trim().to_string()
            } else {
                output
            },
        })
    }

    fn view_pull_request(
        &self,
        _repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDetail, CommandError> {
        view_pull_request(&self.repo_path, number)
    }

    fn fetch_pull_request_diff(
        &self,
        _repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDiff, CommandError> {
        fetch_pull_request_diff(&self.repo_path, number)
    }

    fn create_pull_request(
        &self,
        repo: &ForgeRepoRef,
        title: &str,
        body: &str,
        head_branch: &str,
        base_branch: &str,
        draft: bool,
    ) -> Result<String, CommandError> {
        let gh_remote = Self::to_github_ref(repo);
        let action = PrAction::Create {
            title: title.to_string(),
            body: body.to_string(),
            base: base_branch.to_string(),
            draft,
        };
        let argv = pr_action_argv(&gh_remote, &action, Some(head_branch))?;
        run_pr_action(&self.repo_path, &argv)
    }

    fn review_pull_request(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
        verdict: PrReviewVerdict,
        body: &str,
    ) -> Result<String, CommandError> {
        let gh_remote = Self::to_github_ref(repo);
        let action = PrAction::Review {
            number,
            verdict,
            body: body.to_string(),
        };
        let argv = pr_action_argv(&gh_remote, &action, None)?;
        run_pr_action(&self.repo_path, &argv)
    }

    fn merge_pull_request(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
        method: PrMergeMethod,
        delete_branch: bool,
        head_oid: &str,
    ) -> Result<String, CommandError> {
        let gh_remote = Self::to_github_ref(repo);
        let action = PrAction::Merge {
            number,
            method,
            delete_branch,
            head_oid: head_oid.to_string(),
        };
        let argv = pr_action_argv(&gh_remote, &action, None)?;
        run_pr_action(&self.repo_path, &argv)
    }

    fn create_issue(
        &self,
        repo: &ForgeRepoRef,
        title: &str,
        body: &str,
        labels: &[String],
    ) -> Result<String, CommandError> {
        let gh_remote = Self::to_github_ref(repo);
        create_issue(&self.repo_path, &gh_remote, title, body, labels)
    }

    fn trigger_pipeline(
        &self,
        repo: &ForgeRepoRef,
        git_ref: &str,
        workflow: Option<&str>,
    ) -> Result<String, CommandError> {
        let selector = workflow
            .map(str::trim)
            .filter(|w| !w.is_empty())
            .ok_or_else(|| {
                CommandError::plain("Triggering a GitHub Actions workflow requires a workflow path")
            })?;
        let gh_remote = Self::to_github_ref(repo);
        actions::trigger_workflow(&self.repo_path, &gh_remote, selector, git_ref)
    }

    fn rerun_pipeline(&self, repo: &ForgeRepoRef, run_id: u64) -> Result<String, CommandError> {
        let gh_remote = Self::to_github_ref(repo);
        actions::rerun_workflow_run(&self.repo_path, &gh_remote, run_id)
    }

    fn cancel_pipeline(&self, repo: &ForgeRepoRef, run_id: u64) -> Result<String, CommandError> {
        let gh_remote = Self::to_github_ref(repo);
        actions::cancel_workflow_run(&self.repo_path, &gh_remote, run_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_provider_reports_full_capabilities_and_converts_ref() {
        let provider = GitHubProvider::new("/tmp/repo");
        assert_eq!(provider.kind(), ForgeKind::GitHub);
        let caps = provider.capabilities();
        assert!(caps.can_create_pr);
        assert!(caps.can_request_changes);
        assert!(caps.supports_rebase_merge);
        assert!(caps.supports_workflows_list);
        assert!(caps.supports_releases);
        assert!(caps.supports_security_alerts);

        let forge_ref = ForgeRepoRef {
            kind: ForgeKind::GitHub,
            host: "github.com".to_string(),
            owner: "acme".to_string(),
            name: "waylode".to_string(),
            full_path: "acme/waylode".to_string(),
        };
        let gh_ref = GitHubProvider::to_github_ref(&forge_ref);
        assert_eq!(gh_ref.slug(), "acme/waylode");
        assert_eq!(gh_ref.host, "github.com");
    }
}
