//! Bitbucket 2.0 REST provider (Pull Requests, Diffstat, Comments, Issues, Pipelines).
//!
//! Uses SSRF-validated `https://api.bitbucket.org/2.0` endpoints and OS Keychain
//! (`com.gitpulse.desktop.forge.bitbucket`) with `BITBUCKET_TOKEN` / `BITBUCKET_APP_PASSWORD` fallback.

use super::{
    clamp_page_size, forge_http_request, lookup_forge_token, validate_cursor_url,
    validate_https_api_base, ForgeIssue, ForgeKind, ForgeNoteReceipt, ForgePipelineRun,
    ForgeProvider, ForgePullRequest, ForgeRepoRef, PagedForgeResult,
};
use crate::github::ReleaseInfo;
use crate::ipc_error::CommandError;
use base64::Engine;
use http::Method;
use serde::{Deserialize, Serialize};
use url::Url;

pub const BITBUCKET_KEYCHAIN_SERVICE: &str = "com.gitpulse.desktop.forge.bitbucket";
const BITBUCKET_TOKEN_ENVS: &[&str] = &["BITBUCKET_TOKEN", "BITBUCKET_APP_PASSWORD"];

/// One file entry from Bitbucket's `GET /pullrequests/{id}/diffstat` endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BitbucketDiffStatEntry {
    pub path: String,
    pub status: String,
    pub lines_added: u64,
    pub lines_removed: u64,
}

/// Bitbucket 2.0 REST [`ForgeProvider`] implementation.
#[derive(Debug, Default, Clone)]
pub struct BitbucketProvider;

impl BitbucketProvider {
    pub fn new() -> Self {
        Self
    }

    pub fn repo_endpoint(repo: &ForgeRepoRef, suffix: &str) -> Result<Url, CommandError> {
        let raw = format!(
            "https://api.bitbucket.org/2.0/repositories/{}/{}/{suffix}",
            repo.owner, repo.name
        );
        validate_https_api_base(&raw)
    }

    /// Formats either `Bearer <token>` or `Basic <base64(user:app_password)>` when the stored
    /// credential is in `username:app_password` form.
    fn auth_header_value(host: &str) -> Option<String> {
        let raw = lookup_forge_token(BITBUCKET_KEYCHAIN_SERVICE, host, BITBUCKET_TOKEN_ENVS)?;
        if raw.contains(':') {
            let encoded = base64::engine::general_purpose::STANDARD.encode(raw.as_bytes());
            Some(format!("Basic {encoded}"))
        } else {
            Some(format!("Bearer {}", raw.as_str()))
        }
    }

    fn get_url_json(&self, repo: &ForgeRepoRef, url: Url) -> Result<Vec<u8>, CommandError> {
        let auth = Self::auth_header_value(&repo.host);
        let mut headers = Vec::new();
        if let Some(ref value) = auth {
            headers.push(("Authorization", value.as_str(), true));
        }
        let resp = forge_http_request(Method::GET, url, &headers, None)?;
        if resp.status == 401 || resp.status == 403 {
            return Err(CommandError::from(format!(
                "Bitbucket authentication required for {} (HTTP {}). Store a token in Keychain or set BITBUCKET_TOKEN.",
                repo.slug(),
                resp.status
            )));
        }
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "Bitbucket API returned HTTP {} for {}",
                resp.status,
                repo.slug()
            )));
        }
        Ok(resp.body)
    }

    fn resolve_page_url(
        repo: &ForgeRepoRef,
        suffix: &str,
        page_token: Option<&str>,
    ) -> Result<Url, CommandError> {
        if let Some(cursor) = page_token.map(str::trim).filter(|s| !s.is_empty()) {
            return validate_cursor_url(cursor, "api.bitbucket.org");
        }
        Self::repo_endpoint(repo, suffix)
    }

    /// Fetches per-file diffstat for a Bitbucket pull request.
    pub fn fetch_pr_diffstat(
        &self,
        repo: &ForgeRepoRef,
        pr_id: u64,
    ) -> Result<Vec<BitbucketDiffStatEntry>, CommandError> {
        let url = Self::repo_endpoint(repo, &format!("pullrequests/{pr_id}/diffstat?pagelen=100"))?;
        let body = self.get_url_json(repo, url)?;
        parse_bitbucket_diffstat(&body)
    }
}

