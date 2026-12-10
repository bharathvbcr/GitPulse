//! GitLab REST v4 provider (Merge Requests, Pipelines, Issues, Note posting).
//!
//! Uses SSRF-validated HTTPS endpoints and OS Keychain (`com.gitpulse.desktop.forge.gitlab`)
//! with `GITLAB_TOKEN` / `GL_TOKEN` environment fallback. Zero proxy/relay coupling.

use super::{
    forge_http_request, lookup_forge_token, validate_https_api_base, ForgeHttpResponse, ForgeIssue,
    ForgeKind, ForgeNoteReceipt, ForgePipelineRun, ForgeProvider, ForgePullRequest, ForgeRepoRef,
};
use crate::github::{parse_rest_page_cursor, PageMeta, PagedList, MAX_PAGE_SIZE};
use crate::ipc_error::CommandError;
use http::Method;
use serde::Deserialize;
use std::collections::HashMap;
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

    /// Validates a GitLab cursor URL against SSRF and host-pinning rules.
    pub fn validate_next_url(repo: &ForgeRepoRef, raw: &str) -> Result<Url, CommandError> {
        let parsed = validate_https_api_base(raw)?;
        let host = parsed.host_str().unwrap_or("");
        if !host.eq_ignore_ascii_case(&repo.host) {
            return Err(CommandError::from(format!(
                "Refusing GitLab pagination URL pointing to untrusted host '{host}'"
            )));
        }
        Ok(parsed)
    }

    fn resolve_page_url(
        repo: &ForgeRepoRef,
        base_suffix: &str,
        page_size: usize,
        cursor: Option<&str>,
    ) -> Result<Url, CommandError> {
        let clamped = page_size.clamp(1, MAX_PAGE_SIZE);
        if let Some(raw_cursor) = cursor.map(str::trim).filter(|c| !c.is_empty()) {
            if raw_cursor.contains("://") {
                return Self::validate_next_url(repo, raw_cursor);
            }
            let page = parse_rest_page_cursor(Some(raw_cursor))?;
            let sep = if base_suffix.contains('?') { '&' } else { '?' };
            return Self::project_endpoint(
                repo,
                &format!("{base_suffix}{sep}per_page={clamped}&page={page}"),
            );
        }
        let sep = if base_suffix.contains('?') { '&' } else { '?' };
        Self::project_endpoint(
            repo,
            &format!("{base_suffix}{sep}per_page={clamped}&page=1"),
        )
    }

    fn get_response(
        &self,
        repo: &ForgeRepoRef,
        url: Url,
    ) -> Result<ForgeHttpResponse, CommandError> {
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
}

/// Extracts GitLab REST v4 pagination metadata from response headers (`x-total`, `x-next-page`).
/// When GitLab omits `x-total` (e.g. projects with >10,000 items), `total_count` stays `None`.
pub fn parse_gitlab_page_meta(headers: &HashMap<String, String>) -> PageMeta {
    let total_count = headers
        .get("x-total")
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
        .and_then(|v| v.parse::<u64>().ok());
    let next_cursor = headers
        .get("x-next-page")
        .map(|v| v.trim())
        .filter(|v| !v.is_empty() && v.parse::<u64>().is_ok_and(|n| n >= 1))
        .map(ToString::to_string);
    let has_next_page = next_cursor.is_some();
    PageMeta {
        total_count,
        has_next_page,
        next_cursor,
    }
}

