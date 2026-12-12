//! Bitbucket 2.0 REST provider (Pull Requests, Diffstat, Comments, Issues, Pipelines).
//!
//! Uses SSRF-validated `https://api.bitbucket.org/2.0` endpoints and OS Keychain
//! (`com.gitpulse.desktop.forge.bitbucket`) with `BITBUCKET_TOKEN` / `BITBUCKET_APP_PASSWORD` fallback.

use super::{
    forge_http_request, forge_http_request_with_accept, lookup_forge_token,
    validate_https_api_base, ForgeCapabilities, ForgeIssue, ForgeKind, ForgeNoteReceipt, ForgePage,
    ForgePipelineRun, ForgePrActionResult, ForgeProvider, ForgePullRequest, ForgeRepoRef,
};
use crate::github::{
    parse_pr_diff, PrMergeMethod, PrReviewVerdict, PullRequestDetail, PullRequestDiff,
    PR_BODY_DISPLAY_BYTES,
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

    /// Formats either `Bearer <token>` or `Basic <base64(user:app_password)>` when the stored
    /// credential is in `username:app_password` form.
    fn auth_header_value(host: &str) -> Option<String> {
        let raw = lookup_forge_token(BITBUCKET_KEYCHAIN_SERVICE, host, BITBUCKET_TOKEN_ENVS, true)?;
        if raw.contains(':') {
            let encoded = base64::engine::general_purpose::STANDARD.encode(raw.as_bytes());
            Some(format!("Basic {encoded}"))
        } else {
            Some(format!("Bearer {}", raw.as_str()))
        }
    }

    fn get_json(&self, repo: &ForgeRepoRef, suffix: &str) -> Result<Vec<u8>, CommandError> {
        let url = Self::repo_endpoint(repo, suffix)?;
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

    fn capabilities(&self) -> ForgeCapabilities {
        ForgeCapabilities {
            diffs: true,
            approvals: true,
            merges: true,
            pipelines: true,
            releases: false,
            comments: true,
            // Bitbucket Cloud exposes no fetchable pull request ref.
            checkout: false,
        }
    }

    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<Vec<ForgePullRequest>, CommandError> {
        Ok(self.list_pull_requests_page(repo)?.items)
    }

    fn get_pull_request_detail(
        &self,
        repo: &ForgeRepoRef,
        pr_id: u64,
    ) -> Result<PullRequestDetail, CommandError> {
        let body = self.get_json(repo, &format!("pullrequests/{pr_id}"))?;
        let mut detail = parse_bitbucket_pr_detail(&body)?;
        if let Ok(stats) = self.fetch_pr_diffstat(repo, pr_id) {
            detail.changed_files = stats.len() as u64;
            detail.additions = stats.iter().map(|s| s.lines_added).sum();
            detail.deletions = stats.iter().map(|s| s.lines_removed).sum();
        }
        Ok(detail)
    }

    fn get_pull_request_diff(
        &self,
        repo: &ForgeRepoRef,
        pr_id: u64,
    ) -> Result<PullRequestDiff, CommandError> {
        let url = Self::repo_endpoint(repo, &format!("pullrequests/{pr_id}/diff"))?;
        let auth = Self::auth_header_value(&repo.host);
        let mut headers = Vec::new();
        if let Some(ref value) = auth {
            headers.push(("Authorization", value.as_str(), true));
        }
        let resp = forge_http_request_with_accept(Method::GET, url, "text/plain", &headers, None)?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "Bitbucket diff request returned HTTP {} for #{}",
                resp.status, pr_id
            )));
        }
        let patch = String::from_utf8_lossy(&resp.body);
        Ok(parse_pr_diff(pr_id, &patch))
    }

    fn list_pipelines(&self, repo: &ForgeRepoRef) -> Result<Vec<ForgePipelineRun>, CommandError> {
        Ok(self.list_pipelines_page(repo)?.items)
    }

    fn list_issues(&self, repo: &ForgeRepoRef) -> Result<Vec<ForgeIssue>, CommandError> {
        Ok(self.list_issues_page(repo)?.items)
    }

    fn list_pull_requests_page(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<ForgePage<ForgePullRequest>, CommandError> {
        let body = self.get_json(repo, "pullrequests?state=OPEN&pagelen=50")?;
        parse_bitbucket_prs_page(&body)
    }

    fn list_pipelines_page(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<ForgePage<ForgePipelineRun>, CommandError> {
        let body = self.get_json(repo, "pipelines/?pagelen=20&sort=-created_on")?;
        parse_bitbucket_pipelines_page(&body)
    }

    fn list_issues_page(&self, repo: &ForgeRepoRef) -> Result<ForgePage<ForgeIssue>, CommandError> {
        let body = self.get_json(repo, "issues?pagelen=50")?;
        parse_bitbucket_issues_page(&body)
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

    fn submit_review(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        verdict: PrReviewVerdict,
        body: &str,
    ) -> Result<String, CommandError> {
        let auth = Self::auth_header_value(&repo.host).ok_or_else(|| {
            CommandError::from(
                "Submitting a Bitbucket review requires a token in Accounts & Forges or BITBUCKET_TOKEN",
            )
        })?;
        let trimmed = body.trim();
        let headers = [("Authorization", auth.as_str(), true)];
        match verdict {
            PrReviewVerdict::Approve => {
                let url = Self::repo_endpoint(repo, &format!("pullrequests/{pr_number}/approve"))?;
                let resp = forge_http_request(Method::POST, url, &headers, None)?;
                if !(200..300).contains(&resp.status) {
                    return Err(CommandError::from(format!(
                        "Bitbucket approval failed with HTTP {}",
                        resp.status
                    )));
                }
                if !trimmed.is_empty() {
                    let _ = self.post_note(repo, pr_number, trimmed);
                }
                Ok(format!("Approved pull request #{pr_number} on Bitbucket"))
            }
            PrReviewVerdict::RequestChanges => {
                if trimmed.is_empty() {
                    return Err(CommandError::from("Review comment body cannot be empty"));
                }
                let url = Self::repo_endpoint(
                    repo,
                    &format!("pullrequests/{pr_number}/request-changes"),
                )?;
                let resp = forge_http_request(Method::POST, url, &headers, None)?;
                if !(200..300).contains(&resp.status) {
                    return Err(CommandError::from(format!(
                        "Bitbucket request-changes failed with HTTP {}",
                        resp.status
                    )));
                }
                let _ = self.post_note(repo, pr_number, trimmed);
                Ok(format!(
                    "Requested changes on pull request #{pr_number} on Bitbucket"
                ))
            }
            PrReviewVerdict::Comment => {
                let receipt = self.post_note(repo, pr_number, trimmed)?;
                Ok(format!(
                    "Posted comment #{} on pull request #{pr_number}",
                    receipt.id
                ))
            }
        }
    }

    fn merge_pull_request(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        method: PrMergeMethod,
        delete_branch: bool,
        _head_oid: &str,
    ) -> Result<String, CommandError> {
        let auth = Self::auth_header_value(&repo.host).ok_or_else(|| {
            CommandError::from(
                "Merging a Bitbucket PR requires a token in Accounts & Forges or BITBUCKET_TOKEN",
            )
        })?;
        let strategy = match method {
            PrMergeMethod::Merge => "merge_commit",
            PrMergeMethod::Squash => "squash",
            PrMergeMethod::Rebase => "fast_forward",
        };
        let url = Self::repo_endpoint(repo, &format!("pullrequests/{pr_number}/merge"))?;
        let payload = serde_json::json!({
            "merge_strategy": strategy,
            "close_source_branch": delete_branch,
        });
        let headers = [("Authorization", auth.as_str(), true)];
        let resp = forge_http_request(Method::POST, url, &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "Bitbucket merge failed with HTTP {}",
                resp.status
            )));
        }
        Ok(format!(
            "Merged pull request #{pr_number} via {strategy} on Bitbucket"
        ))
    }

    fn verify_auth(&self, host: &str) -> Result<Option<String>, CommandError> {
        let auth = Self::auth_header_value(host).ok_or_else(|| {
            CommandError::from("No Bitbucket token configured. Save a token in Accounts & Forges.")
        })?;
        let url = validate_https_api_base("https://api.bitbucket.org/2.0/user")?;
        let headers = [("Authorization", auth.as_str(), true)];
        let resp = forge_http_request(Method::GET, url, &headers, None)?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "Bitbucket authentication failed (HTTP {})",
                resp.status
            )));
        }
        let user: BbAuthor = serde_json::from_slice(&resp.body)
            .map_err(|e| CommandError::from(format!("Invalid Bitbucket user JSON: {e}")))?;
        let name = if !user.nickname.is_empty() {
            user.nickname
        } else {
            user.display_name
        };
        Ok(if name.is_empty() { None } else { Some(name) })
    }

    fn get_pull_request_body(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
    ) -> Result<String, CommandError> {
        let body = self.get_json(repo, &format!("pullrequests/{pr_number}"))?;
        parse_bitbucket_pr_body(&body)
    }

    fn create_pull_request(
        &self,
        repo: &ForgeRepoRef,
        head: &str,
        base: &str,
        title: &str,
        body: &str,
        draft: bool,
    ) -> Result<ForgePrActionResult, CommandError> {
        let auth = Self::auth_header_value(&repo.host).ok_or_else(|| {
            CommandError::from(
                "Creating a Bitbucket pull request requires a token in Keychain or BITBUCKET_TOKEN",
            )
        })?;
        let url = Self::repo_endpoint(repo, "pullrequests")?;
        let payload = build_bitbucket_create_pr_payload(head, base, title, body, draft);
        let headers = [("Authorization", auth.as_str(), true)];
        let resp = forge_http_request(Method::POST, url, &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "Bitbucket PR create failed with HTTP {}",
                resp.status
            )));
        }
        parse_bitbucket_pr_action_result(&resp.body)
    }

    fn edit_pull_request(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        base: Option<&str>,
        body: Option<&str>,
    ) -> Result<ForgePrActionResult, CommandError> {
        let auth = Self::auth_header_value(&repo.host).ok_or_else(|| {
            CommandError::from(
                "Updating a Bitbucket pull request requires a token in Keychain or BITBUCKET_TOKEN",
            )
        })?;
        // Bitbucket 2.0 PUT /pullrequests/{id} expects the PR title to be present.
        let existing_bytes = self.get_json(repo, &format!("pullrequests/{pr_number}"))?;
        let existing: BbPrRaw = serde_json::from_slice(&existing_bytes)
            .map_err(|e| CommandError::from(format!("Invalid Bitbucket PR JSON: {e}")))?;
        let url = Self::repo_endpoint(repo, &format!("pullrequests/{pr_number}"))?;
        let payload = build_bitbucket_edit_pr_payload(&existing.title, base, body);
        let headers = [("Authorization", auth.as_str(), true)];
        let resp = forge_http_request(Method::PUT, url, &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "Bitbucket PR update failed with HTTP {}",
                resp.status
            )));
        }
        parse_bitbucket_pr_action_result(&resp.body)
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
    #[serde(default)]
    commit: Option<BbPipelineCommit>,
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
    description: String,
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
    #[serde(default)]
    draft: bool,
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