impl ForgeProvider for BitbucketProvider {
    fn kind(&self) -> ForgeKind {
        ForgeKind::Bitbucket
    }

    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
        page_token: Option<&str>,
        page_size: Option<usize>,
    ) -> Result<PagedForgeResult<ForgePullRequest>, CommandError> {
        let pagelen = clamp_page_size(page_size, 30);
        let url = Self::resolve_page_url(
            repo,
            &format!("pullrequests?state=OPEN&pagelen={pagelen}"),
            page_token,
        )?;
        let body = self.get_url_json(repo, url)?;
        parse_bitbucket_prs_paged(&body)
    }

    fn list_pipelines(
        &self,
        repo: &ForgeRepoRef,
        page_token: Option<&str>,
        page_size: Option<usize>,
    ) -> Result<PagedForgeResult<ForgePipelineRun>, CommandError> {
        let pagelen = clamp_page_size(page_size, 20);
        let url = Self::resolve_page_url(
            repo,
            &format!("pipelines/?pagelen={pagelen}&sort=-created_on"),
            page_token,
        )?;
        let body = self.get_url_json(repo, url)?;
        parse_bitbucket_pipelines_paged(&body)
    }

    fn list_issues(
        &self,
        repo: &ForgeRepoRef,
        page_token: Option<&str>,
        page_size: Option<usize>,
    ) -> Result<PagedForgeResult<ForgeIssue>, CommandError> {
        let pagelen = clamp_page_size(page_size, 30);
        let url = Self::resolve_page_url(repo, &format!("issues?pagelen={pagelen}"), page_token)?;
        let body = self.get_url_json(repo, url)?;
        parse_bitbucket_issues_paged(&body)
    }

    fn list_releases(
        &self,
        repo: &ForgeRepoRef,
        page_token: Option<&str>,
        page_size: Option<usize>,
    ) -> Result<PagedForgeResult<ReleaseInfo>, CommandError> {
        let pagelen = clamp_page_size(page_size, 20);
        let url = Self::resolve_page_url(
            repo,
            &format!("refs/tags?pagelen={pagelen}&sort=-target.date"),
            page_token,
        )?;
        let body = self.get_url_json(repo, url)?;
        parse_bitbucket_tags_paged(&body, &repo.html_url())
    }

    fn post_note(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        body: &str,
    ) -> Result<ForgeNoteReceipt, CommandError> {
        let trimmed = body.trim();
        if trimmed.is_empty() {
            return Err(CommandError::from("Bitbucket comment body cannot be empty"));
        }
        let auth = Self::auth_header_value(&repo.host).ok_or_else(|| {
            CommandError::from(
                "Posting a Bitbucket comment requires a token in Keychain or BITBUCKET_TOKEN",
            )
        })?;
        let url = Self::repo_endpoint(repo, &format!("pullrequests/{pr_number}/comments"))?;
        let payload = serde_json::json!({ "content": { "raw": trimmed } });
        let headers = [("Authorization", auth.as_str(), true)];
        let resp = forge_http_request(Method::POST, url, &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "Bitbucket comment post failed with HTTP {}",
                resp.status
            )));
        }
        parse_bitbucket_comment(&resp.body)
    }
}

#[derive(Debug, Deserialize)]
struct BbPage<T> {
    #[serde(default = "Vec::new")]
    values: Vec<T>,
    #[serde(default)]
    next: Option<String>,
    #[serde(default)]
    size: Option<u64>,
}

fn sanitize_bb_next(next: Option<String>) -> Option<String> {
    next.and_then(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        validate_cursor_url(trimmed, "api.bitbucket.org")
            .ok()
            .map(|u| u.to_string())
    })
}

#[derive(Debug, Deserialize)]
struct BbTagTarget {
    #[serde(default)]
    date: String,
}

#[derive(Debug, Deserialize)]
struct BbTagRaw {
    #[serde(default)]
    name: String,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    target: Option<BbTagTarget>,
    #[serde(default)]
    links: Option<BbLinks>,
}

#[derive(Debug, Deserialize)]
struct BbHref {
    #[serde(default)]
    href: String,
}

#[derive(Debug, Deserialize)]
struct BbLinks {
    #[serde(default)]
    html: Option<BbHref>,
}