impl ForgeProvider for GitLabProvider {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitLab
    }

    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
        page_size: usize,
        cursor: Option<&str>,
    ) -> Result<PagedList<ForgePullRequest>, CommandError> {
        let url = Self::resolve_page_url(repo, "merge_requests?state=opened", page_size, cursor)?;
        let resp = self.get_response(repo, url)?;
        let items = parse_gitlab_mrs(&resp.body)?;
        Ok(PagedList {
            items,
            page: parse_gitlab_page_meta(&resp.headers),
        })
    }

    fn list_pipelines(
        &self,
        repo: &ForgeRepoRef,
        page_size: usize,
        cursor: Option<&str>,
    ) -> Result<PagedList<ForgePipelineRun>, CommandError> {
        let url = Self::resolve_page_url(repo, "pipelines", page_size, cursor)?;
        let resp = self.get_response(repo, url)?;
        let items = parse_gitlab_pipelines(&resp.body)?;
        Ok(PagedList {
            items,
            page: parse_gitlab_page_meta(&resp.headers),
        })
    }

    fn list_issues(
        &self,
        repo: &ForgeRepoRef,
        page_size: usize,
        cursor: Option<&str>,
    ) -> Result<PagedList<ForgeIssue>, CommandError> {
        let url = Self::resolve_page_url(repo, "issues?state=opened", page_size, cursor)?;
        let resp = self.get_response(repo, url)?;
        let items = parse_gitlab_issues(&resp.body)?;
        Ok(PagedList {
            items,
            page: parse_gitlab_page_meta(&resp.headers),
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
    fn extracts_gitlab_pagination_headers_including_omitted_total() {
        let mut headers = std::collections::HashMap::new();
        headers.insert("x-total".to_string(), "142".to_string());
        headers.insert("x-next-page".to_string(), "2".to_string());
        let meta = parse_gitlab_page_meta(&headers);
        assert_eq!(meta.total_count, Some(142));
        assert!(meta.has_next_page);
        assert_eq!(meta.next_cursor.as_deref(), Some("2"));

        // GitLab omits x-total above 10,000 items; total_count must remain None while
        // x-next-page still signals additional pages.
        let mut large_headers = std::collections::HashMap::new();
        large_headers.insert("x-next-page".to_string(), "3".to_string());
        let large_meta = parse_gitlab_page_meta(&large_headers);
        assert_eq!(large_meta.total_count, None);
        assert!(large_meta.has_next_page);
        assert_eq!(large_meta.next_cursor.as_deref(), Some("3"));

        // Empty x-next-page indicates final page.
        let mut final_headers = std::collections::HashMap::new();
        final_headers.insert("x-total".to_string(), "42".to_string());
        final_headers.insert("x-next-page".to_string(), "".to_string());
        let final_meta = parse_gitlab_page_meta(&final_headers);
        assert_eq!(final_meta.total_count, Some(42));
        assert!(!final_meta.has_next_page);
        assert_eq!(final_meta.next_cursor, None);
    }

    #[test]
    fn validates_gitlab_next_urls_and_clamps_page_size() {
        let repo = ForgeRepoRef {
            kind: ForgeKind::GitLab,
            host: "gitlab.com".to_string(),
            owner: "acme".to_string(),
            name: "app".to_string(),
            full_path: "acme/app".to_string(),
        };

        // Valid same-host HTTPS cursor URL passes.
        let ok = GitLabProvider::validate_next_url(
            &repo,
            "https://gitlab.com/api/v4/projects/acme%2Fapp/merge_requests?page=2&per_page=50",
        );
        assert!(ok.is_ok());

        // Cross-host, non-HTTPS, loopback, and embedded-credentials URLs are rejected.
        for bad in [
            "http://gitlab.com/api/v4/projects/acme%2Fapp/merge_requests?page=2",
            "https://evil.example.com/api/v4/projects/acme%2Fapp/merge_requests?page=2",
            "https://127.0.0.1/api/v4/projects/acme%2Fapp/merge_requests?page=2",
            "https://169.254.169.254/latest/meta-data/",
            "https://user:pass@gitlab.com/api/v4/projects/acme%2Fapp/merge_requests?page=2",
        ] {
            assert!(
                GitLabProvider::validate_next_url(&repo, bad).is_err(),
                "expected rejection for {bad}"
            );
        }

        // Page size is bounded to MAX_PAGE_SIZE (50).
        let base = GitLabProvider::project_endpoint(&repo, "merge_requests").unwrap();
        let resolved =
            GitLabProvider::resolve_page_url(&repo, base, &[("state", "opened")], 999, Some("2"))
                .unwrap();
        let query: std::collections::HashMap<String, String> = resolved
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert_eq!(query.get("per_page").map(String::as_str), Some("50"));
        assert_eq!(query.get("page").map(String::as_str), Some("2"));
    }
}
