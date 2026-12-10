//! Bitbucket 2.0 REST provider (Pull Requests, Diffstat, Comments, Issues, Pipelines).
//!
//! Uses SSRF-validated `https://api.bitbucket.org/2.0` endpoints and OS Keychain
//! (`com.gitpulse.desktop.forge.bitbucket`) with `BITBUCKET_TOKEN` / `BITBUCKET_APP_PASSWORD` fallback.

use super::{
    forge_http_request, lookup_forge_token, validate_https_api_base, ForgeIssue, ForgeKind,
    ForgeListResult, ForgeNoteReceipt, ForgePipelineRun, ForgeProvider, ForgePullRequest,
    ForgeRepoRef,
};
use crate::ipc_error::CommandError;
use base64::Engine;
use http::Method;
use serde::{Deserialize, Serialize};
use url::Url;

pub const BITBUCKET_KEYCHAIN_SERVICE: &str = "com.gitpulse.desktop.forge.bitbucket";
const BITBUCKET_TOKEN_ENVS: &[&str] = &["BITBUCKET_TOKEN", "BITBUCKET_APP_PASSWORD"];
const BITBUCKET_API_HOST: &str = "api.bitbucket.org";
/// Per-page size bounded at 100 items so each HTTP response stays within the 512 KiB safety cap.
pub const BITBUCKET_PAGE_SIZE: usize = 100;
/// Maximum pages prefetched per listing (up to 200 items total).
pub const BITBUCKET_MAX_PAGES: usize = 2;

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

    fn get_json(&self, repo: &ForgeRepoRef, suffix: &str) -> Result<Vec<u8>, CommandError> {
        let url = Self::repo_endpoint(repo, suffix)?;
        self.get_url_json(repo, url)
    }

    fn list_paginated<T, P>(
        &self,
        repo: &ForgeRepoRef,
        suffix: &str,
        parse: P,
    ) -> Result<ForgeListResult<T>, CommandError>
    where
        P: Fn(&[u8]) -> Result<BitbucketParsedPage<T>, CommandError>,
    {
        let initial_url = Self::repo_endpoint(repo, suffix)?;
        collect_bitbucket_pages(BITBUCKET_MAX_PAGES, initial_url, |url| {
            let body = self.get_url_json(repo, url)?;
            parse(&body)
        })
    }

    /// Fetches per-file diffstat for a Bitbucket pull request.
    pub fn fetch_pr_diffstat(
        &self,
        repo: &ForgeRepoRef,
        pr_id: u64,
    ) -> Result<Vec<BitbucketDiffStatEntry>, CommandError> {
        let body = self.get_json(repo, &format!("pullrequests/{pr_id}/diffstat?pagelen=100"))?;
        parse_bitbucket_diffstat(&body)
    }
}

pub(crate) struct BitbucketParsedPage<T> {
    pub items: Vec<T>,
    pub size: Option<usize>,
    pub next: Option<String>,
}

/// Validates a Bitbucket `next` pagination URL against SSRF and ensures it stays
/// on `api.bitbucket.org` so credentials are never forwarded to another host.
pub(crate) fn validate_bitbucket_next_url(raw_next: &str) -> Result<Url, CommandError> {
    let url = validate_https_api_base(raw_next)?;
    if !url
        .host_str()
        .is_some_and(|h| h.eq_ignore_ascii_case(BITBUCKET_API_HOST))
    {
        return Err(CommandError::from(
            "Refusing Bitbucket pagination URL pointing outside api.bitbucket.org",
        ));
    }
    Ok(url)
}

