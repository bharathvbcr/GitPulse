//! Bitbucket 2.0 REST provider (Pull Requests, Diffstat, Comments, Issues, Pipelines).
//!
//! Uses SSRF-validated `https://api.bitbucket.org/2.0` endpoints and OS Keychain
//! (`com.gitpulse.desktop.forge.bitbucket`) with `BITBUCKET_TOKEN` / `BITBUCKET_APP_PASSWORD` fallback.

use super::{
    clamp_page_size, forge_http_request, lookup_forge_token, validate_https_api_base,
    BatchedReviewRequest, ForgeBranch, ForgeIssue, ForgeKind, ForgeNoteReceipt, ForgePage,
    ForgePipelineRun, ForgeProvider, ForgePullRequest, ForgeRepoRef, ForgeReviewReceipt,
    ForgeReviewSide, ForgeReviewThread, ForgeReviewThreadComment,
};
use crate::github::PrReviewVerdict;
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

    /// Validates a Bitbucket cursor URL (`BbPage::next`), enforcing HTTPS, SSRF rules,
    /// and that the host stays pinned to `api.bitbucket.org`.
    pub fn validate_cursor_url(cursor: &str) -> Result<Url, CommandError> {
        let parsed = validate_https_api_base(cursor)?;
        if parsed.host_str() != Some("api.bitbucket.org") {
            return Err(CommandError::from(
                "Refusing Bitbucket pagination cursor pointing outside api.bitbucket.org",
            ));
        }
        Ok(parsed)
    }

    fn get_url(&self, repo: &ForgeRepoRef, url: Url) -> Result<Vec<u8>, CommandError> {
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
        self.get_url(repo, url)
    }

    fn get_page_json(
        &self,
        repo: &ForgeRepoRef,
        default_suffix: &str,
        cursor: Option<&str>,
    ) -> Result<Vec<u8>, CommandError> {
        if let Some(next_url) = cursor.map(str::trim).filter(|c| !c.is_empty()) {
            let url = Self::validate_cursor_url(next_url)?;
            return self.get_url(repo, url);
        }
        self.get_json(repo, default_suffix)
    }

    fn post_json(
        &self,
        repo: &ForgeRepoRef,
        suffix: &str,
        payload: Option<&serde_json::Value>,
    ) -> Result<Vec<u8>, CommandError> {
        let auth = Self::auth_header_value(&repo.host).ok_or_else(|| {
            CommandError::from("Mutating Bitbucket requires a token in Keychain or BITBUCKET_TOKEN")
        })?;
        let url = Self::repo_endpoint(repo, suffix)?;
        let headers = [("Authorization", auth.as_str(), true)];
        let resp = forge_http_request(Method::POST, url, &headers, payload)?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "Bitbucket POST {suffix} failed with HTTP {}",
                resp.status
            )));
        }
        Ok(resp.body)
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
        cursor: Option<&str>,
        per_page: usize,
    ) -> Result<ForgePage<ForgePullRequest>, CommandError> {
        let limit = clamp_page_size(per_page);
        let body = self.get_page_json(
            repo,
            &format!("pullrequests?state=OPEN&pagelen={limit}"),
            cursor,
        )?;
        parse_bitbucket_prs_page(&body)
    }

    fn list_pipelines(
        &self,
        repo: &ForgeRepoRef,
        cursor: Option<&str>,
        per_page: usize,
    ) -> Result<ForgePage<ForgePipelineRun>, CommandError> {
        let limit = clamp_page_size(per_page);
        let body = self.get_page_json(
            repo,
            &format!("pipelines/?pagelen={limit}&sort=-created_on"),
            cursor,
        )?;
        parse_bitbucket_pipelines_page(&body)
    }

    fn list_issues(
        &self,
        repo: &ForgeRepoRef,
        cursor: Option<&str>,
        per_page: usize,
    ) -> Result<ForgePage<ForgeIssue>, CommandError> {
        let limit = clamp_page_size(per_page);
        let body = self.get_page_json(repo, &format!("issues?pagelen={limit}"), cursor)?;
        parse_bitbucket_issues_page(&body)
    }

    fn list_branches(
        &self,
        repo: &ForgeRepoRef,
        cursor: Option<&str>,
        per_page: usize,
    ) -> Result<ForgePage<ForgeBranch>, CommandError> {
        let limit = clamp_page_size(per_page);
        let body = self.get_page_json(repo, &format!("refs/branches?pagelen={limit}"), cursor)?;
        parse_bitbucket_branches_page(&body)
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
        let payload = serde_json::json!({ "content": { "raw": trimmed } });
        let resp_body = self.post_json(
            repo,
            &format!("pullrequests/{pr_number}/comments"),
            Some(&payload),
        )?;
        parse_bitbucket_comment(&resp_body)
    }

    fn list_review_threads(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
    ) -> Result<Vec<ForgeReviewThread>, CommandError> {
        let body = self.get_json(
            repo,
            &format!("pullrequests/{pr_number}/comments?pagelen=100"),
        )?;
        parse_bitbucket_review_threads(&body)
    }

    fn submit_batched_review(
        &self,
        repo: &ForgeRepoRef,
        review: &BatchedReviewRequest,
    ) -> Result<ForgeReviewReceipt, CommandError> {
        if review.pr_number == 0 {
            return Err(CommandError::from("Invalid pull request number"));
        }
        let pr_id = review.pr_number;
        let mut last_id = format!("bb-pr-{pr_id}");
        let mut last_url = Some(format!("{}/pull-requests/{pr_id}", repo.html_url()));

        for comment in &review.comments {
            let mut inline = serde_json::json!({ "path": comment.file_path });
            if let Some(map) = inline.as_object_mut() {
                match comment.side {
                    ForgeReviewSide::Left => {
                        map.insert("from".to_string(), serde_json::json!(comment.end_line));
                    }
                    ForgeReviewSide::Right => {
                        map.insert("to".to_string(), serde_json::json!(comment.end_line));
                    }
                }
            }
            let payload = serde_json::json!({
                "content": { "raw": comment.body },
                "inline": inline,
            });
            let resp = self.post_json(
                repo,
                &format!("pullrequests/{pr_id}/comments"),
                Some(&payload),
            )?;
            if let Ok(parsed) = parse_bitbucket_comment(&resp) {
                last_id = parsed.id;
                if parsed.url.is_some() {
                    last_url = parsed.url;
                }
            }
        }

        if !review.body.trim().is_empty() {
            let note = self.post_note(repo, pr_id, &review.body)?;
            last_id = note.id;
            if note.url.is_some() {
                last_url = note.url;
            }
        }

        let state = match review.verdict {
            PrReviewVerdict::Approve => {
                let _ = self.post_json(repo, &format!("pullrequests/{pr_id}/approve"), None)?;
                "APPROVED"
            }
            PrReviewVerdict::RequestChanges => {
                let _ =
                    self.post_json(repo, &format!("pullrequests/{pr_id}/request-changes"), None)?;
                "CHANGES_REQUESTED"
            }
            PrReviewVerdict::Comment => "COMMENTED",
        };

        Ok(ForgeReviewReceipt {
            review_id: last_id,
            url: last_url,
            submitted_comments: review.comments.len(),
            state: state.to_string(),
        })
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
struct BbCommentInline {
    #[serde(default)]
    path: String,
    #[serde(default)]
    from: Option<u32>,
    #[serde(default)]
    to: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct BbCommentRaw {
    id: u64,
    #[serde(default)]
    content: Option<BbCommentContent>,
    #[serde(default)]
    links: Option<BbLinks>,
    #[serde(default)]
    created_on: String,
    #[serde(default)]
    user: Option<BbAuthor>,
    #[serde(default)]
    inline: Option<BbCommentInline>,
    #[serde(default)]
    deleted: bool,
}

#[derive(Debug, Deserialize)]
struct BbBranchTarget {
    #[serde(default)]
    hash: String,
    #[serde(default)]
    date: String,
}

#[derive(Debug, Deserialize)]
struct BbBranchRefRaw {
    #[serde(default)]
    name: String,
    #[serde(default)]
    target: Option<BbBranchTarget>,
}

pub fn parse_bitbucket_prs_page(bytes: &[u8]) -> Result<ForgePage<ForgePullRequest>, CommandError> {
    let page: BbPage<BbPrRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket PR JSON: {e}")))?;
    let next_cursor = page.next.filter(|u| !u.trim().is_empty());
    let has_more = next_cursor.is_some();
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
    Ok(ForgePage {
        items,
        total_count: page.size,
        next_cursor,
        has_more,
    })
}

pub fn parse_bitbucket_prs(bytes: &[u8]) -> Result<Vec<ForgePullRequest>, CommandError> {
    Ok(parse_bitbucket_prs_page(bytes)?.items)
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

pub fn parse_bitbucket_issues_page(bytes: &[u8]) -> Result<ForgePage<ForgeIssue>, CommandError> {
    let page: BbPage<BbIssueRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket issues JSON: {e}")))?;
    let next_cursor = page.next.filter(|u| !u.trim().is_empty());
    let has_more = next_cursor.is_some();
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
    Ok(ForgePage {
        items,
        total_count: page.size,
        next_cursor,
        has_more,
    })
}

pub fn parse_bitbucket_issues(bytes: &[u8]) -> Result<Vec<ForgeIssue>, CommandError> {
    Ok(parse_bitbucket_issues_page(bytes)?.items)
}

pub fn parse_bitbucket_pipelines_page(
    bytes: &[u8],
) -> Result<ForgePage<ForgePipelineRun>, CommandError> {
    let page: BbPage<BbPipelineRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket pipelines JSON: {e}")))?;
    let next_cursor = page.next.filter(|u| !u.trim().is_empty());
    let has_more = next_cursor.is_some();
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
    Ok(ForgePage {
        items,
        total_count: page.size,
        next_cursor,
        has_more,
    })
}

pub fn parse_bitbucket_pipelines(bytes: &[u8]) -> Result<Vec<ForgePipelineRun>, CommandError> {
    Ok(parse_bitbucket_pipelines_page(bytes)?.items)
}

pub fn parse_bitbucket_branches_page(bytes: &[u8]) -> Result<ForgePage<ForgeBranch>, CommandError> {
    let page: BbPage<BbBranchRefRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket branches JSON: {e}")))?;
    let next_cursor = page.next.filter(|u| !u.trim().is_empty());
    let has_more = next_cursor.is_some();
    let items = page
        .values
        .into_iter()
        .map(|b| {
            let (head_oid, updated_at) = match b.target {
                Some(t) => (t.hash, t.date),
                None => (String::new(), String::new()),
            };
            ForgeBranch {
                is_default: b.name == "main" || b.name == "master",
                name: b.name,
                head_oid,
                updated_at,
            }
        })
        .collect();
    Ok(ForgePage {
        items,
        total_count: page.size,
        next_cursor,
        has_more,
    })
}

pub fn parse_bitbucket_review_threads(
    bytes: &[u8],
) -> Result<Vec<ForgeReviewThread>, CommandError> {
    let page: BbPage<BbCommentRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket comments JSON: {e}")))?;
    let mut threads = Vec::new();
    for c in page.values {
        if c.deleted {
            continue;
        }
        let Some(inline) = c.inline else {
            continue;
        };
        if inline.path.is_empty() {
            continue;
        }
        let (side, line) = if inline.to.is_some() {
            (ForgeReviewSide::Right, inline.to)
        } else {
            (ForgeReviewSide::Left, inline.from)
        };
        let author = c
            .user
            .map(|u| {
                if !u.nickname.is_empty() {
                    u.nickname
                } else {
                    u.display_name
                }
            })
            .unwrap_or_default();
        threads.push(ForgeReviewThread {
            id: c.id.to_string(),
            file_path: inline.path,
            line,
            original_line: line,
            side,
            is_resolved: false,
            is_outdated: false,
            comments: vec![ForgeReviewThreadComment {
                id: c.id.to_string(),
                author,
                body: c.content.map(|ct| ct.raw).unwrap_or_default(),
                created_at: c.created_on,
                url: c.links.and_then(|l| l.html).map(|h| h.href),
            }],
        });
    }
    Ok(threads)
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
    fn parses_bitbucket_page_size_next_533_branches_and_validates_cursor_ssrf() {
        let branches = parse_bitbucket_branches_page(
            br#"{
                "size": 533,
                "next": "https://api.bitbucket.org/2.0/repositories/acme/app/refs/branches?page=2",
                "values": [
                    {"name": "main", "target": {"hash": "1111", "date": "2026-12-09T00:00:00Z"}}
                ]
            }"#,
        )
        .unwrap();
        assert_eq!(branches.total_count, Some(533));
        assert!(branches.has_more);
        assert!(branches.next_cursor.as_deref().unwrap().contains("page=2"));

        assert!(BitbucketProvider::validate_cursor_url(
            "https://api.bitbucket.org/2.0/repositories/acme/app/refs/branches?page=2"
        )
        .is_ok());
        assert!(BitbucketProvider::validate_cursor_url("https://evil.example/steal").is_err());
        assert!(BitbucketProvider::validate_cursor_url("https://127.0.0.1/internal").is_err());

        let threads = parse_bitbucket_review_threads(
            br#"{"values":[{
                "id": 91,
                "content": {"raw": "Nit: rename this"},
                "created_on": "2026-12-09T01:00:00Z",
                "user": {"nickname": "grace"},
                "inline": {"path": "src/main.rs", "to": 18}
            }]}"#,
        )
        .unwrap();
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].file_path, "src/main.rs");
        assert_eq!(threads[0].line, Some(18));
        assert_eq!(threads[0].side, ForgeReviewSide::Right);
    }
}
