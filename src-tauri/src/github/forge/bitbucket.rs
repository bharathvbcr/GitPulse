//! Bitbucket 2.0 REST provider (Pull Requests, Diffstat, Comments, Issues, Pipelines).
//!
//! Uses SSRF-validated `https://api.bitbucket.org/2.0` endpoints and OS Keychain
//! (`com.gitpulse.desktop.forge.bitbucket`) with `BITBUCKET_TOKEN` / `BITBUCKET_APP_PASSWORD` fallback.

use super::{
    forge_http_request, forge_http_request_truncating, lookup_forge_token, truncate_pr_body,
    validate_forge_head_oid, validate_https_api_base, ForgeCreatePrRequest, ForgeIssue, ForgeKind,
    ForgeNoteReceipt, ForgePipelineRun, ForgeProvider, ForgePullRequest, ForgeRepoRef,
};
use crate::github::{
    parse_pr_diff, PrMergeMethod, PrReviewVerdict, PullRequestDetail, PullRequestDiff,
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
        let raw = lookup_forge_token(BITBUCKET_KEYCHAIN_SERVICE, host, BITBUCKET_TOKEN_ENVS)?;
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

    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<Vec<ForgePullRequest>, CommandError> {
        let body = self.get_json(repo, "pullrequests?state=OPEN&pagelen=30")?;
        parse_bitbucket_prs(&body)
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

    fn get_pull_request_detail(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
    ) -> Result<PullRequestDetail, CommandError> {
        if pr_number == 0 {
            return Err(CommandError::from("Invalid pull request number"));
        }
        let body = self.get_json(repo, &format!("pullrequests/{pr_number}"))?;
        let diffstat = self.fetch_pr_diffstat(repo, pr_number).ok();
        parse_bitbucket_pr_detail(&body, diffstat.as_deref())
    }

    fn get_pull_request_diff(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
    ) -> Result<PullRequestDiff, CommandError> {
        if pr_number == 0 {
            return Err(CommandError::from("Invalid pull request number"));
        }
        let url = Self::repo_endpoint(repo, &format!("pullrequests/{pr_number}/diff"))?;
        let auth = Self::auth_header_value(&repo.host);
        let mut headers = vec![("Accept", "text/plain", false)];
        if let Some(ref value) = auth {
            headers.push(("Authorization", value.as_str(), true));
        }
        let resp = forge_http_request_truncating(Method::GET, url, &headers, None)?;
        if resp.status == 401 || resp.status == 403 {
            return Err(CommandError::from(format!(
                "Bitbucket authentication required for {} (HTTP {}). Store a token in Keychain or set BITBUCKET_TOKEN.",
                repo.slug(),
                resp.status
            )));
        }
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format_bitbucket_api_error(
                "Loading Bitbucket diff failed",
                resp.status,
                &resp.body,
            )));
        }
        Ok(parse_bitbucket_pr_diff(
            pr_number,
            &resp.body,
            resp.truncated,
        ))
    }

    fn create_pull_request(
        &self,
        repo: &ForgeRepoRef,
        req: &ForgeCreatePrRequest,
    ) -> Result<ForgePullRequest, CommandError> {
        let title = req.title.trim();
        if title.is_empty() {
            return Err(CommandError::from("Pull request title cannot be empty"));
        }
        let head = req.head_branch.trim();
        let base = req.base_branch.trim();
        if head.is_empty() || base.is_empty() {
            return Err(CommandError::from(
                "Source and destination branches are required to open a pull request",
            ));
        }
        if head == base {
            return Err(CommandError::from(format!(
                "Source and destination branch are both {head}"
            )));
        }
        let auth = Self::auth_header_value(&repo.host).ok_or_else(|| {
            CommandError::from(
                "Opening a Bitbucket pull request requires a token in Keychain or BITBUCKET_TOKEN",
            )
        })?;
        let url = Self::repo_endpoint(repo, "pullrequests")?;
        let payload = serde_json::json!({
            "title": title,
            "description": req.body,
            "draft": req.draft,
            "source": { "branch": { "name": head } },
            "destination": { "branch": { "name": base } },
        });
        let headers = [("Authorization", auth.as_str(), true)];
        let resp = forge_http_request(Method::POST, url, &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format_bitbucket_api_error(
                "Creating Bitbucket pull request failed",
                resp.status,
                &resp.body,
            )));
        }
        parse_bitbucket_pr_single(&resp.body)
    }

    fn submit_review(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        verdict: PrReviewVerdict,
        body: &str,
    ) -> Result<String, CommandError> {
        if pr_number == 0 {
            return Err(CommandError::from("Invalid pull request number"));
        }
        let trimmed = body.trim();
        match verdict {
            PrReviewVerdict::Approve => {
                let auth = Self::auth_header_value(&repo.host).ok_or_else(|| {
                    CommandError::from(
                        "Approving a Bitbucket pull request requires a token in Keychain or BITBUCKET_TOKEN",
                    )
                })?;
                let url = Self::repo_endpoint(repo, &format!("pullrequests/{pr_number}/approve"))?;
                let headers = [("Authorization", auth.as_str(), true)];
                let resp = forge_http_request(Method::POST, url, &headers, None)?;
                if !(200..300).contains(&resp.status) {
                    return Err(CommandError::from(format_bitbucket_api_error(
                        "Bitbucket approval failed",
                        resp.status,
                        &resp.body,
                    )));
                }
                if !trimmed.is_empty() {
                    let _ = self.post_note(repo, pr_number, trimmed)?;
                    return Ok(format!("Approved #{pr_number} and posted comment."));
                }
                Ok(format!("Approved #{pr_number}."))
            }
            PrReviewVerdict::RequestChanges => {
                let auth = Self::auth_header_value(&repo.host).ok_or_else(|| {
                    CommandError::from(
                        "Requesting changes on Bitbucket requires a token in Keychain or BITBUCKET_TOKEN",
                    )
                })?;
                let url = Self::repo_endpoint(
                    repo,
                    &format!("pullrequests/{pr_number}/request-changes"),
                )?;
                let headers = [("Authorization", auth.as_str(), true)];
                let resp = forge_http_request(Method::POST, url, &headers, None)?;
                if !(200..300).contains(&resp.status) {
                    return Err(CommandError::from(format_bitbucket_api_error(
                        "Bitbucket request-changes failed",
                        resp.status,
                        &resp.body,
                    )));
                }
                if !trimmed.is_empty() {
                    let _ = self.post_note(repo, pr_number, trimmed)?;
                }
                Ok(format!("Requested changes on #{pr_number}."))
            }
            PrReviewVerdict::Comment => {
                if trimmed.is_empty() {
                    return Err(CommandError::from("A review comment needs a body"));
                }
                let receipt = self.post_note(repo, pr_number, trimmed)?;
                Ok(format!("Posted comment #{} on #{pr_number}.", receipt.id))
            }
        }
    }

    fn merge_pull_request(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        method: PrMergeMethod,
        delete_branch: bool,
        head_oid: &str,
    ) -> Result<String, CommandError> {
        if pr_number == 0 {
            return Err(CommandError::from("Invalid pull request number"));
        }
        let expected_sha = validate_forge_head_oid(head_oid)?;
        let auth = Self::auth_header_value(&repo.host).ok_or_else(|| {
            CommandError::from(
                "Merging a Bitbucket pull request requires a token in Keychain or BITBUCKET_TOKEN",
            )
        })?;

        // SHA-pinned safety: Bitbucket Cloud 2.0's merge endpoint has no native `sha` parameter,
        // so verify the current head commit hash before merging and refuse if new commits landed.
        let current = self.get_pull_request_detail(repo, pr_number)?;
        if !bitbucket_head_oid_matches(&current.head_oid, expected_sha) {
            return Err(CommandError::from(format!(
                "Refusing to merge #{pr_number}: head commit changed from {} to {} since you loaded the diff. Refresh and review the new commits first.",
                expected_sha,
                if current.head_oid.is_empty() {
                    "unknown"
                } else {
                    current.head_oid.as_str()
                }
            )));
        }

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
            return Err(CommandError::from(format_bitbucket_api_error(
                "Bitbucket merge failed",
                resp.status,
                &resp.body,
            )));
        }
        Ok(format!("Merged #{pr_number}."))
    }
}

