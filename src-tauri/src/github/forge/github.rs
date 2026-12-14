//! GitHub [`ForgeProvider`] adapter over `gh` CLI helpers in `github/mod.rs` and `github/actions.rs`.
//!
//! All subprocess invocations route through `github::run_gh` (`LockedSpawn`) with bounded
//! payloads, 64 KiB body pagination, and 256 KiB failed-log tail caps.

use super::{
    ForgeBodyPage, ForgeCheckLog, ForgeCheckRun, ForgeIssue, ForgeKind, ForgeNoteReceipt,
    ForgePipelineRun, ForgePrDetail, ForgeProvider, ForgePullRequest, ForgeRepoRef,
};
use crate::engine::git_cli::validate_repo;
use crate::github::{
    actions, list_issues, list_pull_requests, list_workflow_runs, parse_pr_body_page,
    parse_pr_view_forge, pr_view_leading_args, run_gh, GitHubRepoRef,
};
use crate::ipc_error::CommandError;
use std::path::PathBuf;
use std::time::Duration;

/// GitHub CLI-backed [`ForgeProvider`] implementation.
#[derive(Debug, Default, Clone)]
pub struct GitHubProvider {
    repo_path: Option<String>,
}

impl GitHubProvider {
    pub fn new(repo_path: Option<String>) -> Self {
        Self { repo_path }
    }

    fn to_github_remote(repo: &ForgeRepoRef) -> GitHubRepoRef {
        GitHubRepoRef {
            host: repo.host.clone(),
            owner: repo.owner.clone(),
            name: repo.name.clone(),
        }
    }

    fn validated_cwd(&self) -> Result<Option<PathBuf>, CommandError> {
        match self.repo_path.as_deref() {
            Some(path) if !path.trim().is_empty() => Ok(Some(validate_repo(path)?)),
            _ => Ok(None),
        }
    }
}

