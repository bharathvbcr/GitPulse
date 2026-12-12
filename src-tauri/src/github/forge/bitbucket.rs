//! Bitbucket 2.0 REST provider (Pull Requests, Diffstat, Comments, Issues, Pipelines).
//!
//! Uses SSRF-validated `https://api.bitbucket.org/2.0` endpoints and OS Keychain
//! (`com.gitpulse.desktop.forge.bitbucket`) with `BITBUCKET_TOKEN` / `BITBUCKET_APP_PASSWORD` fallback.

use super::{
    forge_http_request, lookup_forge_token, validate_https_api_base, ForgeIssue, ForgeKind,
    ForgeListPage, ForgeNoteReceipt, ForgePageQuery, ForgePipelineRun, ForgeProvider,
    ForgePullRequest, ForgeRepoRef, DEFAULT_FORGE_PAGE_SIZE, DEFAULT_FORGE_PIPELINE_PAGE_SIZE,
};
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

    /// Validates a Bitbucket `next` pagination URL against SSRF, host spoofing, and cross-repo pivoting.
    pub fn validate_next_url(raw_url: &str, repo: &ForgeRepoRef) -> Result<Url, CommandError> {
        let parsed = validate_https_api_base(raw_url)?;
        let Some(host) = parsed.host_str() else {
            return Err(CommandError::from("Bitbucket pagination URL missing host"));
        };
        if !host.eq_ignore_ascii_case("api.bitbucket.org") {
            return Err(CommandError::from(format!(
                "Refusing untrusted Bitbucket pagination host '{host}'"
            )));
        }
        if let Some(port) = parsed.port() {
            if port != 443 {
                return Err(CommandError::from(format!(
                    "Refusing non-standard port {port} in Bitbucket pagination URL"
                )));
            }
        }
        let expected_prefix = format!("/2.0/repositories/{}/{}/", repo.owner, repo.name);
        if !parsed.path().starts_with(&expected_prefix) {
            return Err(CommandError::from(
                "Refusing Bitbucket pagination URL outside target repository scope",
            ));
        }
        Ok(parsed)
    }

    /// Resolves either a validated `next` cursor URL or the initial page-1 endpoint with clamped `pagelen`.
    pub fn paginated_endpoint(
        repo: &ForgeRepoRef,
        base_suffix: &str,
        query: &ForgePageQuery,
        default_per_page: u32,
    ) -> Result<Url, CommandError> {
        if let Some(cursor) = query
            .cursor
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Self::validate_next_url(cursor, repo);
        }
        let pagelen = query.resolved_per_page(default_per_page);
        let sep = if base_suffix.contains('?') { '&' } else { '?' };
        Self::repo_endpoint(repo, &format!("{base_suffix}{sep}pagelen={pagelen}"))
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

    fn get_json_url(&self, repo: &ForgeRepoRef, url: Url) -> Result<Vec<u8>, CommandError> {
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
        self.get_json_url(repo, url)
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
        query: &ForgePageQuery,
    ) -> Result<ForgeListPage<ForgePullRequest>, CommandError> {
        let url = Self::paginated_endpoint(
            repo,
            "pullrequests?state=OPEN",
            query,
            DEFAULT_FORGE_PAGE_SIZE,
        )?;
        let body = self.get_json_url(repo, url)?;
        parse_bitbucket_prs_page(&body, repo)
    }

    fn list_pipelines(
        &self,
        repo: &ForgeRepoRef,
        query: &ForgePageQuery,
    ) -> Result<ForgeListPage<ForgePipelineRun>, CommandError> {
        let url = Self::paginated_endpoint(
            repo,
            "pipelines/?sort=-created_on",
            query,
            DEFAULT_FORGE_PIPELINE_PAGE_SIZE,
        )?;
        let body = self.get_json_url(repo, url)?;
        parse_bitbucket_pipelines_page(&body, repo)
    }

    fn list_issues(
        &self,
        repo: &ForgeRepoRef,
        query: &ForgePageQuery,
    ) -> Result<ForgeListPage<ForgeIssue>, CommandError> {
        let url = Self::paginated_endpoint(repo, "issues", query, DEFAULT_FORGE_PAGE_SIZE)?;
        let body = self.get_json_url(repo, url)?;
        parse_bitbucket_issues_page(&body, repo)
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
    size: Option<u64>,
    #[serde(default)]
    next: Option<String>,
}