#[derive(Debug, Deserialize)]
struct BbPage<T> {
    #[serde(default = "Vec::new")]
    values: Vec<T>,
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
struct BbCommit {
    #[serde(default)]
    hash: String,
}

#[derive(Debug, Deserialize)]
struct BbEndpoint {
    #[serde(default)]
    branch: Option<BbBranch>,
    #[serde(default)]
    commit: Option<BbCommit>,
}

#[derive(Debug, Deserialize)]
struct BbParticipant {
    #[serde(default)]
    approved: bool,
    #[serde(default)]
    state: Option<String>,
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
    description: String,
    #[serde(default)]
    draft: bool,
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
    participants: Vec<BbParticipant>,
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
    let page: BbPage<BbPrRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket PR JSON: {e}")))?;
    Ok(page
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
        .collect())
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

pub fn parse_bitbucket_pr_single(bytes: &[u8]) -> Result<ForgePullRequest, CommandError> {
    let pr: BbPrRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket PR JSON: {e}")))?;
    Ok(bb_pr_raw_to_forge_pr(pr))
}

fn bb_pr_raw_to_forge_pr(pr: BbPrRaw) -> ForgePullRequest {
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
        is_draft: pr.draft,
        ci_status: String::new(),
        created_at: pr.created_on,
        updated_at: pr.updated_on,
        author,
    }
}

pub fn parse_bitbucket_pr_detail(
    bytes: &[u8],
    diffstat: Option<&[BitbucketDiffStatEntry]>,
) -> Result<PullRequestDetail, CommandError> {
    let pr: BbPrRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket PR detail JSON: {e}")))?;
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
    let (body, body_truncated) = truncate_pr_body(&pr.description);
    let (additions, deletions, changed_files) = match diffstat {
        Some(entries) => (
            entries.iter().map(|e| e.lines_added).sum(),
            entries.iter().map(|e| e.lines_removed).sum(),
            entries.len() as u64,
        ),
        None => (0, 0, 0),
    };
    let has_changes_requested = pr.participants.iter().any(|p| {
        p.state
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("changes_requested"))
    });
    let has_approved = pr.participants.iter().any(|p| p.approved);
    let review_decision = if has_changes_requested {
        "CHANGES_REQUESTED".to_string()
    } else if has_approved {
        "APPROVED".to_string()
    } else {
        String::new()
    };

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
        additions,
        deletions,
        changed_files,
        mergeable: "UNKNOWN".to_string(),
        merge_state: pr.state.to_ascii_uppercase(),
        review_decision,
        ci_status: "unknown".to_string(),
    })
}

