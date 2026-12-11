//! GitLab REST v4 provider (Merge Requests, Pipelines, Issues, Note posting).
//!
//! Uses SSRF-validated HTTPS endpoints and OS Keychain (`com.gitpulse.desktop.forge.gitlab`)
//! with `GITLAB_TOKEN` / `GL_TOKEN` environment fallback. Zero proxy/relay coupling.

use super::{
    forge_http_request, forge_rate_provider_key, lookup_forge_token, validate_https_api_base,
    ForgeHttpResponse, ForgeIssue, ForgeKind, ForgeNoteReceipt, ForgePipelineRun,
    ForgePrPaginationConfig, ForgeProvider, ForgePullRequest, ForgePullRequestPageResult,
    ForgeRepoRef,
};
use crate::ipc_error::CommandError;
use crate::workbench::rate_governor::RateGovernor;
use http::Method;
use serde::Deserialize;
use std::time::Instant;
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

    fn get_response(
        &self,
        repo: &ForgeRepoRef,
        suffix: &str,
    ) -> Result<ForgeHttpResponse, CommandError> {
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
        if resp.status == 429 {
            return Err(CommandError::from(format!(
                "GitLab API rate limit exceeded (HTTP 429) for {}",
                repo.full_path
            )));
        }
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "GitLab API returned HTTP {} for {}",
                resp.status, repo.full_path
            )));
        }
        Ok(resp)
    }

    fn get_json(&self, repo: &ForgeRepoRef, suffix: &str) -> Result<Vec<u8>, CommandError> {
        Ok(self.get_response(repo, suffix)?.body)
    }

    /// Fetches open merge requests across pages up to `config` bounds while
    /// honoring rate-limit headers and shared `RateGovernor` backoffs.
    pub fn list_pull_requests_with_config(
        &self,
        repo: &ForgeRepoRef,
        config: ForgePrPaginationConfig,
    ) -> Result<ForgePullRequestPageResult, CommandError> {
        let base_url = Self::project_endpoint(repo, "merge_requests")?;
        let provider_key = forge_rate_provider_key(&base_url);
        collect_gitlab_pr_pages(
            |page, per_page| {
                self.get_response(
                    repo,
                    &format!("merge_requests?state=opened&per_page={per_page}&page={page}"),
                )
            },
            RateGovernor::shared(),
            &provider_key,
            config,
        )
    }
}

/// Drains GitLab open merge-request pages up to `config` ceilings, stopping
/// early on low `RateLimit-Remaining`, active 429 backoff, or elapsed-time cap.
pub(crate) fn collect_gitlab_pr_pages<F>(
    mut fetch_page: F,
    governor: &RateGovernor,
    provider_key: &str,
    config: ForgePrPaginationConfig,
) -> Result<ForgePullRequestPageResult, CommandError>
where
    F: FnMut(u32, usize) -> Result<ForgeHttpResponse, CommandError>,
{
    let started = Instant::now();
    let page_size = config.page_size.max(1);
    let max_pages = config.max_pages.max(1);
    let max_items = config.max_items.max(1);

    let mut page: u32 = 1;
    let mut pages_fetched: usize = 0;
    let mut pull_requests: Vec<ForgePullRequest> = Vec::new();
    let mut total_count: Option<u64> = None;
    let mut truncated = false;

    loop {
        if pages_fetched > 0 {
            if pages_fetched >= max_pages
                || pull_requests.len() >= max_items
                || started.elapsed() >= config.max_elapsed
                || governor.backoff_remaining(provider_key).is_some()
            {
                truncated = true;
                break;
            }
        }

        let resp = match fetch_page(page, page_size) {
            Ok(resp) => resp,
            Err(err) if pages_fetched == 0 => return Err(err),
            Err(_) => {
                truncated = true;
                break;
            }
        };
        pages_fetched += 1;

        if let Some(total) = resp.headers.total {
            total_count = Some(total);
        }

        let mut page_prs = parse_gitlab_mrs(&resp.body)?;
        let remaining_cap = max_items.saturating_sub(pull_requests.len());
        if page_prs.len() > remaining_cap {
            page_prs.truncate(remaining_cap);
            pull_requests.extend(page_prs);
            truncated = true;
            break;
        }
        pull_requests.extend(page_prs);

        let Some(next_page) = resp.headers.next_page else {
            if total_count.is_some_and(|total| (pull_requests.len() as u64) < total) {
                truncated = true;
            }
            break;
        };

        if next_page <= page {
            break;
        }

        if pages_fetched >= max_pages
            || pull_requests.len() >= max_items
            || started.elapsed() >= config.max_elapsed
            || resp.headers.is_rate_limit_low(config.rate_limit_floor)
            || governor.backoff_remaining(provider_key).is_some()
        {
            truncated = true;
            break;
        }

        page = next_page;
    }

    Ok(ForgePullRequestPageResult {
        pull_requests,
        truncated,
        total_count,
    })
}