impl ForgeProvider for GitHubProvider {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitHub
    }

    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<Vec<ForgePullRequest>, CommandError> {
        let remote = Self::to_github_remote(repo);
        let (prs, _) = list_pull_requests(&remote)?;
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
                author: if !pr.author.is_empty() {
                    pr.author
                } else {
                    pr.head_owner
                },
                labels: pr.labels,
                review_decision: pr.review_decision,
                first_review_at: pr.first_review_at,
                additions: pr.additions,
                deletions: pr.deletions,
                changed_files: pr.changed_files,
                check_summary: pr.check_summary,
            })
            .collect())
    }

    fn list_pipelines(&self, repo: &ForgeRepoRef) -> Result<Vec<ForgePipelineRun>, CommandError> {
        let remote = Self::to_github_remote(repo);
        let (runs, _) = list_workflow_runs(&remote)?;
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
        let remote = Self::to_github_remote(repo);
        let (issues, _) = list_issues(&remote)?;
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
            "Use GitHub CLI review actions for GitHub pull requests.",
        ))
    }

    fn get_pr_detail(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
    ) -> Result<ForgePrDetail, CommandError> {
        if pr_number == 0 {
            return Err("Invalid pull request number".into());
        }
        let remote = Self::to_github_remote(repo);
        let cwd = self.validated_cwd()?;
        let num = pr_number.to_string();
        let stdout = run_gh(
            &remote,
            &pr_view_leading_args(&num),
            Duration::from_secs(45),
            cwd.as_deref(),
        )?;
        parse_pr_view_forge(&stdout).map_err(CommandError::from)
    }

    fn get_pr_body_page(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        offset: usize,
    ) -> Result<ForgeBodyPage, CommandError> {
        if pr_number == 0 {
            return Err("Invalid pull request number".into());
        }
        let remote = Self::to_github_remote(repo);
        let cwd = self.validated_cwd()?;
        let num = pr_number.to_string();
        let stdout = run_gh(
            &remote,
            &["pr", "view", &num, "--json", "body"],
            Duration::from_secs(30),
            cwd.as_deref(),
        )?;
        parse_pr_body_page(&stdout, offset).map_err(CommandError::from)
    }

    fn list_pr_checks(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
    ) -> Result<Vec<ForgeCheckRun>, CommandError> {
        let detail = self.get_pr_detail(repo, pr_number)?;
        Ok(detail.checks)
    }

    fn get_check_log(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        check_id: &str,
    ) -> Result<ForgeCheckLog, CommandError> {
        let checks = self.list_pr_checks(repo, pr_number)?;
        let matched = checks
            .iter()
            .find(|c| c.id == check_id || c.job_id.as_deref() == Some(check_id));

        let Some(check) = matched else {
            return Ok(ForgeCheckLog {
                check_id: check_id.to_string(),
                available: false,
                log: String::new(),
                truncated: false,
                unavailable_reason: Some(format!(
                    "Check '{check_id}' was not found on PR #{pr_number}."
                )),
                web_url: None,
            });
        };

        let Some(run_id) = check.run_id else {
            return Ok(ForgeCheckLog {
                check_id: check.id.clone(),
                available: false,
                log: String::new(),
                truncated: false,
                unavailable_reason: Some(
                    "External commit statuses do not expose GitHub Actions logs; open the check link in a browser."
                        .to_string(),
                ),
                web_url: (!check.url.is_empty()).then(|| check.url.clone()),
            });
        };

        let remote = Self::to_github_remote(repo);
        let cwd = self.validated_cwd()?;
        match actions::fetch_run_failed_log(
            &remote,
            run_id,
            check.job_id.as_deref(),
            cwd.as_deref(),
        ) {
            Ok((log, truncated)) => Ok(ForgeCheckLog {
                check_id: check.id.clone(),
                available: true,
                log,
                truncated,
                unavailable_reason: None,
                web_url: (!check.url.is_empty()).then(|| check.url.clone()),
            }),
            Err(err) => Ok(ForgeCheckLog {
                check_id: check.id.clone(),
                available: false,
                log: String::new(),
                truncated: false,
                unavailable_reason: Some(err.into_message()),
                web_url: (!check.url.is_empty()).then(|| check.url.clone()),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::github::{extract_github_actions_ids, parse_pr_view_forge};

    #[test]
    fn extracts_actions_run_and_job_ids_from_details_url() {
        let (run, job) = extract_github_actions_ids(
            "https://github.com/acme/app/actions/runs/987654/job/1234567",
        );
        assert_eq!(run, Some(987654));
        assert_eq!(job.as_deref(), Some("1234567"));

        let (run_only, job_none) =
            extract_github_actions_ids("https://github.com/acme/app/actions/runs/42");
        assert_eq!(run_only, Some(42));
        assert_eq!(job_none, None);

        let (ext_run, ext_job) = extract_github_actions_ids("https://ci.example.com/builds/99");
        assert_eq!(ext_run, None);
        assert_eq!(ext_job, None);
    }

    #[test]
    fn parses_enriched_gh_pr_view_into_forge_pr_detail() {
        let json = br#"{
            "number": 88,
            "title": "feat: unify forge detail",
            "state": "OPEN",
            "url": "https://github.com/acme/app/pull/88",
            "isDraft": false,
            "author": {"login": "ada"},
            "headRefName": "feat/unify",
            "baseRefName": "main",
            "headRefOid": "abcdef123456",
            "body": "Full PR description",
            "additions": 42,
            "deletions": 7,
            "changedFiles": 2,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "reviewDecision": "APPROVED",
            "labels": [{"name": "enhancement"}, {"name": "ci"}],
            "statusCheckRollup": [
                {
                    "name": "rust-test",
                    "status": "COMPLETED",
                    "conclusion": "FAILURE",
                    "detailsUrl": "https://github.com/acme/app/actions/runs/555/job/777"
                },
                {
                    "name": "lint",
                    "status": "COMPLETED",
                    "conclusion": "SUCCESS",
                    "detailsUrl": "https://github.com/acme/app/actions/runs/555/job/778"
                }
            ],
            "comments": [
                {
                    "id": "IC_1",
                    "author": {"login": "grace"},
                    "body": "Looks promising!",
                    "createdAt": "2026-03-01T10:00:00Z",
                    "url": "https://github.com/acme/app/pull/88#issuecomment-1"
                }
            ],
            "reviews": [
                {
                    "id": "PRR_1",
                    "author": {"login": "linus"},
                    "body": "Ship it",
                    "submittedAt": "2026-03-01T11:00:00Z",
                    "state": "APPROVED",
                    "url": "https://github.com/acme/app/pull/88#pullrequestreview-1"
                }
            ],
            "files": [
                {"path": "src/lib.rs", "additions": 30, "deletions": 5, "changeType": "MODIFIED"},
                {"path": "src/new.rs", "additions": 12, "deletions": 2, "changeType": "ADDED"}
            ]
        }"#;

        let detail = parse_pr_view_forge(json).unwrap();
        assert_eq!(detail.number, 88);
        assert_eq!(detail.author, "ada");
        assert_eq!(detail.labels, vec!["enhancement", "ci"]);
        assert_eq!(detail.ci_status, "failure");
        assert_eq!(detail.check_summary.total, 2);
        assert_eq!(detail.check_summary.failed, 1);
        assert_eq!(detail.check_summary.passed, 1);
        assert_eq!(detail.checks[0].run_id, Some(555));
        assert_eq!(detail.checks[0].job_id.as_deref(), Some("777"));
        assert!(detail.checks[0].log_available);
        assert_eq!(detail.conversation.len(), 2);
        assert_eq!(detail.conversation[0].kind, "comment");
        assert_eq!(detail.conversation[1].kind, "review");
        assert_eq!(detail.conversation[1].state, "APPROVED");
        assert_eq!(detail.files.len(), 2);
        assert_eq!(detail.files[0].path, "src/lib.rs");
        assert_eq!(detail.files[1].status, "added");
    }
}