pub fn parse_bitbucket_pr_diff(
    pr_number: u64,
    bytes: &[u8],
    http_truncated: bool,
) -> PullRequestDiff {
    let raw = String::from_utf8_lossy(bytes);
    let mut diff = parse_pr_diff(pr_number, &raw);
    if http_truncated {
        diff.truncated = true;
    }
    diff
}

pub fn bitbucket_head_oid_matches(current: &str, expected: &str) -> bool {
    let cur = current.trim().to_ascii_lowercase();
    let exp = expected.trim().to_ascii_lowercase();
    if cur.len() < 7 || exp.len() < 7 {
        return false;
    }
    cur == exp || cur.starts_with(&exp) || exp.starts_with(&cur)
}

pub fn format_bitbucket_api_error(prefix: &str, status: u16, body: &[u8]) -> String {
    if let Ok(json) = serde_json::from_slice::<serde_json::Value>(body) {
        if let Some(msg) = json
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
        {
            if !msg.trim().is_empty() {
                return format!("{prefix} (HTTP {status}): {}", msg.trim());
            }
        }
    }
    format!("{prefix} (HTTP {status})")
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
    fn parses_bitbucket_pr_detail_diff_single_sha_match_and_errors() {
        let detail_json = br#"{
            "id": 14,
            "title": "Refactor auth",
            "state": "OPEN",
            "description": "Switches to token auth",
            "draft": false,
            "source": {"branch": {"name": "feat/auth"}, "commit": {"hash": "1234567890ab"}},
            "destination": {"branch": {"name": "main"}},
            "links": {"html": {"href": "https://bitbucket.org/acme/app/pull-requests/14"}},
            "author": {"nickname": "grace", "display_name": "Grace"},
            "participants": [{"approved": true, "state": "approved"}]
        }"#;
        let diffstat = vec![
            BitbucketDiffStatEntry {
                path: "src/auth.rs".to_string(),
                status: "modified".to_string(),
                lines_added: 20,
                lines_removed: 5,
            },
            BitbucketDiffStatEntry {
                path: "src/lib.rs".to_string(),
                status: "modified".to_string(),
                lines_added: 3,
                lines_removed: 1,
            },
        ];
        let detail = parse_bitbucket_pr_detail(detail_json, Some(&diffstat)).unwrap();
        assert_eq!(detail.number, 14);
        assert_eq!(detail.head_oid, "1234567890ab");
        assert_eq!(detail.additions, 23);
        assert_eq!(detail.deletions, 6);
        assert_eq!(detail.changed_files, 2);
        assert_eq!(detail.review_decision, "APPROVED");

        let diff = parse_bitbucket_pr_diff(
            14,
            b"diff --git a/src/auth.rs b/src/auth.rs\n+let ok = true;\n",
            true,
        );
        assert_eq!(diff.number, 14);
        assert!(diff.truncated);
        assert!(diff.patch.contains("+let ok = true;"));

        let single = parse_bitbucket_pr_single(detail_json).unwrap();
        assert_eq!(single.number, 14);
        assert_eq!(single.head_ref, "feat/auth");

        assert!(bitbucket_head_oid_matches(
            "1234567890ab",
            "1234567890abcdef1234567890abcdef12345678"
        ));
        assert!(!bitbucket_head_oid_matches("1234567890ab", "deadbeefcafe"));

        let err = format_bitbucket_api_error(
            "Bitbucket merge failed",
            409,
            br#"{"error":{"message":"There are merge conflicts"}}"#,
        );
        assert!(err.contains("409"));
        assert!(err.contains("merge conflicts"));
    }
}
