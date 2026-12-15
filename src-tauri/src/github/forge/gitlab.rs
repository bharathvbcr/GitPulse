//! GitLab REST v4 provider (Merge Requests, Pipelines, Issues, Note posting).
//!
//! Uses SSRF-validated HTTPS endpoints and OS Keychain (`com.gitpulse.desktop.forge.gitlab`)
//! with `GITLAB_TOKEN` / `GL_TOKEN` environment fallback. Zero proxy/relay coupling.

use super::{
    forge_http_request, lookup_forge_token, validate_https_api_base, ForgeHttpResponse, ForgeIssue,
    ForgeKind, ForgeNoteReceipt, ForgePage, ForgePipelineRun, ForgeProvider, ForgePullRequest,
    ForgeRepoRef,
};
use crate::ipc_error::CommandError;
use http::Method;
use serde::Deserialize;
use url::Url;

pub const GITLAB_KEYCHAIN_SERVICE: &str = "com.gitpulse.desktop.forge.gitlab";
const GITLAB_TOKEN_ENVS: &[&str] = &["GITLAB_TOKEN", "GL_TOKEN"];
const GITLAB_MR_PER_PAGE: usize = 30;
const GITLAB_PIPELINE_PER_PAGE: usize = 20;
const GITLAB_ISSUE_PER_PAGE: usize = 30;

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

    fn get_page(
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

    fn validate_page_cursor(cursor: Option<&str>) -> Result<Option<u64>, CommandError> {
        let Some(raw) = cursor.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let page = raw
            .parse::<u64>()
            .map_err(|_| CommandError::from("Invalid GitLab pagination cursor"))?;
        if page == 0 {
            return Err(CommandError::from("GitLab page cursor must be >= 1"));
        }
        Ok(Some(page))
    }

    fn suffix_with_page(base_suffix: &str, cursor: Option<&str>) -> Result<String, CommandError> {
        match Self::validate_page_cursor(cursor)? {
            Some(page) => Ok(format!("{base_suffix}&page={page}")),
            None => Ok(base_suffix.to_string()),
        }
    }
}

/// Builds a canonical [`ForgePage`] from parsed GitLab items and captured HTTP pagination headers.
///
/// Fails closed: if GitLab omits all pagination headers (`x-next-page`, `x-total`, `link`)
/// and the returned slice filled the page limit, `truncated` is reported as `true`.
pub(crate) fn build_gitlab_page<T>(
    items: Vec<T>,
    next_page_header: Option<&str>,
    total_header: Option<u64>,
    link_header: Option<&str>,
    page_limit: usize,
    is_first_page: bool,
) -> ForgePage<T> {
    let next_from_header = next_page_header
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&n| n > 0)
        .map(|n| n.to_string());
    let next_cursor = next_from_header.or_else(|| link_header.and_then(parse_next_page_from_link));
    let metadata_missing =
        next_page_header.is_none() && total_header.is_none() && link_header.is_none();
    let truncated = if next_cursor.is_some() {
        true
    } else if let Some(total) = total_header {
        is_first_page && total > items.len() as u64
    } else if metadata_missing {
        items.len() >= page_limit
    } else {
        false
    };
    ForgePage {
        items,
        truncated,
        total_count: total_header,
        next_cursor,
    }
}

fn parse_next_page_from_link(link: &str) -> Option<String> {
    for part in link.split(',') {
        let mut sections = part.split(';');
        let url_part = sections.next()?.trim();
        let is_next = sections.any(|s| s.trim().eq_ignore_ascii_case("rel=\"next\""));
        if !is_next {
            continue;
        }
        let raw_url = url_part.strip_prefix('<')?.strip_suffix('>')?;
        let parsed = Url::parse(raw_url).ok()?;
        for (k, v) in parsed.query_pairs() {
            if k == "page" {
                let page = v.trim().parse::<u64>().ok().filter(|&n| n > 0)?;
                return Some(page.to_string());
            }
        }
    }
    None
}