pub fn parse_bitbucket_prs_page(bytes: &[u8]) -> Result<ForgePage<ForgePullRequest>, CommandError> {
    let page: BbPage<BbPrRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket PR JSON: {e}")))?;
    let next_cursor = page.next.filter(|s| !s.trim().is_empty());
    let has_more = next_cursor.is_some();
    let total_count = page.size;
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
                review_decision: String::new(),
                first_review_at: String::new(),
            }
        })
        .collect();
    Ok(ForgePage {
        items,
        total_count,
        has_more,
        next_cursor,
    })
}

pub fn parse_bitbucket_prs(bytes: &[u8]) -> Result<Vec<ForgePullRequest>, CommandError> {
    Ok(parse_bitbucket_prs_page(bytes)?.items)
}

pub fn parse_bitbucket_pr_detail(bytes: &[u8]) -> Result<PullRequestDetail, CommandError> {
    let pr: BbPrRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket PR detail JSON: {e}")))?;
    let body_truncated = pr.description.len() > PR_BODY_DISPLAY_BYTES;
    let body = if body_truncated {
        let mut cut = PR_BODY_DISPLAY_BYTES;
        while !pr.description.is_char_boundary(cut) {
            cut -= 1;
        }
        pr.description[..cut].to_string()
    } else {
        pr.description
    };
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
    let head_ref = pr
        .source
        .as_ref()
        .and_then(|s| s.branch.as_ref())
        .map(|b| b.name.clone())
        .unwrap_or_default();
    let head_oid = pr
        .source
        .as_ref()
        .and_then(|s| s.commit.as_ref())
        .map(|c| c.hash.clone())
        .unwrap_or_default();
    let base_ref = pr
        .destination
        .as_ref()
        .and_then(|d| d.branch.as_ref())
        .map(|b| b.name.clone())
        .unwrap_or_default();
    Ok(PullRequestDetail {
        number: pr.id,
        title: pr.title,
        state: pr.state.to_ascii_uppercase(),
        url: pr
            .links
            .and_then(|l| l.html)
            .map(|h| h.href)
            .unwrap_or_default(),
        is_draft: pr.draft,
        author,
        head_ref,
        base_ref,
        head_oid,
        body,
        body_truncated,
        additions: 0,
        deletions: 0,
        changed_files: 0,
        mergeable: "UNKNOWN".to_string(),
        merge_state: "UNKNOWN".to_string(),
        review_decision: String::new(),
        ci_status: String::new(),
        commits: Vec::new(),
        checks: Vec::new(),
        checks_truncated: false,
        comments: Vec::new(),
        comments_truncated: false,
        reviews: Vec::new(),
        reviews_truncated: false,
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

pub fn parse_bitbucket_issues_page(bytes: &[u8]) -> Result<ForgePage<ForgeIssue>, CommandError> {
    let page: BbPage<BbIssueRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket issues JSON: {e}")))?;
    let next_cursor = page.next.filter(|s| !s.trim().is_empty());
    let has_more = next_cursor.is_some();
    let total_count = page.size;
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
        total_count,
        has_more,
        next_cursor,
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
    let next_cursor = page.next.filter(|s| !s.trim().is_empty());
    let has_more = next_cursor.is_some();
    let total_count = page.size;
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
        total_count,
        has_more,
        next_cursor,
    })
}

pub fn parse_bitbucket_pipelines(bytes: &[u8]) -> Result<Vec<ForgePipelineRun>, CommandError> {
    Ok(parse_bitbucket_pipelines_page(bytes)?.items)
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

pub fn build_bitbucket_create_pr_payload(
    head: &str,
    base: &str,
    title: &str,
    body: &str,
    draft: bool,
) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert(
        "title".into(),
        serde_json::Value::String(title.trim().to_string()),
    );
    obj.insert(
        "description".into(),
        serde_json::Value::String(body.to_string()),
    );
    obj.insert(
        "source".into(),
        serde_json::json!({ "branch": { "name": head } }),
    );
    obj.insert(
        "destination".into(),
        serde_json::json!({ "branch": { "name": base } }),
    );
    if draft {
        obj.insert("draft".into(), serde_json::Value::Bool(true));
    }
    serde_json::Value::Object(obj)
}

pub fn build_bitbucket_edit_pr_payload(
    title: &str,
    base: Option<&str>,
    body: Option<&str>,
) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert("title".into(), serde_json::Value::String(title.to_string()));
    if let Some(base_ref) = base {
        obj.insert(
            "destination".into(),
            serde_json::json!({ "branch": { "name": base_ref } }),
        );
    }
    if let Some(body_text) = body {
        obj.insert(
            "description".into(),
            serde_json::Value::String(body_text.to_string()),
        );
    }
    serde_json::Value::Object(obj)
}