#[derive(Debug, Deserialize)]
struct BbBranch {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct BbEndpoint {
    #[serde(default)]
    branch: Option<BbBranch>,
}

#[derive(Debug, Deserialize)]
struct BbAuthor {
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    nickname: String,
}

#[derive(Debug, Deserialize)]
struct BbPrRaw {
    id: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    source: Option<BbEndpoint>,
    #[serde(default)]
    destination: Option<BbEndpoint>,
    #[serde(default)]
    links: Option<BbLinks>,
    #[serde(default)]
    created_on: String,
    #[serde(default)]
    updated_on: String,
    #[serde(default)]
    author: Option<BbAuthor>,
}

#[derive(Debug, Deserialize)]
struct BbDiffPath {
    #[serde(default)]
    path: String,
}

#[derive(Debug, Deserialize)]
struct BbDiffStatRaw {
    #[serde(default)]
    status: String,
    #[serde(default)]
    lines_added: u64,
    #[serde(default)]
    lines_removed: u64,
    #[serde(default)]
    new: Option<BbDiffPath>,
    #[serde(default)]
    old: Option<BbDiffPath>,
}

#[derive(Debug, Deserialize)]
struct BbIssueRaw {
    id: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    priority: String,
    #[serde(default)]
    links: Option<BbLinks>,
    #[serde(default)]
    updated_on: String,
    #[serde(default)]
    reporter: Option<BbAuthor>,
}

#[derive(Debug, Deserialize)]
struct BbPipelineStateResult {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct BbPipelineState {
    #[serde(default)]
    name: String,
    #[serde(default)]
    result: Option<BbPipelineStateResult>,
}

#[derive(Debug, Deserialize)]
struct BbPipelineCommit {
    #[serde(default)]
    hash: String,
}

#[derive(Debug, Deserialize)]
struct BbPipelineTarget {
    #[serde(default)]
    ref_name: String,
    #[serde(default)]
    commit: Option<BbPipelineCommit>,
}

#[derive(Debug, Deserialize)]
struct BbPipelineRaw {
    #[serde(default)]
    build_number: u64,
    #[serde(default)]
    state: Option<BbPipelineState>,
    #[serde(default)]
    target: Option<BbPipelineTarget>,
    #[serde(default)]
    created_on: String,
    #[serde(default)]
    completed_on: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BbCommentContent {
    #[serde(default)]
    raw: String,
}

#[derive(Debug, Deserialize)]
struct BbCommentRaw {
    id: u64,
    #[serde(default)]
    content: Option<BbCommentContent>,
    #[serde(default)]
    links: Option<BbLinks>,
}

pub fn parse_bitbucket_prs(bytes: &[u8]) -> Result<Vec<ForgePullRequest>, CommandError> {
    parse_bitbucket_prs_paged(bytes).map(|page| page.items)
}

pub fn parse_bitbucket_prs_paged(
    bytes: &[u8],
) -> Result<PagedForgeResult<ForgePullRequest>, CommandError> {
    let page: BbPage<BbPrRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket PR JSON: {e}")))?;
    let next_cursor = sanitize_bb_next(page.next);
    let items = page
        .values
        .into_iter()
        .map(|pr| {
            let author = pr
                .author
                .map(|a| {
                    if !a.nickname.is_empty() {
                        a.nickname
                    } else {
                        a.display_name
                    }
                })
                .unwrap_or_default();
            ForgePullRequest {
                number: pr.id,
                title: pr.title,
                state: pr.state.to_ascii_uppercase(),
                head_ref: pr
                    .source
                    .and_then(|s| s.branch)
                    .map(|b| b.name)
                    .unwrap_or_default(),
                base_ref: pr
                    .destination
                    .and_then(|d| d.branch)
                    .map(|b| b.name)
                    .unwrap_or_default(),
                url: pr
                    .links
                    .and_then(|l| l.html)
                    .map(|h| h.href)
                    .unwrap_or_default(),
                is_draft: false,
                ci_status: String::new(),
                created_at: pr.created_on,
                updated_at: pr.updated_on,
                author,
            }
        })
        .collect();
    Ok(PagedForgeResult {
        items,
        truncated: next_cursor.is_some(),
        next_cursor,
        total_count: page.size,
    })
}

pub fn parse_bitbucket_diffstat(bytes: &[u8]) -> Result<Vec<BitbucketDiffStatEntry>, CommandError> {
    let page: BbPage<BbDiffStatRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket diffstat JSON: {e}")))?;
    Ok(page
        .values
        .into_iter()
        .map(|entry| {
            let path = entry
                .new
                .map(|p| p.path)
                .filter(|p| !p.is_empty())
                .or_else(|| entry.old.map(|p| p.path))
                .unwrap_or_default();
            BitbucketDiffStatEntry {
                path,
                status: entry.status,
                lines_added: entry.lines_added,
                lines_removed: entry.lines_removed,
            }
        })
        .collect())
}

pub fn parse_bitbucket_issues(bytes: &[u8]) -> Result<Vec<ForgeIssue>, CommandError> {
    parse_bitbucket_issues_paged(bytes).map(|page| page.items)
}

pub fn parse_bitbucket_issues_paged(
    bytes: &[u8],
) -> Result<PagedForgeResult<ForgeIssue>, CommandError> {
    let page: BbPage<BbIssueRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket issues JSON: {e}")))?;
    let next_cursor = sanitize_bb_next(page.next);
    let items = page
        .values
        .into_iter()
        .map(|issue| {
            let mut labels = Vec::new();
            if !issue.kind.is_empty() {
                labels.push(issue.kind);
            }
            if !issue.priority.is_empty() {
                labels.push(issue.priority);
            }
            let author = issue
                .reporter
                .map(|r| {
                    if !r.nickname.is_empty() {
                        r.nickname
                    } else {
                        r.display_name
                    }
                })
                .unwrap_or_default();
            ForgeIssue {
                number: issue.id,
                title: issue.title,
                state: issue.state.to_ascii_uppercase(),
                url: issue
                    .links
                    .and_then(|l| l.html)
                    .map(|h| h.href)
                    .unwrap_or_default(),
                labels,
                updated_at: issue.updated_on,
                author,
            }
        })
        .collect();
    Ok(PagedForgeResult {
        items,
        truncated: next_cursor.is_some(),
        next_cursor,
        total_count: page.size,
    })
}

pub fn parse_bitbucket_pipelines(bytes: &[u8]) -> Result<Vec<ForgePipelineRun>, CommandError> {
    parse_bitbucket_pipelines_paged(bytes).map(|page| page.items)
}

pub fn parse_bitbucket_pipelines_paged(
    bytes: &[u8],
) -> Result<PagedForgeResult<ForgePipelineRun>, CommandError> {
    let page: BbPage<BbPipelineRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket pipelines JSON: {e}")))?;
    let next_cursor = sanitize_bb_next(page.next);
    let items = page
        .values
        .into_iter()
        .map(|p| {
            let state_name = p
                .state
                .as_ref()
                .map(|s| s.name.as_str())
                .unwrap_or("UNKNOWN");
            let result_name = p
                .state
                .as_ref()
                .and_then(|s| s.result.as_ref())
                .map(|r| r.name.as_str())
                .unwrap_or("");
            let (status, conclusion) = match (state_name, result_name) {
                ("COMPLETED", "SUCCESSFUL") => ("completed", "success"),
                ("COMPLETED", "FAILED" | "ERROR") => ("completed", "failure"),
                ("COMPLETED", "STOPPED") => ("completed", "cancelled"),
                ("IN_PROGRESS", _) => ("in_progress", ""),
                ("PENDING", _) => ("queued", ""),
                _ => ("completed", "neutral"),
            };
            ForgePipelineRun {
                id: p.build_number,
                name: format!("Build #{}", p.build_number),
                status: status.to_string(),
                conclusion: conclusion.to_string(),
                branch: p
                    .target
                    .as_ref()
                    .map(|t| t.ref_name.clone())
                    .unwrap_or_default(),
                sha: p
                    .target
                    .and_then(|t| t.commit)
                    .map(|c| c.hash)
                    .unwrap_or_default(),
                url: String::new(),
                created_at: p.created_on.clone(),
                updated_at: p.completed_on.unwrap_or(p.created_on),
            }
        })
        .collect();
    Ok(PagedForgeResult {
        items,
        truncated: next_cursor.is_some(),
        next_cursor,
        total_count: page.size,
    })
}

pub fn parse_bitbucket_tags_paged(
    bytes: &[u8],
    base_html_url: &str,
) -> Result<PagedForgeResult<ReleaseInfo>, CommandError> {
    let page: BbPage<BbTagRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket tags JSON: {e}")))?;
    let next_cursor = sanitize_bb_next(page.next);
    let items = page
        .values
        .into_iter()
        .enumerate()
        .map(|(idx, tag)| {
            let tag_name = tag.name.trim().to_string();
            let summary = tag
                .message
                .as_deref()
                .and_then(|m| m.lines().next())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| tag_name.clone());
            let date = tag.target.map(|t| t.date).unwrap_or_default();
            let url = tag
                .links
                .and_then(|l| l.html)
                .map(|h| h.href)
                .filter(|u| !u.trim().is_empty())
                .unwrap_or_else(|| {
                    if tag_name.is_empty() {
                        format!("{base_html_url}/downloads/?tab=tags")
                    } else {
                        format!(
                            "{base_html_url}/src/{}",
                            crate::github::percent_encode_tag(&tag_name)
                        )
                    }
                });
            ReleaseInfo {
                tag_name,
                name: summary,
                is_draft: false,
                is_prerelease: false,
                is_latest: idx == 0,
                published_at: date.clone(),
                created_at: date,
                url,
            }
        })
        .collect();
    Ok(PagedForgeResult {
        items,
        truncated: next_cursor.is_some(),
        next_cursor,
        total_count: page.size,
    })
}

pub fn parse_bitbucket_comment(bytes: &[u8]) -> Result<ForgeNoteReceipt, CommandError> {
    let raw: BbCommentRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket comment JSON: {e}")))?;
    Ok(ForgeNoteReceipt {
        id: raw.id.to_string(),
        url: raw.links.and_then(|l| l.html).map(|h| h.href),
        body: raw.content.map(|c| c.raw).unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bitbucket_prs_diffstat_issues_and_comments() {
        let prs = parse_bitbucket_prs(
            br#"{"values":[{
                "id": 12,
                "title": "Add Bitbucket provider",
                "state": "OPEN",
                "source": {"branch": {"name": "feat/bb"}},
                "destination": {"branch": {"name": "main"}},
                "links": {"html": {"href": "https://bitbucket.org/acme/app/pull-requests/12"}},
                "created_on": "2026-02-01T10:00:00Z",
                "updated_on": "2026-02-01T11:00:00Z",
                "author": {"nickname": "linus", "display_name": "Linus"}
            }]}"#,
        )
        .unwrap();
        assert_eq!(prs.len(), 1);
        assert_eq!(prs[0].number, 12);
        assert_eq!(prs[0].head_ref, "feat/bb");
        assert_eq!(prs[0].base_ref, "main");
        assert_eq!(prs[0].author, "linus");

        let diffstat = parse_bitbucket_diffstat(
            br#"{"values":[{"status":"modified","lines_added":14,"lines_removed":3,"new":{"path":"src/lib.rs"}}]}"#,
        )
        .unwrap();
        assert_eq!(diffstat.len(), 1);
        assert_eq!(diffstat[0].path, "src/lib.rs");
        assert_eq!(diffstat[0].lines_added, 14);

        let issues = parse_bitbucket_issues(
            br#"{"values":[{"id":5,"title":"Memory leak","state":"new","kind":"bug","priority":"major","updated_on":"2026-02-02T00:00:00Z","reporter":{"nickname":"ada"}}]}"#,
        )
        .unwrap();
        assert_eq!(issues[0].number, 5);
        assert_eq!(issues[0].labels, vec!["bug", "major"]);

        let comment = parse_bitbucket_comment(
            br#"{"id":77,"content":{"raw":"Looks solid"},"links":{"html":{"href":"https://bitbucket.org/acme/app/pull-requests/12#comment-77"}}}"#,
        )
        .unwrap();
        assert_eq!(comment.id, "77");
        assert_eq!(comment.body, "Looks solid");

        let tags_page = parse_bitbucket_tags_paged(
            br#"{
                "size": 48,
                "next": "https://api.bitbucket.org/2.0/repositories/acme/app/refs/tags?page=2",
                "values": [{
                    "name": "v2.14.0",
                    "message": "Release 2.14.0\nMore notes",
                    "target": {"date": "2026-02-18T12:00:00Z"},
                    "links": {"html": {"href": "https://bitbucket.org/acme/app/commits/tag/v2.14.0"}}
                }]
            }"#,
            "https://bitbucket.org/acme/app",
        )
        .unwrap();
        assert_eq!(tags_page.items.len(), 1);
        assert_eq!(tags_page.items[0].tag_name, "v2.14.0");
        assert_eq!(tags_page.items[0].name, "Release 2.14.0");
        assert!(tags_page.items[0].is_latest);
        assert_eq!(tags_page.total_count, Some(48));
        assert!(tags_page.truncated);
        assert_eq!(
            tags_page.next_cursor.as_deref(),
            Some("https://api.bitbucket.org/2.0/repositories/acme/app/refs/tags?page=2")
        );

        let evil_next = parse_bitbucket_tags_paged(
            br#"{"next":"https://evil.example.com/steal","values":[]}"#,
            "https://bitbucket.org/acme/app",
        )
        .unwrap();
        assert_eq!(evil_next.next_cursor, None);
        assert!(!evil_next.truncated);
    }
}
