//! GitLab REST v4 provider (Merge Requests, Pipelines, Issues, Note posting).
//!
//! Uses SSRF-validated HTTPS endpoints and OS Keychain (`com.gitpulse.desktop.forge.gitlab`)
//! with `GITLAB_TOKEN` / `GL_TOKEN` environment fallback. Zero proxy/relay coupling.

use super::{
    checkout_pr_via_git, forge_http_request, lookup_forge_token, rest_create_issue_gate_argv,
    rest_pr_action_gate_argv, validate_https_api_base, ForgeCapabilities, ForgeIssue, ForgeKind,
    ForgeNoteReceipt, ForgePipelineRun, ForgeProvider, ForgePullRequest, ForgeRepoRef,
};
use crate::engine::git_writer::validate_ref_name;
use crate::github::actions::{WorkflowInfo, WorkflowsReport};
use crate::github::{
    parse_pr_diff, PrAction, PrMergeMethod, PrReviewVerdict, PullRequestDetail, PullRequestDiff,
};
use crate::ipc_error::CommandError;
use http::Method;
use serde::Deserialize;
use url::Url;

pub const GITLAB_KEYCHAIN_SERVICE: &str = "com.gitpulse.desktop.forge.gitlab";
const GITLAB_TOKEN_ENVS: &[&str] = &["GITLAB_TOKEN", "GL_TOKEN"];

/// GitLab REST v4 [`ForgeProvider`] implementation supporting gitlab.com and self-hosted GitLab.
#[derive(Debug, Default, Clone)]
pub struct GitLabProvider;

impl GitLabProvider {
    pub fn new() -> Self {
        Self
    }

    /// URL-encodes a GitLab project path (`group/subgroup/repo` -> `group%2Fsubgroup%2Frepo`).
    pub fn encode_project_path(full_path: &str) -> String {
        let mut out = String::with_capacity(full_path.len() + 8);
        for b in full_path.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    out.push(b as char);
                }
                _ => {
                    use std::fmt::Write;
                    let _ = write!(&mut out, "%{b:02X}");
                }
            }
        }
        out
    }

    /// Builds an SSRF-validated GitLab REST v4 URL for a project endpoint.
    pub fn project_endpoint(repo: &ForgeRepoRef, suffix: &str) -> Result<Url, CommandError> {
        let encoded = Self::encode_project_path(&repo.full_path);
        let raw = format!("https://{}/api/v4/projects/{encoded}/{suffix}", repo.host);
        validate_https_api_base(&raw)
    }

    fn auth_token(host: &str) -> Option<zeroize::Zeroizing<String>> {
        lookup_forge_token(GITLAB_KEYCHAIN_SERVICE, host, GITLAB_TOKEN_ENVS)
    }

    fn require_token(host: &str, action: &str) -> Result<zeroize::Zeroizing<String>, CommandError> {
        Self::auth_token(host).ok_or_else(|| {
            CommandError::from(format!(
                "{action} on {host} requires a token in Keychain or GITLAB_TOKEN"
            ))
        })
    }

    fn mutate_json(
        &self,
        method: Method,
        repo: &ForgeRepoRef,
        suffix: &str,
        action: &str,
        payload: Option<&serde_json::Value>,
    ) -> Result<Vec<u8>, CommandError> {
        let token = Self::require_token(&repo.host, action)?;
        let url = Self::project_endpoint(repo, suffix)?;
        let headers = [("PRIVATE-TOKEN", token.as_str(), true)];
        let resp = forge_http_request(method, url, &headers, payload)?;
        if resp.status == 401 || resp.status == 403 {
            return Err(CommandError::from(format!(
                "GitLab authentication failed for {} (HTTP {}). Check your token in Keychain or GITLAB_TOKEN.",
                repo.host, resp.status
            )));
        }
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "GitLab {action} failed with HTTP {}",
                resp.status
            )));
        }
        Ok(resp.body)
    }

    fn get_json(&self, repo: &ForgeRepoRef, suffix: &str) -> Result<Vec<u8>, CommandError> {
        let url = Self::project_endpoint(repo, suffix)?;
        let token = Self::auth_token(&repo.host);
        let mut headers = Vec::new();
        if let Some(ref tok) = token {
            headers.push(("PRIVATE-TOKEN", tok.as_str(), true));
        }
        let resp = forge_http_request(Method::GET, url, &headers, None)?;
        if resp.status == 401 || resp.status == 403 {
            return Err(CommandError::from(format!(
                "GitLab authentication required for {} (HTTP {}). Store a token in Keychain or set GITLAB_TOKEN.",
                repo.host, resp.status
            )));
        }
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "GitLab API returned HTTP {} for {}",
                resp.status, repo.full_path
            )));
        }
        Ok(resp.body)
    }
}

