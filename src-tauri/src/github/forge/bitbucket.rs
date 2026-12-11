//! Bitbucket 2.0 REST provider (Pull Requests, Diffstat, Comments, Issues, Pipelines).
//!
//! Uses SSRF-validated `https://api.bitbucket.org/2.0` endpoints and OS Keychain
//! (`com.gitpulse.desktop.forge.bitbucket`) with `BITBUCKET_TOKEN` / `BITBUCKET_APP_PASSWORD` fallback.

use super::{
    forge_http_request, forge_rate_provider_key, lookup_forge_token, validate_https_api_base,
    ForgeHttpResponse, ForgeIssue, ForgeKind, ForgeNoteReceipt, ForgePipelineRun,
    ForgePrPaginationConfig, ForgeProvider, ForgePullRequest, ForgePullRequestPageResult,
    ForgeRepoRef,
};
use crate::ipc_error::CommandError;
use crate::workbench::rate_governor::RateGovernor;
use base64::Engine;
use http::Method;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::time::Instant;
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

    fn get_response_url(
        &self,
        repo: &ForgeRepoRef,
        url: Url,
    ) -> Result<ForgeHttpResponse, CommandError> {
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
        if resp.status == 429 {
            return Err(CommandError::from(format!(
                "Bitbucket API rate limit exceeded (HTTP 429) for {}",
                repo.slug()
            )));
        }
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "Bitbucket API returned HTTP {} for {}",
                resp.status,
                repo.slug()
            )));
        }
        Ok(resp)
    }

    fn get_json(&self, repo: &ForgeRepoRef, suffix: &str) -> Result<Vec<u8>, CommandError> {
        let url = Self::repo_endpoint(repo, suffix)?;
        Ok(self.get_response_url(repo, url)?.body)
    }

    /// Fetches open pull requests across Bitbucket `next` links up to `config`
    /// ceilings while validating every `next` URL against SSRF and honoring
    /// rate-limit headers and shared `RateGovernor` backoffs.
    pub fn list_pull_requests_with_config(
        &self,
        repo: &ForgeRepoRef,
        config: ForgePrPaginationConfig,
    ) -> Result<ForgePullRequestPageResult, CommandError> {
        let page_size = config.page_size.max(1);
        let initial_url = Self::repo_endpoint(
            repo,
            &format!("pullrequests?state=OPEN&pagelen={page_size}"),
        )?;
        let provider_key = forge_rate_provider_key(&initial_url);
        collect_bitbucket_pr_pages(
            initial_url,
            |url| self.get_response_url(repo, url),
            RateGovernor::shared(),
            &provider_key,
            config,
        )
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

impl ForgeProvider for BitbucketProvider {
    fn kind(&self) -> ForgeKind {
        ForgeKind::Bitbucket
    }

    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<ForgePullRequestPageResult, CommandError> {
        self.list_pull_requests_with_config(repo, ForgePrPaginationConfig::default())
    }

    fn list_pipelines(&self, repo: &ForgeRepoRef) -> Result<Vec<ForgePipelineRun>, CommandError> {
        let body = self.get_json(repo, "pipelines/?pagelen=20&sort=-created_on")?;
        parse_bitbucket_pipelines(&body)
    }

    fn list_issues(&self, repo: &ForgeRepoRef) -> Result<Vec<ForgeIssue>, CommandError> {
        let body = self.get_json(repo, "issues?pagelen=30")?;
        parse_bitbucket_issues(&body)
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

/// Drains Bitbucket open pull-request pages following SSRF-validated `next`
/// links up to `config` ceilings, stopping early on low rate-limit headers,
/// active 429 backoff, or elapsed-time cap.
pub(crate) fn collect_bitbucket_pr_pages<F>(
    initial_url: Url,
    mut fetch_url: F,
    governor: &RateGovernor,
    provider_key: &str,
    config: ForgePrPaginationConfig,
) -> Result<ForgePullRequestPageResult, CommandError>
where
    F: FnMut(Url) -> Result<ForgeHttpResponse, CommandError>,
{
    let started = Instant::now();
    let max_pages = config.max_pages.max(1);
    let max_items = config.max_items.max(1);

    let mut current_url = initial_url;
    let mut seen_urls = HashSet::new();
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

        if !seen_urls.insert(current_url.as_str().to_string()) {
            break;
        }

        let resp = match fetch_url(current_url) {
            Ok(resp) => resp,
            Err(err) if pages_fetched == 0 => return Err(err),
            Err(_) => {
                truncated = true;
                break;
            }
        };
        pages_fetched += 1;

        let (mut page_prs, next_link, page_size_total) = parse_bitbucket_pr_page(&resp.body)?;
        if let Some(size) = page_size_total {
            total_count = Some(size);
        }

        let remaining_cap = max_items.saturating_sub(pull_requests.len());
        if page_prs.len() > remaining_cap {
            page_prs.truncate(remaining_cap);
            pull_requests.extend(page_prs);
            truncated = true;
            break;
        }
        pull_requests.extend(page_prs);

        let next_raw = next_link
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(next_raw) = next_raw else {
            if total_count.is_some_and(|total| (pull_requests.len() as u64) < total) {
                truncated = true;
            }
            break;
        };

        // Always SSRF-validate every Bitbucket `next` link before issuing any
        // follow-up request.
        let validated_next = validate_https_api_base(next_raw)?;

        if pages_fetched >= max_pages
            || pull_requests.len() >= max_items
            || started.elapsed() >= config.max_elapsed
            || resp.headers.is_rate_limit_low(config.rate_limit_floor)
            || governor.backoff_remaining(provider_key).is_some()
        {
            truncated = true;
            break;
        }

        current_url = validated_next;
    }

    Ok(ForgePullRequestPageResult {
        pull_requests,
        truncated,
        total_count,
    })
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

pub fn parse_bitbucket_pr_page(
    bytes: &[u8],
) -> Result<(Vec<ForgePullRequest>, Option<String>, Option<u64>), CommandError> {
    let page: BbPage<BbPrRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket PR JSON: {e}")))?;
    let prs = page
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
    Ok((prs, page.next, page.size))
}

pub fn parse_bitbucket_prs(bytes: &[u8]) -> Result<Vec<ForgePullRequest>, CommandError> {
    parse_bitbucket_pr_page(bytes).map(|(prs, _, _)| prs)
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
    let page: BbPage<BbIssueRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket issues JSON: {e}")))?;
    Ok(page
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
        .collect())
}

pub fn parse_bitbucket_pipelines(bytes: &[u8]) -> Result<Vec<ForgePipelineRun>, CommandError> {
    let page: BbPage<BbPipelineRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket pipelines JSON: {e}")))?;
    Ok(page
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
        .collect())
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

    fn make_bitbucket_page_body(
        start_id: u64,
        count: usize,
        size: Option<u64>,
        next: Option<&str>,
    ) -> Vec<u8> {
        let values: Vec<serde_json::Value> = (0..count)
            .map(|i| {
                let id = start_id + i as u64;
                serde_json::json!({
                    "id": id,
                    "title": format!("PR #{id}"),
                    "state": "OPEN",
                    "source": {"branch": {"name": format!("feat/{id}")}},
                    "destination": {"branch": {"name": "main"}},
                    "links": {"html": {"href": format!("https://bitbucket.org/acme/app/pull-requests/{id}")}},
                    "created_on": "2026-02-01T10:00:00Z",
                    "updated_on": "2026-02-01T11:00:00Z",
                    "author": {"nickname": "linus"}
                })
            })
            .collect();
        let mut obj = serde_json::json!({ "values": values });
        if let Some(s) = size {
            obj["size"] = serde_json::json!(s);
        }
        if let Some(n) = next {
            obj["next"] = serde_json::json!(n);
        }
        serde_json::to_vec(&obj).unwrap()
    }

    #[test]
    fn drains_multiple_bitbucket_pages_and_reports_exact_size() {
        let gov = RateGovernor::default();
        let initial = Url::parse(
            "https://api.bitbucket.org/2.0/repositories/acme/app/pullrequests?state=OPEN&pagelen=50",
        )
        .unwrap();
        let mut page_num = 0u64;
        let result = collect_bitbucket_pr_pages(
            initial,
            |_url| {
                page_num += 1;
                let next = (page_num < 6).then(|| {
                    format!(
                        "https://api.bitbucket.org/2.0/repositories/acme/app/pullrequests?state=OPEN&pagelen=50&page={}",
                        page_num + 1
                    )
                });
                Ok(ForgeHttpResponse {
                    status: 200,
                    body: make_bitbucket_page_body((page_num - 1) * 50 + 1, 50, Some(300), next.as_deref()),
                    headers: super::super::ForgeResponseHeaders {
                        rate_limit_remaining: Some(900),
                        ..Default::default()
                    },
                })
            },
            &gov,
            "forge:bitbucket",
            ForgePrPaginationConfig::default(),
        )
        .unwrap();

        assert_eq!(page_num, 6);
        assert_eq!(result.pull_requests.len(), 300);
        assert!(!result.truncated);
        assert_eq!(result.total_count, Some(300));
    }

    #[test]
    fn stops_bitbucket_pagination_at_500_pr_ceiling_with_truncated_and_size() {
        let gov = RateGovernor::default();
        let initial = Url::parse(
            "https://api.bitbucket.org/2.0/repositories/acme/app/pullrequests?state=OPEN&pagelen=50",
        )
        .unwrap();
        let mut page_num = 0u64;
        let result = collect_bitbucket_pr_pages(
            initial,
            |_url| {
                page_num += 1;
                let next = format!(
                    "https://api.bitbucket.org/2.0/repositories/acme/app/pullrequests?state=OPEN&pagelen=50&page={}",
                    page_num + 1
                );
                Ok(ForgeHttpResponse {
                    status: 200,
                    body: make_bitbucket_page_body((page_num - 1) * 50 + 1, 50, Some(533), Some(&next)),
                    headers: super::super::ForgeResponseHeaders {
                        rate_limit_remaining: Some(900),
                        ..Default::default()
                    },
                })
            },
            &gov,
            "forge:bitbucket",
            ForgePrPaginationConfig::default(),
        )
        .unwrap();

        assert_eq!(page_num, 10);
        assert_eq!(result.pull_requests.len(), 500);
        assert!(result.truncated);
        assert_eq!(result.total_count, Some(533));
    }

    #[test]
    fn validates_bitbucket_next_links_against_ssrf() {
        let gov = RateGovernor::default();
        let initial = Url::parse(
            "https://api.bitbucket.org/2.0/repositories/acme/app/pullrequests?state=OPEN&pagelen=50",
        )
        .unwrap();
        let mut calls = 0usize;
        let err = collect_bitbucket_pr_pages(
            initial,
            |_url| {
                calls += 1;
                Ok(ForgeHttpResponse {
                    status: 200,
                    body: make_bitbucket_page_body(
                        1,
                        50,
                        Some(100),
                        Some("https://169.254.169.254/latest/meta-data"),
                    ),
                    headers: Default::default(),
                })
            },
            &gov,
            "forge:bitbucket",
            ForgePrPaginationConfig::default(),
        )
        .unwrap_err();

        assert_eq!(calls, 1, "must refuse SSRF next link before issuing page 2");
        assert!(err
            .message()
            .contains("Refusing private, loopback, or metadata"));
    }

    #[test]
    fn halts_bitbucket_pagination_early_on_low_rate_limit_header() {
        let gov = RateGovernor::default();
        let initial = Url::parse(
            "https://api.bitbucket.org/2.0/repositories/acme/app/pullrequests?state=OPEN&pagelen=50",
        )
        .unwrap();
        let mut calls = 0usize;
        let result = collect_bitbucket_pr_pages(
            initial,
            |_url| {
                calls += 1;
                Ok(ForgeHttpResponse {
                    status: 200,
                    body: make_bitbucket_page_body(
                        1,
                        50,
                        Some(180),
                        Some("https://api.bitbucket.org/2.0/repositories/acme/app/pullrequests?page=2"),
                    ),
                    headers: super::super::ForgeResponseHeaders {
                        rate_limit_remaining: Some(4),
                        ..Default::default()
                    },
                })
            },
            &gov,
            "forge:bitbucket",
            ForgePrPaginationConfig::default(),
        )
        .unwrap();

        assert_eq!(calls, 1);
        assert_eq!(result.pull_requests.len(), 50);
        assert!(result.truncated);
        assert_eq!(result.total_count, Some(180));
    }
}
