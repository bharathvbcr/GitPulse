//! [`ForgeAdapter`] implementation backed by the local GitHub CLI (`gh`),
//! wrapping `src-tauri/src/github/mod.rs` and `src-tauri/src/github/actions.rs`.
//!
//! Every mutating `gh` or `git` invocation builds its exact argv once, judges
//! that exact argv through [`crate::harness::guard_command`], and executes it.

use super::{
    execute_guarded_git_push, CreatePrRequest, ForgeAdapter, ForgeAdapterKind, ForgeCapabilities,
    ForgeCiStatus, GuardedForgeResult,
};
use crate::github::{
    actions, discover_github_remote, load_github_context, load_workflow_runs_report,
    pr_action_argv, run_pr_action, view_pull_request, PrAction, PrMergeMethod, PrReviewVerdict,
    PullRequestDetail, PullRequestInfo,
};
use crate::ipc_error::CommandError;

#[derive(Debug, Default, Clone, Copy)]
pub struct GitHubCliAdapter;

impl GitHubCliAdapter {
    pub fn new() -> Self {
        Self
    }

    /// True when `repo_path` has a configured GitHub remote and the `gh` binary
    /// is reachable.
    pub fn is_available_for(repo_path: &str) -> bool {
        let Ok(Some(_)) = discover_github_remote(repo_path) else {
            return false;
        };
        let report = actions::load_workflows_report(repo_path);
        report.cli_present
    }

    fn execute_pr_action(
        &self,
        repo_path: &str,
        action: &PrAction,
        head_branch: Option<&str>,
    ) -> Result<GuardedForgeResult<String>, CommandError> {
        let remote = discover_github_remote(repo_path)?
            .ok_or_else(|| CommandError::plain("No GitHub remote configured"))?;
        let argv = pr_action_argv(&remote, action, head_branch)?;
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let policy =
            crate::harness::guard_command(repo_path, &refs).map_err(CommandError::plain)?;
        let output = run_pr_action(repo_path, &argv)?;
        Ok(GuardedForgeResult {
            policy,
            argv,
            output,
        })
    }

    /// Executes a PR action whose exact argv was already approved by the
    /// command-layer harness gate (`guard`). Used by `cmd_github_pr_action`
    /// so the policy verdict is recorded once without bypassing the adapter.
    pub fn execute_preguarded_action(
        &self,
        repo_path: &str,
        argv: &[String],
    ) -> Result<String, CommandError> {
        run_pr_action(repo_path, argv)
    }
}

impl ForgeAdapter for GitHubCliAdapter {
    fn adapter_kind(&self) -> ForgeAdapterKind {
        ForgeAdapterKind::GitHubCli
    }

    fn capabilities(&self) -> ForgeCapabilities {
        ForgeCapabilities {
            pull_requests: true,
            ci_status: true,
            review: true,
            merge: true,
            push: true,
        }
    }

    fn list_pull_requests(&self, repo_path: &str) -> Result<Vec<PullRequestInfo>, CommandError> {
        let ctx = load_github_context(repo_path);
        if !ctx.available {
            return Err(CommandError::plain(
                ctx.error
                    .unwrap_or_else(|| "GitHub context unavailable".to_string()),
            ));
        }
        if let Some(prs_err) = ctx.prs_error {
            return Err(CommandError::plain(prs_err));
        }
        Ok(ctx.pull_requests)
    }

    fn inspect_pull_request(
        &self,
        repo_path: &str,
        number: u64,
    ) -> Result<PullRequestDetail, CommandError> {
        view_pull_request(repo_path, number)
    }

    fn create_pull_request(
        &self,
        repo_path: &str,
        req: &CreatePrRequest,
    ) -> Result<GuardedForgeResult<String>, CommandError> {
        let action = PrAction::Create {
            title: req.title.clone(),
            body: req.body.clone(),
            base: req.base.clone(),
            draft: req.draft,
        };
        self.execute_pr_action(repo_path, &action, Some(req.head.as_str()))
    }

    fn retarget_pull_request_base(
        &self,
        repo_path: &str,
        number: u64,
        new_base: &str,
    ) -> Result<GuardedForgeResult<String>, CommandError> {
        let action = PrAction::UpdateBase {
            number,
            base: new_base.to_string(),
        };
        self.execute_pr_action(repo_path, &action, None)
    }

    fn review_pull_request(
        &self,
        repo_path: &str,
        number: u64,
        verdict: PrReviewVerdict,
        body: &str,
    ) -> Result<GuardedForgeResult<String>, CommandError> {
        let action = PrAction::Review {
            number,
            verdict,
            body: body.to_string(),
        };
        self.execute_pr_action(repo_path, &action, None)
    }

    fn merge_pull_request(
        &self,
        repo_path: &str,
        number: u64,
        method: PrMergeMethod,
        delete_branch: bool,
        head_oid: &str,
    ) -> Result<GuardedForgeResult<String>, CommandError> {
        let action = PrAction::Merge {
            number,
            method,
            delete_branch,
            head_oid: head_oid.to_string(),
        };
        self.execute_pr_action(repo_path, &action, None)
    }

    fn ci_status(
        &self,
        repo_path: &str,
        branch: Option<&str>,
    ) -> Result<ForgeCiStatus, CommandError> {
        let runs_report = load_workflow_runs_report(repo_path);
        let workflows_report = actions::load_workflows_report(repo_path);
        let filtered_runs: Vec<_> = match branch {
            Some(b) => runs_report
                .runs
                .into_iter()
                .filter(|r| r.head_branch == b)
                .collect(),
            None => runs_report.runs,
        };

        let overall = if !runs_report.checked {
            "unavailable".to_string()
        } else if filtered_runs.is_empty() {
            "none".to_string()
        } else if filtered_runs
            .iter()
            .any(|r| r.conclusion.eq_ignore_ascii_case("failure"))
        {
            "failing".to_string()
        } else if filtered_runs
            .iter()
            .any(|r| !r.status.eq_ignore_ascii_case("completed"))
        {
            "pending".to_string()
        } else {
            "passing".to_string()
        };

        Ok(ForgeCiStatus {
            adapter: ForgeAdapterKind::GitHubCli,
            available: runs_report.available,
            checked: runs_report.checked,
            branch: branch.map(String::from),
            overall,
            runs: filtered_runs,
            workflows_count: workflows_report.workflows.len(),
            error: runs_report.error,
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
