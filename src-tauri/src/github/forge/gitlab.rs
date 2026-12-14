//! GitLab REST v4 provider (Merge Requests, Pipelines, Issues, Note posting).
//!
//! Uses SSRF-validated HTTPS endpoints and OS Keychain (`com.gitpulse.desktop.forge.gitlab`)
//! with `GITLAB_TOKEN` / `GL_TOKEN` environment fallback. Zero proxy/relay coupling.

use super::{
    clamp_page_size, extract_link_next_url, forge_http_request, lookup_forge_token,
    validate_cursor_url, validate_https_api_base, ForgeHttpResponse, ForgeIssue, ForgeKind,
    ForgeNoteReceipt, ForgePipelineRun, ForgeProvider, ForgePullRequest, ForgeRepoRef,
    PagedForgeResult,
};
use crate::github::ReleaseInfo;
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

    fn get_page(&self, repo: &ForgeRepoRef, url: Url) -> Result<ForgeHttpResponse, CommandError> {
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
        Ok(resp)
    }

    fn resolve_page_url(
        repo: &ForgeRepoRef,
        base_suffix: &str,
        page_token: Option<&str>,
        per_page: usize,
    ) -> Result<Url, CommandError> {
        if let Some(raw_token) = page_token.map(str::trim).filter(|s| !s.is_empty()) {
            if raw_token.contains("://") {
                return validate_cursor_url(raw_token, &repo.host);
            }
            let page_num = raw_token.parse::<u32>().map_err(|_| {
                CommandError::from(
                    "Invalid GitLab pagination cursor: expected page number or HTTPS URL",
                )
            })?;
            if page_num == 0 {
                return Err(CommandError::from("GitLab page number must be >= 1"));
            }
            let sep = if base_suffix.contains('?') { '&' } else { '?' };
            return Self::project_endpoint(
                repo,
                &format!("{base_suffix}{sep}per_page={per_page}&page={page_num}"),
            );
        }
        let sep = if base_suffix.contains('?') { '&' } else { '?' };
        Self::project_endpoint(repo, &format!("{base_suffix}{sep}per_page={per_page}"))
    }

    fn extract_next_cursor(repo: &ForgeRepoRef, resp: &ForgeHttpResponse) -> Option<String> {
        if let Some(next_page) = resp
            .next_page
            .as_deref()
            .filter(|s| s.parse::<u32>().is_ok_and(|n| n > 0))
        {
            return Some(next_page.to_string());
        }
        resp.link
            .as_deref()
            .and_then(extract_link_next_url)
            .filter(|u| validate_cursor_url(u, &repo.host).is_ok())
    }
}