fn build_bitbucket_page<T>(
    items: Vec<T>,
    size: Option<u64>,
    next: Option<String>,
    repo: &ForgeRepoRef,
) -> Result<ForgeListPage<T>, CommandError> {
    let next_cursor = match next.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(BitbucketProvider::validate_next_url(raw, repo)?.to_string()),
        None => None,
    };
    let has_more = next_cursor.is_some();
    Ok(ForgeListPage {
        items,
        total_count: size,
        has_more,
        next_cursor,
        truncated: has_more,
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

fn map_bitbucket_pr(pr: BbPrRaw) -> ForgePullRequest {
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
}

pub fn parse_bitbucket_prs(bytes: &[u8]) -> Result<Vec<ForgePullRequest>, CommandError> {
    let page: BbPage<BbPrRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket PR JSON: {e}")))?;
    Ok(page.values.into_iter().map(map_bitbucket_pr).collect())
}

pub fn parse_bitbucket_prs_page(
    bytes: &[u8],
    repo: &ForgeRepoRef,
) -> Result<ForgeListPage<ForgePullRequest>, CommandError> {
    let page: BbPage<BbPrRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket PR JSON: {e}")))?;
    let items = page.values.into_iter().map(map_bitbucket_pr).collect();
    build_bitbucket_page(items, page.size, page.next, repo)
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

fn map_bitbucket_issue(issue: BbIssueRaw) -> ForgeIssue {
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
}

pub fn parse_bitbucket_issues(bytes: &[u8]) -> Result<Vec<ForgeIssue>, CommandError> {
    let page: BbPage<BbIssueRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket issues JSON: {e}")))?;
    Ok(page.values.into_iter().map(map_bitbucket_issue).collect())
}

pub fn parse_bitbucket_issues_page(
    bytes: &[u8],
    repo: &ForgeRepoRef,
) -> Result<ForgeListPage<ForgeIssue>, CommandError> {
    let page: BbPage<BbIssueRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket issues JSON: {e}")))?;
    let items = page.values.into_iter().map(map_bitbucket_issue).collect();
    build_bitbucket_page(items, page.size, page.next, repo)
}

fn map_bitbucket_pipeline(p: BbPipelineRaw) -> ForgePipelineRun {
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
}

pub fn parse_bitbucket_pipelines(bytes: &[u8]) -> Result<Vec<ForgePipelineRun>, CommandError> {
    let page: BbPage<BbPipelineRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket pipelines JSON: {e}")))?;
    Ok(page
        .values
        .into_iter()
        .map(map_bitbucket_pipeline)
        .collect())
}

pub fn parse_bitbucket_pipelines_page(
    bytes: &[u8],
    repo: &ForgeRepoRef,
) -> Result<ForgeListPage<ForgePipelineRun>, CommandError> {
    let page: BbPage<BbPipelineRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket pipelines JSON: {e}")))?;
    let items = page
        .values
        .into_iter()
        .map(map_bitbucket_pipeline)
        .collect();
    build_bitbucket_page(items, page.size, page.next, repo)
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
    fn parses_bitbucket_size_and_next_cursor_and_rejects_untrusted_next_urls() {
        let repo = ForgeRepoRef {
            kind: ForgeKind::Bitbucket,
            host: "bitbucket.org".to_string(),
            owner: "acme".to_string(),
            name: "app".to_string(),
            full_path: "acme/app".to_string(),
        };

        let valid_page = parse_bitbucket_prs_page(
            br#"{
                "size": 84,
                "next": "https://api.bitbucket.org/2.0/repositories/acme/app/pullrequests?state=OPEN&pagelen=30&page=2",
                "values": [{"id": 12, "title": "PR 12", "state": "OPEN"}]
            }"#,
            &repo,
        )
        .unwrap();
        assert_eq!(valid_page.total_count, Some(84));
        assert!(valid_page.has_more);
        assert!(valid_page.truncated);
        assert_eq!(
            valid_page.next_cursor.as_deref(),
            Some("https://api.bitbucket.org/2.0/repositories/acme/app/pullrequests?state=OPEN&pagelen=30&page=2")
        );

        let last_page = parse_bitbucket_issues_page(
            br#"{"size": 1, "values": [{"id": 5, "title": "Bug", "state": "new"}]}"#,
            &repo,
        )
        .unwrap();
        assert_eq!(last_page.total_count, Some(1));
        assert!(!last_page.has_more);
        assert!(!last_page.truncated);
        assert_eq!(last_page.next_cursor, None);

        // SSRF & cross-repo pivoting must be rejected both in response parsing and query validation.
        for untrusted in [
            "http://api.bitbucket.org/2.0/repositories/acme/app/pullrequests?page=2",
            "https://127.0.0.1/2.0/repositories/acme/app/pullrequests?page=2",
            "https://169.254.169.254/latest/meta-data/",
            "https://evil.example.com/2.0/repositories/acme/app/pullrequests?page=2",
            "https://user:pass@api.bitbucket.org/2.0/repositories/acme/app/pullrequests?page=2",
            "https://api.bitbucket.org:8443/2.0/repositories/acme/app/pullrequests?page=2",
            "https://api.bitbucket.org/2.0/repositories/other/secret/pullrequests?page=2",
        ] {
            assert!(
                BitbucketProvider::validate_next_url(untrusted, &repo).is_err(),
                "expected untrusted Bitbucket next URL '{untrusted}' to be rejected"
            );
            let body = format!(r#"{{"size": 10, "next": "{untrusted}", "values": []}}"#);
            assert!(
                parse_bitbucket_prs_page(body.as_bytes(), &repo).is_err(),
                "expected parse_bitbucket_prs_page to reject '{untrusted}'"
            );
        }

        // Valid cursor passes paginated_endpoint
        let next_url = BitbucketProvider::paginated_endpoint(
            &repo,
            "pullrequests?state=OPEN",
            &ForgePageQuery {
                cursor: valid_page.next_cursor.clone(),
                per_page: Some(30),
            },
            DEFAULT_FORGE_PAGE_SIZE,
        )
        .unwrap();
        assert_eq!(
            next_url.as_str(),
            valid_page.next_cursor.as_deref().unwrap()
        );
    }
}