/// Fetches up to `max_pages` Bitbucket pages, validating each `next` link with
/// [`validate_bitbucket_next_url`] and stopping gracefully if a follow-up page fails.
pub(crate) fn collect_bitbucket_pages<T, F>(
    max_pages: usize,
    initial_url: Url,
    mut fetch_url: F,
) -> Result<ForgeListResult<T>, CommandError>
where
    F: FnMut(Url) -> Result<BitbucketParsedPage<T>, CommandError>,
{
    let limit = max_pages.max(1);
    let first = fetch_url(initial_url)?;
    let mut items = first.items;
    let mut total_count = first.size;
    let mut next_raw = first.next;
    let mut pages_fetched: usize = 1;
    let mut stopped_early = false;

    while pages_fetched < limit {
        let Some(candidate) = next_raw
            .take()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        else {
            break;
        };
        let next_url = match validate_bitbucket_next_url(&candidate) {
            Ok(url) => url,
            Err(_) => {
                stopped_early = true;
                break;
            }
        };
        match fetch_url(next_url) {
            Ok(page) => {
                items.extend(page.items);
                total_count = total_count.or(page.size);
                next_raw = page.next;
                pages_fetched += 1;
            }
            Err(_) => {
                stopped_early = true;
                break;
            }
        }
    }

    let has_next = next_raw.as_deref().is_some_and(|s| !s.trim().is_empty());
    let truncated =
        stopped_early || has_next || total_count.is_some_and(|total| items.len() < total);
    if !truncated && total_count.is_none() {
        total_count = Some(items.len());
    }

    Ok(ForgeListResult {
        items,
        truncated,
        total_count,
    })
}

impl ForgeProvider for BitbucketProvider {
    fn kind(&self) -> ForgeKind {
        ForgeKind::Bitbucket
    }

    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<ForgeListResult<ForgePullRequest>, CommandError> {
        self.list_paginated(
            repo,
            &format!("pullrequests?state=OPEN&pagelen={BITBUCKET_PAGE_SIZE}"),
            parse_bitbucket_prs_page,
        )
    }