impl ForgeProvider for GitLabProvider {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitLab
    }

    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
        page_token: Option<&str>,
        page_size: Option<usize>,
    ) -> Result<PagedForgeResult<ForgePullRequest>, CommandError> {
        let per_page = clamp_page_size(page_size, 30);
        let url =
            Self::resolve_page_url(repo, "merge_requests?state=opened", page_token, per_page)?;
        let resp = self.get_page(repo, url)?;
        let items = parse_gitlab_mrs(&resp.body)?;
        let next_cursor = Self::extract_next_cursor(repo, &resp);
        Ok(PagedForgeResult {
            items,
            truncated: next_cursor.is_some(),
            next_cursor,
            total_count: resp.total_count,
        })
    }

    fn list_pipelines(
        &self,
        repo: &ForgeRepoRef,
        page_token: Option<&str>,
        page_size: Option<usize>,
    ) -> Result<PagedForgeResult<ForgePipelineRun>, CommandError> {
        let per_page = clamp_page_size(page_size, 20);
        let url = Self::resolve_page_url(repo, "pipelines", page_token, per_page)?;
        let resp = self.get_page(repo, url)?;
        let items = parse_gitlab_pipelines(&resp.body)?;
        let next_cursor = Self::extract_next_cursor(repo, &resp);
        Ok(PagedForgeResult {
            items,
            truncated: next_cursor.is_some(),
            next_cursor,
            total_count: resp.total_count,
        })
    }

    fn list_issues(
        &self,
        repo: &ForgeRepoRef,
        page_token: Option<&str>,
        page_size: Option<usize>,
    ) -> Result<PagedForgeResult<ForgeIssue>, CommandError> {
        let per_page = clamp_page_size(page_size, 30);
        let url = Self::resolve_page_url(repo, "issues?state=opened", page_token, per_page)?;
        let resp = self.get_page(repo, url)?;
        let items = parse_gitlab_issues(&resp.body)?;
        let next_cursor = Self::extract_next_cursor(repo, &resp);
        Ok(PagedForgeResult {
            items,
            truncated: next_cursor.is_some(),
            next_cursor,
            total_count: resp.total_count,
        })
    }

    fn list_releases(
        &self,
        repo: &ForgeRepoRef,
        page_token: Option<&str>,
        page_size: Option<usize>,
    ) -> Result<PagedForgeResult<ReleaseInfo>, CommandError> {
        let per_page = clamp_page_size(page_size, 20);
        let url = Self::resolve_page_url(repo, "releases", page_token, per_page)?;
        let resp = self.get_page(repo, url)?;
        let items = parse_gitlab_releases(&resp.body, &repo.html_url())?;
        let next_cursor = Self::extract_next_cursor(repo, &resp);
        Ok(PagedForgeResult {
            items,
            truncated: next_cursor.is_some(),
            next_cursor,
            total_count: resp.total_count,
        })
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

#[derive(Debug, Deserialize)]
struct GitLabReleaseLinks {
    #[serde(rename = "self", default)]
    self_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitLabReleaseRaw {
    #[serde(default)]
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    released_at: Option<String>,
    #[serde(default)]
    upcoming_release: bool,
    #[serde(rename = "_links", default)]
    links: Option<GitLabReleaseLinks>,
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

pub fn parse_gitlab_releases(
    bytes: &[u8],
    base_html_url: &str,
) -> Result<Vec<ReleaseInfo>, CommandError> {
    let raw: Vec<GitLabReleaseRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab release JSON: {e}")))?;
    Ok(raw
        .into_iter()
        .enumerate()
        .map(|(idx, rel)| {
            let tag = rel.tag_name.trim().to_string();
            let name = rel
                .name
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| tag.clone());
            let url = rel
                .links
                .and_then(|l| l.self_url)
                .filter(|u| !u.trim().is_empty())
                .unwrap_or_else(|| {
                    if tag.is_empty() {
                        format!("{base_html_url}/-/releases")
                    } else {
                        format!(
                            "{base_html_url}/-/releases/{}",
                            crate::github::percent_encode_tag(&tag)
                        )
                    }
                });
            ReleaseInfo {
                tag_name: tag,
                name,
                is_draft: rel.upcoming_release,
                is_prerelease: rel.upcoming_release,
                is_latest: idx == 0 && !rel.upcoming_release,
                published_at: rel.released_at.unwrap_or_default(),
                created_at: rel.created_at.unwrap_or_default(),
                url,
            }
        })
        .collect())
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

        let releases_json = br#"[
            {
                "tag_name": "v2.14.0",
                "name": "Release v2.14.0",
                "created_at": "2026-02-18T00:00:00Z",
                "released_at": "2026-02-18T01:00:00Z",
                "upcoming_release": false,
                "_links": {"self": "https://gitlab.com/acme/app/-/releases/v2.14.0"}
            },
            {
                "tag_name": "v2.13.4",
                "created_at": "2026-02-11T00:00:00Z",
                "released_at": "2026-02-11T01:00:00Z"
            }
        ]"#;
        let releases = parse_gitlab_releases(releases_json, "https://gitlab.com/acme/app").unwrap();
        assert_eq!(releases.len(), 2);
        assert_eq!(releases[0].tag_name, "v2.14.0");
        assert!(releases[0].is_latest);
        assert_eq!(
            releases[0].url,
            "https://gitlab.com/acme/app/-/releases/v2.14.0"
        );
        assert_eq!(releases[1].tag_name, "v2.13.4");
        assert!(!releases[1].is_latest);
        assert_eq!(
            releases[1].url,
            "https://gitlab.com/acme/app/-/releases/v2.13.4"
        );
    }

    #[test]
    fn resolves_gitlab_pagination_cursors_safely() {
        let repo = ForgeRepoRef {
            kind: ForgeKind::GitLab,
            host: "gitlab.com".to_string(),
            owner: "acme".to_string(),
            name: "app".to_string(),
            full_path: "acme/app".to_string(),
        };
        let page2 =
            GitLabProvider::resolve_page_url(&repo, "merge_requests?state=opened", Some("2"), 30)
                .unwrap();
        assert_eq!(
            page2.as_str(),
            "https://gitlab.com/api/v4/projects/acme%2Fapp/merge_requests?state=opened&per_page=30&page=2"
        );
        let link_next = GitLabProvider::resolve_page_url(
            &repo,
            "releases",
            Some("https://gitlab.com/api/v4/projects/acme%2Fapp/releases?page=3"),
            20,
        )
        .unwrap();
        assert!(link_next.as_str().contains("page=3"));
        assert!(GitLabProvider::resolve_page_url(
            &repo,
            "releases",
            Some("https://evil.example.com/api/v4/projects/acme%2Fapp/releases?page=3"),
            20,
        )
        .is_err());
    }
}
