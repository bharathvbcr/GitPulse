//! GitLab REST v4 provider (Merge Requests, Pipelines, Issues, Note posting).
//!
//! Uses SSRF-validated HTTPS endpoints and OS Keychain (`com.gitpulse.desktop.forge.gitlab`)
//! with `GITLAB_TOKEN` / `GL_TOKEN` environment fallback. Zero proxy/relay coupling.

use super::{
    forge_http_request, lookup_forge_token, validate_https_api_base, ForgeHttpResponse, ForgeIssue,
    ForgeKind, ForgeListResult, ForgeNoteReceipt, ForgePipelineRun, ForgeProvider,
    ForgePullRequest, ForgeRepoRef,
};
use crate::ipc_error::CommandError;
use http::Method;
use serde::Deserialize;
use url::Url;

pub const GITLAB_KEYCHAIN_SERVICE: &str = "com.gitpulse.desktop.forge.gitlab";
const GITLAB_TOKEN_ENVS: &[&str] = &["GITLAB_TOKEN", "GL_TOKEN"];
/// Per-page size bounded at 100 items so each HTTP response stays within the 512 KiB safety cap.
pub const GITLAB_PAGE_SIZE: usize = 100;
/// Maximum pages prefetched per listing (up to 200 items total).
pub const GITLAB_MAX_PAGES: usize = 2;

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

    fn list_paginated<T, P>(
        &self,
        repo: &ForgeRepoRef,
        base_suffix: &str,
        parse: P,
    ) -> Result<ForgeListResult<T>, CommandError>
    where
        P: Fn(&[u8]) -> Result<Vec<T>, CommandError>,
    {
        collect_gitlab_pages(GITLAB_MAX_PAGES, |page| {
            let sep = if base_suffix.contains('?') { '&' } else { '?' };
            let suffix = format!("{base_suffix}{sep}per_page={GITLAB_PAGE_SIZE}&page={page}");
            let resp = self.get_page(repo, &suffix)?;
            let items = parse(&resp.body)?;
            Ok((items, resp.x_total, resp.x_next_page))
        })
    }
}

/// Fetches up to `max_pages` pages from GitLab, retaining `x-total` and stopping
/// gracefully if a follow-up page fails (keeping page-1 rows and marking `truncated: true`).
pub(crate) fn collect_gitlab_pages<T, F>(
    max_pages: usize,
    mut fetch_page: F,
) -> Result<ForgeListResult<T>, CommandError>
where
    F: FnMut(u32) -> Result<(Vec<T>, Option<usize>, Option<u32>), CommandError>,
{
    let limit = max_pages.max(1);
    let (mut items, mut total_count, mut next_page) = fetch_page(1)?;
    let mut current_page: u32 = 1;
    let mut pages_fetched: usize = 1;
    let mut stopped_early = false;

    while pages_fetched < limit {
        let Some(next) = next_page else {
            break;
        };
        if next <= current_page {
            // Malformed or looping `x-next-page` header: stop rather than re-fetching.
            next_page = None;
            break;
        }
        match fetch_page(next) {
            Ok((page_items, page_total, page_next)) => {
                items.extend(page_items);
                total_count = total_count.or(page_total);
                next_page = page_next;
                current_page = next;
                pages_fetched += 1;
            }
            Err(_) => {
                // Keep page 1's rows if page 2 fails (e.g. timeout or 512 KiB cap)
                // and report the listing as truncated.
                stopped_early = true;
                break;
            }
        }
    }

    let truncated = stopped_early
        || next_page.is_some()
        || total_count.is_some_and(|total| items.len() < total);
    if !truncated && total_count.is_none() {
        total_count = Some(items.len());
    }

    Ok(ForgeListResult {
        items,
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
    ) -> Result<ForgeListResult<ForgePullRequest>, CommandError> {
        self.list_paginated(repo, "merge_requests?state=opened", parse_gitlab_mrs)
    }

    fn list_pipelines(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<ForgeListResult<ForgePipelineRun>, CommandError> {
        self.list_paginated(repo, "pipelines", parse_gitlab_pipelines)
    }

    fn list_issues(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<ForgeListResult<ForgeIssue>, CommandError> {
        self.list_paginated(repo, "issues?state=opened", parse_gitlab_issues)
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
    fn collect_gitlab_pages_fetches_up_to_two_pages_and_respects_stop_bound() {
        // 75 items on 1 page -> exact total, not truncated.
        let single = collect_gitlab_pages(GITLAB_MAX_PAGES, |page| {
            assert_eq!(page, 1);
            Ok(((0..75).collect(), Some(75), None))
        })
        .unwrap();
        assert_eq!(single.items.len(), 75);
        assert!(!single.truncated);
        assert_eq!(single.total_count, Some(75));

        // 150 items across 2 pages -> all loaded, not truncated.
        let two_complete = collect_gitlab_pages(GITLAB_MAX_PAGES, |page| match page {
            1 => Ok(((0..100).collect(), Some(150), Some(2))),
            2 => Ok(((100..150).collect(), Some(150), None)),
            other => panic!("unexpected page {other}"),
        })
        .unwrap();
        assert_eq!(two_complete.items.len(), 150);
        assert!(!two_complete.truncated);
        assert_eq!(two_complete.total_count, Some(150));

        // 320 items with page 3 remaining -> stops after 2 pages (200 items), truncated=true.
        let mut requested = Vec::new();
        let capped = collect_gitlab_pages(GITLAB_MAX_PAGES, |page| {
            requested.push(page);
            match page {
                1 => Ok(((0..100).collect(), Some(320), Some(2))),
                2 => Ok(((100..200).collect(), Some(320), Some(3))),
                other => panic!("must not fetch page {other}"),
            }
        })
        .unwrap();
        assert_eq!(requested, vec![1, 2]);
        assert_eq!(capped.items.len(), 200);
        assert!(capped.truncated);
        assert_eq!(capped.total_count, Some(320));

        // Page 2 failure -> preserves page 1's 100 items and marks truncated=true.
        let partial = collect_gitlab_pages(GITLAB_MAX_PAGES, |page| match page {
            1 => Ok(((0..100).collect(), Some(250), Some(2))),
            2 => Err(CommandError::from(
                "Forge HTTP response exceeded 512 KiB safety cap",
            )),
            other => panic!("unexpected page {other}"),
        })
        .unwrap();
        assert_eq!(partial.items.len(), 100);
        assert!(partial.truncated);
        assert_eq!(partial.total_count, Some(250));
    }
}