pub fn parse_bitbucket_pr_action_result(bytes: &[u8]) -> Result<ForgePrActionResult, CommandError> {
    let raw: BbPrRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket PR JSON: {e}")))?;
    let url = raw
        .links
        .and_then(|l| l.html)
        .map(|h| h.href)
        .filter(|u| !u.is_empty());
    let output = url.clone().unwrap_or_else(|| format!("PR #{}", raw.id));
    Ok(ForgePrActionResult {
        number: Some(raw.id),
        url,
        output,
    })
}

pub fn parse_bitbucket_pr_body(bytes: &[u8]) -> Result<String, CommandError> {
    let raw: BbPrRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket PR JSON: {e}")))?;
    Ok(raw.description)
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
    fn parses_bitbucket_pagination_size_and_next() {
        let page = parse_bitbucket_prs_page(
            br#"{
                "size": 63,
                "next": "https://api.bitbucket.org/2.0/repositories/acme/app/pullrequests?page=2",
                "values": [{
                    "id": 12,
                    "title": "Add pagination",
                    "state": "OPEN"
                }]
            }"#,
        )
        .unwrap();
        assert_eq!(page.total_count, Some(63));
        assert!(page.has_more);
        assert_eq!(
            page.next_cursor.as_deref(),
            Some("https://api.bitbucket.org/2.0/repositories/acme/app/pullrequests?page=2")
        );
        assert_eq!(page.items.len(), 1);
    }

    #[test]
    fn builds_and_parses_bitbucket_pr_create_edit_and_body() {
        let create_payload =
            build_bitbucket_create_pr_payload("feat/b1", "main", "Stack PR", "Details", true);
        assert_eq!(create_payload["title"], "Stack PR");
        assert_eq!(create_payload["description"], "Details");
        assert_eq!(create_payload["source"]["branch"]["name"], "feat/b1");
        assert_eq!(create_payload["destination"]["branch"]["name"], "main");
        assert_eq!(create_payload["draft"], true);

        let edit_payload =
            build_bitbucket_edit_pr_payload("Stack PR", Some("feat/base"), Some("New body"));
        assert_eq!(edit_payload["title"], "Stack PR");
        assert_eq!(edit_payload["destination"]["branch"]["name"], "feat/base");
        assert_eq!(edit_payload["description"], "New body");

        let single_pr = br#"{"id": 19, "title": "Stack PR", "description": "Keep this", "links": {"html": {"href": "https://bitbucket.org/acme/app/pull-requests/19"}}}"#;
        let receipt = parse_bitbucket_pr_action_result(single_pr).unwrap();
        assert_eq!(receipt.number, Some(19));
        assert_eq!(
            receipt.url.as_deref(),
            Some("https://bitbucket.org/acme/app/pull-requests/19")
        );
        assert_eq!(parse_bitbucket_pr_body(single_pr).unwrap(), "Keep this");
    }
}