impl ForgeProvider for GitLabProvider {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitLab
    }

    fn capabilities(&self) -> ForgeCapabilities {
        ForgeCapabilities::gitlab()
    }

    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<Vec<ForgePullRequest>, CommandError> {
        let body = self.get_json(repo, "merge_requests?state=opened&per_page=30")?;
        parse_gitlab_mrs(&body)
    }

    fn list_pipelines(&self, repo: &ForgeRepoRef) -> Result<Vec<ForgePipelineRun>, CommandError> {
        let body = self.get_json(repo, "pipelines?per_page=20")?;
        parse_gitlab_pipelines(&body)
    }

    fn list_issues(&self, repo: &ForgeRepoRef) -> Result<Vec<ForgeIssue>, CommandError> {
        let body = self.get_json(repo, "issues?state=opened&per_page=30")?;
        parse_gitlab_issues(&body)
    }

    fn post_note(
        &self,
        repo: &ForgeRepoRef,
        mr_iid: u64,
        body: &str,
    ) -> Result<ForgeNoteReceipt, CommandError> {
        let trimmed = body.trim();
        if trimmed.is_empty() {
            return Err(CommandError::from("GitLab note body cannot be empty"));
        }
        let payload = serde_json::json!({ "body": trimmed });
        let bytes = self.mutate_json(
            Method::POST,
            repo,
            &format!("merge_requests/{mr_iid}/notes"),
            "note post",
            Some(&payload),
        )?;
        parse_gitlab_note(&bytes)
    }

    fn load_workflows(&self, _repo_path: &str, _repo: &ForgeRepoRef) -> WorkflowsReport {
        WorkflowsReport {
            available: true,
            cli_present: true,
            workflows: vec![WorkflowInfo {
                id: 1,
                name: "GitLab CI/CD Pipeline".to_string(),
                path: ".gitlab-ci.yml".to_string(),
                state: "active".to_string(),
            }],
            truncated: false,
            error: None,
        }
    }

    fn view_pull_request(
        &self,
        _repo_path: &str,
        repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDetail, CommandError> {
        if number == 0 {
            return Err("Invalid merge request number".into());
        }
        let body = self.get_json(repo, &format!("merge_requests/{number}"))?;
        parse_gitlab_mr_detail(&body)
    }

    fn fetch_pull_request_diff(
        &self,
        _repo_path: &str,
        repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDiff, CommandError> {
        if number == 0 {
            return Err("Invalid merge request number".into());
        }
        let body = self.get_json(repo, &format!("merge_requests/{number}/diffs?per_page=100"))?;
        parse_gitlab_mr_diffs(number, &body)
    }

    fn pr_action_gate_argv(
        &self,
        repo: &ForgeRepoRef,
        action: &PrAction,
        head_branch: Option<&str>,
    ) -> Result<Vec<String>, CommandError> {
        rest_pr_action_gate_argv("gitlab", repo, action, head_branch)
    }

    fn run_pr_action(
        &self,
        _repo_path: &str,
        repo: &ForgeRepoRef,
        action: &PrAction,
        head_branch: Option<&str>,
        _gate_argv: &[String],
    ) -> Result<String, CommandError> {
        match action {
            PrAction::Create {
                title,
                body,
                base,
                draft,
            } => {
                let head = head_branch
                    .ok_or("A merge request is opened from a branch; HEAD is detached")?;
                let effective_title = if *draft && !title.trim().starts_with("Draft:") {
                    format!("Draft: {}", title.trim())
                } else {
                    title.trim().to_string()
                };
                let payload = serde_json::json!({
                    "source_branch": head,
                    "target_branch": base,
                    "title": effective_title,
                    "description": body,
                });
                let bytes = self.mutate_json(
                    Method::POST,
                    repo,
                    "merge_requests",
                    "merge request creation",
                    Some(&payload),
                )?;
                let created: GitLabMrRaw = serde_json::from_slice(&bytes)
                    .map_err(|e| CommandError::from(format!("Invalid GitLab MR JSON: {e}")))?;
                Ok(if created.web_url.is_empty() {
                    format!("Opened Merge Request !{}", created.iid)
                } else {
                    created.web_url
                })
            }
            PrAction::Review {
                number,
                verdict,
                body,
            } => match verdict {
                PrReviewVerdict::Approve => {
                    self.mutate_json(
                        Method::POST,
                        repo,
                        &format!("merge_requests/{number}/approve"),
                        "merge request approval",
                        None,
                    )?;
                    if !body.trim().is_empty() {
                        let _ = self.post_note(repo, *number, body)?;
                    }
                    Ok(format!("Approved Merge Request !{number}"))
                }
                PrReviewVerdict::RequestChanges | PrReviewVerdict::Comment => {
                    let note_body = if matches!(verdict, PrReviewVerdict::RequestChanges) {
                        format!("Changes requested:\n\n{}", body.trim())
                    } else {
                        body.trim().to_string()
                    };
                    let receipt = self.post_note(repo, *number, &note_body)?;
                    Ok(format!(
                        "Posted review note #{} on Merge Request !{number}",
                        receipt.id
                    ))
                }
            },
            PrAction::Merge {
                number,
                method,
                delete_branch,
                head_oid,
            } => {
                let mut payload = serde_json::json!({
                    "squash": matches!(method, PrMergeMethod::Squash),
                    "should_remove_source_branch": *delete_branch,
                });
                if !head_oid.is_empty() {
                    payload["sha"] = serde_json::Value::String(head_oid.clone());
                }
                self.mutate_json(
                    Method::PUT,
                    repo,
                    &format!("merge_requests/{number}/merge"),
                    "merge request merge",
                    Some(&payload),
                )?;
                Ok(format!("Merged Merge Request !{number}"))
            }
        }
    }

    fn checkout_pr_gate_argv(
        &self,
        _repo: &ForgeRepoRef,
        remote_name: &str,
        number: u64,
    ) -> Result<Vec<String>, CommandError> {
        if number == 0 {
            return Err("Invalid merge request number".into());
        }
        Ok(vec![
            "git".to_string(),
            "fetch".to_string(),
            "--no-tags".to_string(),
            "--".to_string(),
            remote_name.to_string(),
            format!("merge-requests/{number}/head"),
        ])
    }

    fn checkout_pr(
        &self,
        repo_path: &str,
        _repo: &ForgeRepoRef,
        remote_name: &str,
        number: u64,
    ) -> Result<String, CommandError> {
        let refspec = format!("merge-requests/{number}/head");
        checkout_pr_via_git(repo_path, remote_name, &refspec, number)
    }

    fn create_issue_gate_argv(
        &self,
        repo: &ForgeRepoRef,
        title: &str,
        body: &str,
        labels: &[String],
    ) -> Result<Vec<String>, CommandError> {
        rest_create_issue_gate_argv("gitlab", repo, title, body, labels)
    }

    fn create_issue(
        &self,
        _repo_path: &str,
        repo: &ForgeRepoRef,
        title: &str,
        body: &str,
        labels: &[String],
    ) -> Result<String, CommandError> {
        let mut payload = serde_json::json!({
            "title": title.trim(),
            "description": body,
        });
        if !labels.is_empty() {
            payload["labels"] = serde_json::Value::String(labels.join(","));
        }
        let bytes = self.mutate_json(
            Method::POST,
            repo,
            "issues",
            "issue creation",
            Some(&payload),
        )?;
        let created: GitLabIssueRaw = serde_json::from_slice(&bytes)
            .map_err(|e| CommandError::from(format!("Invalid GitLab issue JSON: {e}")))?;
        Ok(if created.web_url.is_empty() {
            format!("Created GitLab issue #{}", created.iid)
        } else {
            created.web_url
        })
    }

    fn trigger_pipeline_gate_argv(
        &self,
        repo: &ForgeRepoRef,
        _workflow: &str,
        git_ref: &str,
    ) -> Result<Vec<String>, CommandError> {
        validate_ref_name(git_ref)?;
        Ok(vec![
            "forge".to_string(),
            "gitlab".to_string(),
            "pipeline".to_string(),
            "trigger".to_string(),
            "--ref".to_string(),
            git_ref.to_string(),
            "--repo".to_string(),
            repo.slug(),
        ])
    }

    fn trigger_pipeline(
        &self,
        _repo_path: &str,
        repo: &ForgeRepoRef,
        _workflow: &str,
        git_ref: &str,
    ) -> Result<String, CommandError> {
        validate_ref_name(git_ref)?;
        let payload = serde_json::json!({ "ref": git_ref });
        let bytes = self.mutate_json(
            Method::POST,
            repo,
            "pipeline",
            "pipeline trigger",
            Some(&payload),
        )?;
        let created: GitLabPipelineRaw = serde_json::from_slice(&bytes)
            .map_err(|e| CommandError::from(format!("Invalid GitLab pipeline JSON: {e}")))?;
        Ok(format!(
            "Triggered GitLab pipeline #{} on {git_ref}",
            created.id
        ))
    }

    fn rerun_pipeline_gate_argv(
        &self,
        repo: &ForgeRepoRef,
        run_id: u64,
    ) -> Result<Vec<String>, CommandError> {
        if run_id == 0 {
            return Err("Invalid pipeline id".into());
        }
        Ok(vec![
            "forge".to_string(),
            "gitlab".to_string(),
            "pipeline".to_string(),
            "retry".to_string(),
            run_id.to_string(),
            "--repo".to_string(),
            repo.slug(),
        ])
    }

    fn rerun_pipeline(
        &self,
        _repo_path: &str,
        repo: &ForgeRepoRef,
        run_id: u64,
    ) -> Result<String, CommandError> {
        if run_id == 0 {
            return Err("Invalid pipeline id".into());
        }
        self.mutate_json(
            Method::POST,
            repo,
            &format!("pipelines/{run_id}/retry"),
            "pipeline retry",
            None,
        )?;
        Ok(format!("Retried GitLab pipeline #{run_id}"))
    }

    fn cancel_pipeline_gate_argv(
        &self,
        repo: &ForgeRepoRef,
        run_id: u64,
    ) -> Result<Vec<String>, CommandError> {
        if run_id == 0 {
            return Err("Invalid pipeline id".into());
        }
        Ok(vec![
            "forge".to_string(),
            "gitlab".to_string(),
            "pipeline".to_string(),
            "cancel".to_string(),
            run_id.to_string(),
            "--repo".to_string(),
            repo.slug(),
        ])
    }

    fn cancel_pipeline(
        &self,
        _repo_path: &str,
        repo: &ForgeRepoRef,
        run_id: u64,
    ) -> Result<String, CommandError> {
        if run_id == 0 {
            return Err("Invalid pipeline id".into());
        }
        self.mutate_json(
            Method::POST,
            repo,
            &format!("pipelines/{run_id}/cancel"),
            "pipeline cancel",
            None,
        )?;
        Ok(format!("Cancelled GitLab pipeline #{run_id}"))
    }
}

#[derive(Debug, Deserialize)]
struct GitLabUser {
    #[serde(default)]
    username: String,
}

#[derive(Debug, Deserialize)]
struct GitLabMrRaw {
    iid: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    source_branch: String,
    #[serde(default)]
    target_branch: String,
    #[serde(default)]
    web_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    work_in_progress: bool,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    author: Option<GitLabUser>,
    #[serde(default)]
    detailed_merge_status: String,
}

#[derive(Debug, Deserialize)]
struct GitLabPipelineRaw {
    id: u64,
    #[serde(default)]
    status: String,
    #[serde(rename = "ref", default)]
    git_ref: String,
    #[serde(default)]
    sha: String,
    #[serde(default)]
    web_url: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
}

#[derive(Debug, Deserialize)]
struct GitLabIssueRaw {
    iid: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    web_url: String,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    author: Option<GitLabUser>,
}

#[derive(Debug, Deserialize)]
struct GitLabDiffRefs {
    #[serde(default)]
    head_sha: String,
}

#[derive(Debug, Deserialize)]
struct GitLabMrDetailRaw {
    iid: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    state: String,
    #[serde(default)]
    source_branch: String,
    #[serde(default)]
    target_branch: String,
    #[serde(default)]
    web_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    work_in_progress: bool,
    #[serde(default)]
    sha: String,
    #[serde(default)]
    diff_refs: Option<GitLabDiffRefs>,
    #[serde(default)]
    author: Option<GitLabUser>,
    #[serde(default)]
    merge_status: String,
    #[serde(default)]
    detailed_merge_status: String,
    #[serde(default)]
    changes_count: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitLabMrDiffEntry {
    #[serde(default)]
    old_path: String,
    #[serde(default)]
    new_path: String,
    #[serde(default)]
    diff: String,
}

pub fn parse_gitlab_mr_detail(bytes: &[u8]) -> Result<PullRequestDetail, CommandError> {
    let raw: GitLabMrDetailRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR detail JSON: {e}")))?;
    let head_oid = raw
        .diff_refs
        .map(|d| d.head_sha)
        .filter(|s| !s.is_empty())
        .unwrap_or(raw.sha);
    let body = raw.description.unwrap_or_default();
    let changed_files = raw
        .changes_count
        .as_deref()
        .and_then(|c| c.trim_end_matches('+').parse::<u64>().ok())
        .unwrap_or(0);
    let mergeable = if raw.merge_status.eq_ignore_ascii_case("can_be_merged") {
        "MERGEABLE".to_string()
    } else if raw.merge_status.eq_ignore_ascii_case("cannot_be_merged") {
        "CONFLICTING".to_string()
    } else {
        "UNKNOWN".to_string()
    };
    Ok(PullRequestDetail {
        number: raw.iid,
        title: raw.title,
        state: normalize_gitlab_mr_state(&raw.state),
        url: raw.web_url,
        is_draft: raw.draft || raw.work_in_progress,
        author: raw.author.map(|u| u.username).unwrap_or_default(),
        head_ref: raw.source_branch,
        base_ref: raw.target_branch,
        head_oid,
        body,
        body_truncated: false,
        additions: 0,
        deletions: 0,
        changed_files,
        mergeable,
        merge_state: raw.detailed_merge_status.clone(),
        review_decision: String::new(),
        ci_status: raw.detailed_merge_status,
    })
}

pub fn parse_gitlab_mr_diffs(number: u64, bytes: &[u8]) -> Result<PullRequestDiff, CommandError> {
    let entries: Vec<GitLabMrDiffEntry> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR diffs JSON: {e}")))?;
    let mut patch = String::new();
    for entry in entries {
        patch.push_str(&format!(
            "diff --git a/{} b/{}\n--- a/{}\n+++ b/{}\n{}",
            entry.old_path, entry.new_path, entry.old_path, entry.new_path, entry.diff
        ));
        if !patch.ends_with('\n') {
            patch.push('\n');
        }
    }
    Ok(parse_pr_diff(number, &patch))
}

#[derive(Debug, Deserialize)]
struct GitLabNoteRaw {
    id: u64,
    #[serde(default)]
    body: String,
}

pub fn parse_gitlab_mrs(bytes: &[u8]) -> Result<Vec<ForgePullRequest>, CommandError> {
    let raw: Vec<GitLabMrRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR JSON: {e}")))?;
    Ok(raw
        .into_iter()
        .map(|mr| ForgePullRequest {
            number: mr.iid,
            title: mr.title,
            state: normalize_gitlab_mr_state(&mr.state),
            head_ref: mr.source_branch,
            base_ref: mr.target_branch,
            url: mr.web_url,
            is_draft: mr.draft || mr.work_in_progress,
            ci_status: mr.detailed_merge_status,
            created_at: mr.created_at,
            updated_at: mr.updated_at,
            author: mr.author.map(|u| u.username).unwrap_or_default(),
        })
        .collect())
}

pub fn parse_gitlab_pipelines(bytes: &[u8]) -> Result<Vec<ForgePipelineRun>, CommandError> {
    let raw: Vec<GitLabPipelineRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab pipeline JSON: {e}")))?;
    Ok(raw
        .into_iter()
        .map(|p| {
            let (status, conclusion) = map_gitlab_pipeline_status(&p.status);
            ForgePipelineRun {
                id: p.id,
                name: format!("Pipeline #{}", p.id),
                status: status.to_string(),
                conclusion: conclusion.to_string(),
                branch: p.git_ref,
                sha: p.sha,
                url: p.web_url,
                created_at: p.created_at,
                updated_at: p.updated_at,
            }
        })
        .collect())
}

pub fn parse_gitlab_issues(bytes: &[u8]) -> Result<Vec<ForgeIssue>, CommandError> {
    let raw: Vec<GitLabIssueRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab issue JSON: {e}")))?;
    Ok(raw
        .into_iter()
        .map(|issue| ForgeIssue {
            number: issue.iid,
            title: issue.title,
            state: if issue.state.eq_ignore_ascii_case("opened") {
                "OPEN".to_string()
            } else {
                issue.state.to_ascii_uppercase()
            },
            url: issue.web_url,
            labels: issue.labels,
            updated_at: issue.updated_at,
            author: issue.author.map(|u| u.username).unwrap_or_default(),
        })
        .collect())
}

pub fn parse_gitlab_note(bytes: &[u8]) -> Result<ForgeNoteReceipt, CommandError> {
    let raw: GitLabNoteRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab note JSON: {e}")))?;
    Ok(ForgeNoteReceipt {
        id: raw.id.to_string(),
        url: None,
        body: raw.body,
    })
}

fn normalize_gitlab_mr_state(state: &str) -> String {
    match state.to_ascii_lowercase().as_str() {
        "opened" => "OPEN".to_string(),
        "merged" => "MERGED".to_string(),
        "closed" => "CLOSED".to_string(),
        other => other.to_ascii_uppercase(),
    }
}

fn map_gitlab_pipeline_status(status: &str) -> (&'static str, &'static str) {
    match status.to_ascii_lowercase().as_str() {
        "success" => ("completed", "success"),
        "failed" => ("completed", "failure"),
        "canceled" | "cancelled" => ("completed", "cancelled"),
        "skipped" => ("completed", "skipped"),
        "running" => ("in_progress", ""),
        "pending" | "created" | "waiting_for_resource" | "preparing" => ("queued", ""),
        _ => ("completed", "neutral"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_nested_gitlab_subgroup_project_path() {
        let encoded = GitLabProvider::encode_project_path("acme/platform/core-engine");
        assert_eq!(encoded, "acme%2Fplatform%2Fcore-engine");
    }

    #[test]
    fn builds_ssrf_safe_project_endpoint() {
        let repo = ForgeRepoRef {
            kind: ForgeKind::GitLab,
            host: "gitlab.com".to_string(),
            owner: "acme/team".to_string(),
            name: "app".to_string(),
            full_path: "acme/team/app".to_string(),
        };
        let url = GitLabProvider::project_endpoint(&repo, "merge_requests").unwrap();
        assert_eq!(
            url.as_str(),
            "https://gitlab.com/api/v4/projects/acme%2Fteam%2Fapp/merge_requests"
        );

        let ssrf_repo = ForgeRepoRef {
            host: "127.0.0.1".to_string(),
            ..repo
        };
        assert!(GitLabProvider::project_endpoint(&ssrf_repo, "merge_requests").is_err());
    }

    #[test]
    fn parses_gitlab_mrs_pipelines_issues_and_notes() {
        let mrs_json = br#"[{
            "iid": 42,
            "title": "feat: stacked merge requests",
            "state": "opened",
            "source_branch": "feat/stack",
            "target_branch": "main",
            "web_url": "https://gitlab.com/acme/app/-/merge_requests/42",
            "draft": true,
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-02T00:00:00Z",
            "author": {"username": "ada"},
            "detailed_merge_status": "ci_still_running"
        }]"#;
        let mrs = parse_gitlab_mrs(mrs_json).unwrap();
        assert_eq!(mrs.len(), 1);
        assert_eq!(mrs[0].number, 42);
        assert_eq!(mrs[0].state, "OPEN");
        assert!(mrs[0].is_draft);
        assert_eq!(mrs[0].author, "ada");

        let pipes_json = br#"[{
            "id": 99,
            "status": "failed",
            "ref": "main",
            "sha": "deadbeef",
            "web_url": "https://gitlab.com/acme/app/-/pipelines/99",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:05:00Z"
        }]"#;
        let pipes = parse_gitlab_pipelines(pipes_json).unwrap();
        assert_eq!(pipes[0].status, "completed");
        assert_eq!(pipes[0].conclusion, "failure");

        let issues_json = br#"[{
            "iid": 7,
            "title": "Fix timeout",
            "state": "opened",
            "web_url": "https://gitlab.com/acme/app/-/issues/7",
            "labels": ["bug"],
            "updated_at": "2026-01-03T00:00:00Z",
            "author": {"username": "grace"}
        }]"#;
        let issues = parse_gitlab_issues(issues_json).unwrap();
        assert_eq!(issues[0].number, 7);
        assert_eq!(issues[0].labels, vec!["bug"]);

        let note = parse_gitlab_note(br#"{"id": 555, "body": "LGTM"}"#).unwrap();
        assert_eq!(note.id, "555");
        assert_eq!(note.body, "LGTM");
    }

    #[test]
    fn parses_gitlab_mr_detail_and_diffs() {
        let detail_json = br#"{
            "iid": 12,
            "title": "feat: forge abstraction",
            "description": "Unifies GitLab MRs.",
            "state": "opened",
            "source_branch": "feat/forge",
            "target_branch": "main",
            "web_url": "https://gitlab.com/acme/app/-/merge_requests/12",
            "draft": false,
            "sha": "0123456789abcdef0123456789abcdef01234567",
            "author": {"username": "ada"},
            "merge_status": "can_be_merged",
            "detailed_merge_status": "mergeable",
            "changes_count": "3"
        }"#;
        let detail = parse_gitlab_mr_detail(detail_json).unwrap();
        assert_eq!(detail.number, 12);
        assert_eq!(detail.state, "OPEN");
        assert_eq!(detail.mergeable, "MERGEABLE");
        assert_eq!(detail.changed_files, 3);
        assert_eq!(detail.head_oid, "0123456789abcdef0123456789abcdef01234567");

        let diffs_json = br#"[{
            "old_path": "src/lib.rs",
            "new_path": "src/lib.rs",
            "diff": "@@ -1,1 +1,2 @@\n fn a() {}\n+fn b() {}\n"
        }]"#;
        let diff = parse_gitlab_mr_diffs(12, diffs_json).unwrap();
        assert_eq!(diff.number, 12);
        assert!(!diff.truncated);
        assert!(diff.patch.contains("+++ b/src/lib.rs"));
        assert!(diff.patch.contains("+fn b() {}"));
    }

    #[test]
    fn gitlab_provider_capabilities_and_gate_argv() {
        let provider = GitLabProvider::new();
        let caps = provider.capabilities();
        assert!(caps.pr_review);
        assert!(caps.draft_toggle);
        assert!(caps.pipeline_dispatch);
        assert!(!caps.security_alerts);
        assert_eq!(
            caps.merge_methods,
            vec![PrMergeMethod::Merge, PrMergeMethod::Squash]
        );

        let repo = ForgeRepoRef {
            kind: ForgeKind::GitLab,
            host: "gitlab.com".into(),
            owner: "acme".into(),
            name: "app".into(),
            full_path: "acme/app".into(),
        };
        let argv = provider.checkout_pr_gate_argv(&repo, "origin", 42).unwrap();
        assert_eq!(
            argv,
            vec![
                "git",
                "fetch",
                "--no-tags",
                "--",
                "origin",
                "merge-requests/42/head"
            ]
        );
        let trig = provider
            .trigger_pipeline_gate_argv(&repo, ".gitlab-ci.yml", "main")
            .unwrap();
        assert!(trig.contains(&"trigger".to_string()));
    }
}