    fn list_pipelines(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<ForgeListResult<ForgePipelineRun>, CommandError> {
        self.list_paginated(
            repo,
            &format!("pipelines/?pagelen={BITBUCKET_PAGE_SIZE}&sort=-created_on"),
            parse_bitbucket_pipelines_page,
        )
    }

    fn list_issues(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<ForgeListResult<ForgeIssue>, CommandError> {
        self.list_paginated(
            repo,
            &format!("issues?pagelen={BITBUCKET_PAGE_SIZE}"),
            parse_bitbucket_issues_page,
        )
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
    size: Option<usize>,
    #[serde(default)]
    next: Option<String>,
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
    Ok(parse_bitbucket_prs_page(bytes)?.items)
}

pub(crate) fn parse_bitbucket_prs_page(
    bytes: &[u8],
) -> Result<BitbucketParsedPage<ForgePullRequest>, CommandError> {
    let page: BbPage<BbPrRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket PR JSON: {e}")))?;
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
    Ok(BitbucketParsedPage {
        items,
        size: page.size,
        next: page.next,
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
    Ok(parse_bitbucket_issues_page(bytes)?.items)
}

pub(crate) fn parse_bitbucket_issues_page(
    bytes: &[u8],
) -> Result<BitbucketParsedPage<ForgeIssue>, CommandError> {
    let page: BbPage<BbIssueRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket issues JSON: {e}")))?;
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
    Ok(BitbucketParsedPage {
        items,
        size: page.size,
        next: page.next,
    })
}

pub fn parse_bitbucket_pipelines(bytes: &[u8]) -> Result<Vec<ForgePipelineRun>, CommandError> {
    Ok(parse_bitbucket_pipelines_page(bytes)?.items)
}

pub(crate) fn parse_bitbucket_pipelines_page(
    bytes: &[u8],
) -> Result<BitbucketParsedPage<ForgePipelineRun>, CommandError> {
    let page: BbPage<BbPipelineRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket pipelines JSON: {e}")))?;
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
    Ok(BitbucketParsedPage {
        items,
        size: page.size,
        next: page.next,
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
    }

    #[test]
    fn parses_bitbucket_size_and_next_metadata() {
        let page = parse_bitbucket_prs_page(
            br#"{
                "size": 240,
                "next": "https://api.bitbucket.org/2.0/repositories/acme/app/pullrequests?page=2&pagelen=100",
                "values": [{
                    "id": 12,
                    "title": "Add pagination",
                    "state": "OPEN"
                }]
            }"#,
        )
        .unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.size, Some(240));
        assert_eq!(
            page.next.as_deref(),
            Some("https://api.bitbucket.org/2.0/repositories/acme/app/pullrequests?page=2&pagelen=100")
        );
    }

    #[test]
    fn validate_bitbucket_next_url_enforces_https_and_bitbucket_host() {
        assert!(validate_bitbucket_next_url(
            "https://api.bitbucket.org/2.0/repositories/acme/app/pullrequests?page=2"
        )
        .is_ok());
        assert!(validate_bitbucket_next_url(
            "http://api.bitbucket.org/2.0/repositories/acme/app/pullrequests?page=2"
        )
        .is_err());
        assert!(validate_bitbucket_next_url("https://127.0.0.1/2.0/next").is_err());
        assert!(validate_bitbucket_next_url("https://evil.example/2.0/next").is_err());
    }

    #[test]
    fn collect_bitbucket_pages_follows_up_to_two_pages_and_stops_safely() {
        let initial = Url::parse(
            "https://api.bitbucket.org/2.0/repositories/acme/app/pullrequests?state=OPEN&pagelen=100",
        )
        .unwrap();
        let page2 = "https://api.bitbucket.org/2.0/repositories/acme/app/pullrequests?state=OPEN&pagelen=100&page=2";
        let page3 = "https://api.bitbucket.org/2.0/repositories/acme/app/pullrequests?state=OPEN&pagelen=100&page=3";

        // 140 items across 2 pages -> complete, not truncated.
        let complete = collect_bitbucket_pages(BITBUCKET_MAX_PAGES, initial.clone(), |url| {
            if url.as_str() == initial.as_str() {
                Ok(BitbucketParsedPage {
                    items: (0..100).collect(),
                    size: Some(140),
                    next: Some(page2.to_string()),
                })
            } else {
                assert_eq!(url.as_str(), page2);
                Ok(BitbucketParsedPage {
                    items: (100..140).collect(),
                    size: Some(140),
                    next: None,
                })
            }
        })
        .unwrap();
        assert_eq!(complete.items.len(), 140);
        assert!(!complete.truncated);
        assert_eq!(complete.total_count, Some(140));

        // 310 items with page 3 remaining -> stops at 200 items, truncated=true.
        let mut calls = 0;
        let capped = collect_bitbucket_pages(BITBUCKET_MAX_PAGES, initial.clone(), |url| {
            calls += 1;
            if url.as_str() == initial.as_str() {
                Ok(BitbucketParsedPage {
                    items: (0..100).collect(),
                    size: Some(310),
                    next: Some(page2.to_string()),
                })
            } else {
                Ok(BitbucketParsedPage {
                    items: (100..200).collect(),
                    size: Some(310),
                    next: Some(page3.to_string()),
                })
            }
        })
        .unwrap();
        assert_eq!(calls, 2);
        assert_eq!(capped.items.len(), 200);
        assert!(capped.truncated);
        assert_eq!(capped.total_count, Some(310));

        // Hostile next URL -> refuses page 2, keeps page 1, marks truncated=true.
        let hostile = collect_bitbucket_pages(BITBUCKET_MAX_PAGES, initial.clone(), |url| {
            assert_eq!(url.as_str(), initial.as_str());
            Ok(BitbucketParsedPage {
                items: (0..100).collect(),
                size: Some(250),
                next: Some("https://evil.example/steal-token".to_string()),
            })
        })
        .unwrap();
        assert_eq!(hostile.items.len(), 100);
        assert!(hostile.truncated);
        assert_eq!(hostile.total_count, Some(250));
    }
}
