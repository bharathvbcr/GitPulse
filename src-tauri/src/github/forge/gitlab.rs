//! GitLab REST v4 provider (Merge Requests, Pipelines, Issues, Note posting).
//!
//! Uses SSRF-validated HTTPS endpoints and OS Keychain (`com.gitpulse.desktop.forge.gitlab`)
//! with `GITLAB_TOKEN` / `GL_TOKEN` environment fallback. Zero proxy/relay coupling.

use super::{
    forge_http_request, lookup_forge_token, validate_https_api_base, ForgeHttpResponse, ForgeIssue,
    ForgeKind, ForgeNoteReceipt, ForgePage, ForgePageRequest, ForgePipelineRun, ForgeProvider,
    ForgePullRequest, ForgeRepoRef,
};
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

    fn get_json(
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
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "GitLab API returned HTTP {} for {}",
                resp.status, repo.full_path
            )));
        }
        Ok(resp)
    }

    fn build_paged_suffix(
        base: &str,
        page: &ForgePageRequest,
        default_per_page: u32,
    ) -> Result<String, CommandError> {
        let per_page = page.per_page.unwrap_or(default_per_page).clamp(1, 100);
        let sep = if base.contains('?') { '&' } else { '?' };
        let mut suffix = format!("{base}{sep}per_page={per_page}");
        if let Some(ref raw_cursor) = page.cursor {
            let trimmed = raw_cursor.trim();
            if !trimmed.is_empty() {
                let page_num = validate_gitlab_page_cursor(trimmed)?;
                suffix.push_str(&format!("&page={page_num}"));
            }
        }
        Ok(suffix)
    }
}

/// Validates a GitLab `page` pagination cursor, allowing only positive integers (`>= 1`).
pub fn validate_gitlab_page_cursor(cursor: &str) -> Result<u32, CommandError> {
    let trimmed = cursor.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err(CommandError::from(
            "Invalid GitLab pagination cursor: expected a positive integer page number",
        ));
    }
    let page = trimmed.parse::<u32>().map_err(|_| {
        CommandError::from(
            "Invalid GitLab pagination cursor: expected a positive integer page number",
        )
    })?;
    if page == 0 {
        return Err(CommandError::from(
            "Invalid GitLab pagination cursor: page number must be >= 1",
        ));
    }
    Ok(page)
}

/// Wraps parsed GitLab items with pagination metadata extracted from lowercased response headers
/// (`x-total` and `x-next-page`).
pub fn parse_gitlab_pagination<T>(
    items: Vec<T>,
    headers: &HashMap<String, String>,
) -> ForgePage<T> {
    let total_count = headers
        .get("x-total")
        .and_then(|v| v.trim().parse::<u64>().ok());
    let next_cursor = headers
        .get("x-next-page")
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
        .and_then(|v| validate_gitlab_page_cursor(v).ok())
        .map(|page| page.to_string());
    let truncated =
        next_cursor.is_some() || total_count.is_some_and(|total| total > items.len() as u64);
    ForgePage {
        items,
        total_count,
        next_cursor,
        truncated,
    }
}

impl ForgeProvider for GitLabProvider {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitLab
    }

    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
        page: &ForgePageRequest,
    ) -> Result<ForgePage<ForgePullRequest>, CommandError> {
        let suffix = Self::build_paged_suffix("merge_requests?state=opened", page, 30)?;
        let resp = self.get_json(repo, &suffix)?;
        let items = parse_gitlab_mrs(&resp.body)?;
        Ok(parse_gitlab_pagination(items, &resp.headers))
    }

    fn list_pipelines(
        &self,
        repo: &ForgeRepoRef,
        page: &ForgePageRequest,
    ) -> Result<ForgePage<ForgePipelineRun>, CommandError> {
        let suffix = Self::build_paged_suffix("pipelines", page, 20)?;
        let resp = self.get_json(repo, &suffix)?;
        let items = parse_gitlab_pipelines(&resp.body)?;
        Ok(parse_gitlab_pagination(items, &resp.headers))
    }

    fn list_issues(
        &self,
        repo: &ForgeRepoRef,
        page: &ForgePageRequest,
    ) -> Result<ForgePage<ForgeIssue>, CommandError> {
        let suffix = Self::build_paged_suffix("issues?state=opened", page, 30)?;
        let resp = self.get_json(repo, &suffix)?;
        let items = parse_gitlab_issues(&resp.body)?;
        Ok(parse_gitlab_pagination(items, &resp.headers))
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
    fn parses_gitlab_x_total_and_x_next_page_headers() {
        let mut headers = HashMap::new();
        headers.insert("x-total".to_string(), "142".to_string());
        headers.insert("x-next-page".to_string(), "2".to_string());
        let page = parse_gitlab_pagination(vec![1u64, 2, 3], &headers);
        assert_eq!(page.total_count, Some(142));
        assert_eq!(page.next_cursor.as_deref(), Some("2"));
        assert!(page.truncated);

        // GitLab omits X-Total on collections > 10,000 items while still sending X-Next-Page.
        let mut omitted_total = HashMap::new();
        omitted_total.insert("x-next-page".to_string(), "2".to_string());
        let large_page = parse_gitlab_pagination(vec![1u64; 30], &omitted_total);
        assert_eq!(large_page.total_count, None);
        assert_eq!(large_page.next_cursor.as_deref(), Some("2"));
        assert!(large_page.truncated);

        // Complete single page with empty X-Next-Page is not truncated.
        let mut complete = HashMap::new();
        complete.insert("x-total".to_string(), "3".to_string());
        complete.insert("x-next-page".to_string(), "".to_string());
        let complete_page = parse_gitlab_pagination(vec![1u64, 2, 3], &complete);
        assert_eq!(complete_page.total_count, Some(3));
        assert_eq!(complete_page.next_cursor, None);
        assert!(!complete_page.truncated);
    }

    #[test]
    fn validates_gitlab_page_cursors_and_paged_suffixes() {
        assert_eq!(validate_gitlab_page_cursor("2").unwrap(), 2);
        assert!(validate_gitlab_page_cursor("0").is_err());
        assert!(validate_gitlab_page_cursor("-1").is_err());
        assert!(validate_gitlab_page_cursor("2&admin=true").is_err());
        assert!(validate_gitlab_page_cursor("https://evil.example").is_err());

        let suffix = GitLabProvider::build_paged_suffix(
            "merge_requests?state=opened",
            &ForgePageRequest {
                cursor: Some("3".to_string()),
                per_page: Some(50),
            },
            30,
        )
        .unwrap();
        assert_eq!(suffix, "merge_requests?state=opened&per_page=50&page=3");
    }
}