impl ForgeProvider for GitLabProvider {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitLab
    }

    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<ForgePullRequestPageResult, CommandError> {
        self.list_pull_requests_with_config(repo, ForgePrPaginationConfig::default())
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
        let token = Self::auth_token(&repo.host).ok_or_else(|| {
            CommandError::from(format!(
                "Posting a GitLab note to {} requires a token in Keychain or GITLAB_TOKEN",
                repo.host
            ))
        })?;
        let url = Self::project_endpoint(repo, &format!("merge_requests/{mr_iid}/notes"))?;
        let payload = serde_json::json!({ "body": trimmed });
        let headers = [("PRIVATE-TOKEN", token.as_str(), true)];
        let resp = forge_http_request(Method::POST, url, &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "GitLab note post failed with HTTP {}",
                resp.status
            )));
        }
        parse_gitlab_note(&resp.body)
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

    fn make_gitlab_page_body(start_iid: u64, count: usize) -> Vec<u8> {
        let items: Vec<serde_json::Value> = (0..count)
            .map(|i| {
                let iid = start_iid + i as u64;
                serde_json::json!({
                    "iid": iid,
                    "title": format!("MR #{iid}"),
                    "state": "opened",
                    "source_branch": format!("feat/{iid}"),
                    "target_branch": "main",
                    "web_url": format!("https://gitlab.com/acme/app/-/merge_requests/{iid}"),
                    "draft": false,
                    "created_at": "2026-01-01T00:00:00Z",
                    "updated_at": "2026-01-02T00:00:00Z",
                    "author": {"username": "ada"},
                    "detailed_merge_status": "mergeable"
                })
            })
            .collect();
        serde_json::to_vec(&items).unwrap()
    }

    #[test]
    fn drains_multiple_gitlab_pages_and_reports_exact_total_without_truncation() {
        let gov = RateGovernor::default();
        let mut requested_pages = Vec::new();
        let result = collect_gitlab_pr_pages(
            |page, per_page| {
                assert_eq!(per_page, 50);
                requested_pages.push(page);
                let next_page = (page < 6).then_some(page + 1);
                Ok(ForgeHttpResponse {
                    status: 200,
                    body: make_gitlab_page_body(u64::from((page - 1) * 50) + 1, 50),
                    headers: super::super::ForgeResponseHeaders {
                        next_page,
                        total: Some(300),
                        rate_limit_remaining: Some(1500),
                        rate_limit_reset: None,
                        retry_after_secs: None,
                    },
                })
            },
            &gov,
            "forge:gitlab",
            ForgePrPaginationConfig::default(),
        )
        .unwrap();

        assert_eq!(requested_pages, vec![1, 2, 3, 4, 5, 6]);
        assert_eq!(result.pull_requests.len(), 300);
        assert!(!result.truncated);
        assert_eq!(result.total_count, Some(300));
    }

    #[test]
    fn stops_gitlab_pagination_at_500_pr_ceiling_and_sets_truncated_with_total() {
        let gov = RateGovernor::default();
        let mut calls = 0usize;
        let result = collect_gitlab_pr_pages(
            |page, _per_page| {
                calls += 1;
                Ok(ForgeHttpResponse {
                    status: 200,
                    body: make_gitlab_page_body(u64::from((page - 1) * 50) + 1, 50),
                    headers: super::super::ForgeResponseHeaders {
                        next_page: Some(page + 1),
                        total: Some(533),
                        rate_limit_remaining: Some(1500),
                        rate_limit_reset: None,
                        retry_after_secs: None,
                    },
                })
            },
            &gov,
            "forge:gitlab",
            ForgePrPaginationConfig::default(),
        )
        .unwrap();

        assert_eq!(calls, 10);
        assert_eq!(result.pull_requests.len(), 500);
        assert!(result.truncated);
        assert_eq!(result.total_count, Some(533));
    }

    #[test]
    fn halts_gitlab_pagination_early_when_rate_limit_remaining_is_low() {
        let gov = RateGovernor::default();
        let mut calls = 0usize;
        let result = collect_gitlab_pr_pages(
            |page, _per_page| {
                calls += 1;
                Ok(ForgeHttpResponse {
                    status: 200,
                    body: make_gitlab_page_body(u64::from((page - 1) * 50) + 1, 50),
                    headers: super::super::ForgeResponseHeaders {
                        next_page: Some(page + 1),
                        total: Some(250),
                        rate_limit_remaining: Some(5),
                        rate_limit_reset: Some(1_700_000_000),
                        retry_after_secs: None,
                    },
                })
            },
            &gov,
            "forge:gitlab",
            ForgePrPaginationConfig::default(),
        )
        .unwrap();

        assert_eq!(calls, 1);
        assert_eq!(result.pull_requests.len(), 50);
        assert!(result.truncated);
        assert_eq!(result.total_count, Some(250));
    }

    #[test]
    fn halts_gitlab_pagination_early_when_rate_governor_backoff_is_active() {
        let gov = RateGovernor::default();
        gov.record_rate_limit("forge:gitlab", Some(std::time::Duration::from_secs(30)));
        let mut calls = 0usize;
        let result = collect_gitlab_pr_pages(
            |page, _per_page| {
                calls += 1;
                Ok(ForgeHttpResponse {
                    status: 200,
                    body: make_gitlab_page_body(u64::from((page - 1) * 50) + 1, 50),
                    headers: super::super::ForgeResponseHeaders {
                        next_page: Some(page + 1),
                        total: Some(200),
                        rate_limit_remaining: Some(500),
                        rate_limit_reset: None,
                        retry_after_secs: None,
                    },
                })
            },
            &gov,
            "forge:gitlab",
            ForgePrPaginationConfig::default(),
        )
        .unwrap();

        assert_eq!(calls, 1);
        assert_eq!(result.pull_requests.len(), 50);
        assert!(result.truncated);
    }
}