impl ForgeProvider for GitLabProvider {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitLab
    }

    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
        cursor: Option<&str>,
    ) -> Result<ForgePage<ForgePullRequest>, CommandError> {
        let suffix = Self::suffix_with_page(
            &format!("merge_requests?state=opened&per_page={GITLAB_MR_PER_PAGE}"),
            cursor,
        )?;
        let resp = self.get_page(repo, &suffix)?;
        let items = parse_gitlab_mrs(&resp.body)?;
        Ok(build_gitlab_page(
            items,
            resp.next_page.as_deref(),
            resp.total,
            resp.link.as_deref(),
            GITLAB_MR_PER_PAGE,
            cursor.is_none(),
        ))
    }

    fn list_pipelines(
        &self,
        repo: &ForgeRepoRef,
        cursor: Option<&str>,
    ) -> Result<ForgePage<ForgePipelineRun>, CommandError> {
        let suffix = Self::suffix_with_page(
            &format!("pipelines?per_page={GITLAB_PIPELINE_PER_PAGE}"),
            cursor,
        )?;
        let resp = self.get_page(repo, &suffix)?;
        let items = parse_gitlab_pipelines(&resp.body)?;
        Ok(build_gitlab_page(
            items,
            resp.next_page.as_deref(),
            resp.total,
            resp.link.as_deref(),
            GITLAB_PIPELINE_PER_PAGE,
            cursor.is_none(),
        ))
    }

    fn list_issues(
        &self,
        repo: &ForgeRepoRef,
        cursor: Option<&str>,
    ) -> Result<ForgePage<ForgeIssue>, CommandError> {
        let suffix = Self::suffix_with_page(
            &format!("issues?state=opened&per_page={GITLAB_ISSUE_PER_PAGE}"),
            cursor,
        )?;
        let resp = self.get_page(repo, &suffix)?;
        let items = parse_gitlab_issues(&resp.body)?;
        Ok(build_gitlab_page(
            items,
            resp.next_page.as_deref(),
            resp.total,
            resp.link.as_deref(),
            GITLAB_ISSUE_PER_PAGE,
            cursor.is_none(),
        ))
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
    fn builds_gitlab_page_from_x_next_page_and_x_total_headers() {
        let page = build_gitlab_page(vec![1, 2, 3], Some("2"), Some(85), None, 30, true);
        assert!(page.truncated);
        assert_eq!(page.next_cursor.as_deref(), Some("2"));
        assert_eq!(page.total_count, Some(85));
        assert_eq!(page.items.len(), 3);

        let last_page = build_gitlab_page(vec![1, 2], None, Some(2), None, 30, true);
        assert!(!last_page.truncated);
        assert_eq!(last_page.next_cursor, None);
        assert_eq!(last_page.total_count, Some(2));
    }

    #[test]
    fn gitlab_pagination_fails_closed_when_headers_missing_at_cap_and_rejects_bad_cursors() {
        let missing_headers_full = build_gitlab_page(vec![0; 30], None, None, None, 30, true);
        assert!(missing_headers_full.truncated);
        assert_eq!(missing_headers_full.next_cursor, None);

        let from_link = build_gitlab_page(
            vec![1],
            None,
            None,
            Some("<https://gitlab.com/api/v4/projects/1/merge_requests?page=3&per_page=30>; rel=\"next\""),
            30,
            true,
        );
        assert!(from_link.truncated);
        assert_eq!(from_link.next_cursor.as_deref(), Some("3"));

        assert!(
            GitLabProvider::suffix_with_page("issues?state=opened&per_page=30", Some("2"))
                .unwrap()
                .ends_with("&page=2")
        );
        assert!(
            GitLabProvider::suffix_with_page("issues?state=opened&per_page=30", Some("0")).is_err()
        );
        assert!(GitLabProvider::suffix_with_page(
            "issues?state=opened&per_page=30",
            Some("2&state=all")
        )
        .is_err());
    }
}
