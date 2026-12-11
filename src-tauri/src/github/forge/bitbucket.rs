//! Bitbucket 2.0 REST provider (Pull Requests, Diffstat, Comments, Issues, Pipelines).
//!
//! Uses SSRF-validated `https://api.bitbucket.org/2.0` endpoints and OS Keychain
//! (`com.gitpulse.desktop.forge.bitbucket`) with `BITBUCKET_TOKEN` / `BITBUCKET_APP_PASSWORD` fallback.

use super::{
    forge_http_request, lookup_forge_token, truncate_pr_body, validate_https_api_base, ForgeIssue,
    ForgeKind, ForgeNoteReceipt, ForgePipelineRun, ForgeProvider, ForgePullRequest, ForgeRepoRef,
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
            return Err(bitbucket_http_error(
                "comment post",
                resp.status,
                &resp.body,
            ));
        }
        parse_bitbucket_comment(&resp.body)
    }

    fn create_pull_request(
        &self,
        repo: &ForgeRepoRef,
        title: &str,
        body: &str,
        head: &str,
        base: &str,
        draft: bool,
    ) -> Result<ForgePullRequest, CommandError> {
        let title = title.trim();
        let head = head.trim();
        let base = base.trim();
        if title.is_empty() {
            return Err(CommandError::from("Pull request title cannot be empty"));
        }
        if head.is_empty() || base.is_empty() {
            return Err(CommandError::from(
                "Source and destination branches are required to open a pull request",
            ));
        }
        if head == base {
            return Err(CommandError::from(
                "Source and destination branches must be different",
            ));
        }
        let auth = Self::auth_header_value(&repo.host).ok_or_else(|| {
            CommandError::from(
                "Creating a Bitbucket pull request requires a token in Keychain or BITBUCKET_TOKEN",
            )
        })?;
        let url = Self::repo_endpoint(repo, "pullrequests")?;
        let payload = build_bitbucket_create_payload(title, body, head, base, draft);
        let headers = [("Authorization", auth.as_str(), true)];
        let resp = forge_http_request(Method::POST, url, &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(bitbucket_http_error(
                "pull request creation",
                resp.status,
                &resp.body,
            ));
        }
        parse_bitbucket_pr(&resp.body)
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
        let diffstat = self.fetch_pr_diffstat(repo, pr_number).unwrap_or_default();
        parse_bitbucket_pr_detail(&body, &diffstat)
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
        let resp = forge_http_request(Method::GET, url, &headers, None)?;
        if resp.status == 401 || resp.status == 403 {
            return Err(CommandError::from(format!(
                "Bitbucket authentication required for {} (HTTP {}). Store a token in Keychain or set BITBUCKET_TOKEN.",
                repo.slug(),
                resp.status
            )));
        }
        if !(200..300).contains(&resp.status) {
            return Err(bitbucket_http_error(
                "pull request diff fetch",
                resp.status,
                &resp.body,
            ));
        }
        let patch = String::from_utf8_lossy(&resp.body);
        Ok(parse_pr_diff(pr_number, &patch))
    }

    fn review_pull_request(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        verdict: PrReviewVerdict,
        body: &str,
    ) -> Result<String, CommandError> {
        if pr_number == 0 {
            return Err(CommandError::from("Invalid pull request number"));
        }
        let auth = Self::auth_header_value(&repo.host).ok_or_else(|| {
            CommandError::from(
                "Reviewing a Bitbucket pull request requires a token in Keychain or BITBUCKET_TOKEN",
            )
        })?;
        let trimmed = body.trim();
        let headers = [("Authorization", auth.as_str(), true)];
        match verdict {
            PrReviewVerdict::Approve => {
                let url = Self::repo_endpoint(repo, &format!("pullrequests/{pr_number}/approve"))?;
                let resp = forge_http_request(Method::POST, url, &headers, None)?;
                if !(200..300).contains(&resp.status) {
                    return Err(bitbucket_http_error(
                        "pull request approval",
                        resp.status,
                        &resp.body,
                    ));
                }
                if !trimmed.is_empty() {
                    self.post_note(repo, pr_number, trimmed)?;
                    return Ok(format!("Approved pull request #{pr_number} with comment."));
                }
                Ok(format!("Approved pull request #{pr_number}."))
            }
            PrReviewVerdict::RequestChanges => {
                let url = Self::repo_endpoint(
                    repo,
                    &format!("pullrequests/{pr_number}/request-changes"),
                )?;
                let resp = forge_http_request(Method::POST, url, &headers, None)?;
                if !(200..300).contains(&resp.status) {
                    return Err(bitbucket_http_error(
                        "pull request change request",
                        resp.status,
                        &resp.body,
                    ));
                }
                if !trimmed.is_empty() {
                    self.post_note(repo, pr_number, trimmed)?;
                }
                Ok(format!("Requested changes on pull request #{pr_number}."))
            }
            PrReviewVerdict::Comment => {
                self.post_note(repo, pr_number, trimmed)?;
                Ok(format!("Commented on pull request #{pr_number}."))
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
        if pr_number == 0 {
            return Err(CommandError::from("Invalid pull request number"));
        }
        let auth = Self::auth_header_value(&repo.host).ok_or_else(|| {
            CommandError::from(
                "Merging a Bitbucket pull request requires a token in Keychain or BITBUCKET_TOKEN",
            )
        })?;
        let url = Self::repo_endpoint(repo, &format!("pullrequests/{pr_number}/merge"))?;
        let payload = build_bitbucket_merge_payload(method, delete_branch);
        let headers = [("Authorization", auth.as_str(), true)];
        let resp = forge_http_request(Method::POST, url, &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(bitbucket_http_error(
                "pull request merge",
                resp.status,
                &resp.body,
            ));
        }
        Ok(format!("Merged pull request #{pr_number}."))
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

pub fn map_bitbucket_merge_strategy(method: PrMergeMethod) -> &'static str {
    match method {
        PrMergeMethod::Merge => "merge_commit",
        PrMergeMethod::Squash => "squash",
        PrMergeMethod::Rebase => "fast_forward",
    }
}

pub fn build_bitbucket_create_payload(
    title: &str,
    body: &str,
    head: &str,
    base: &str,
    draft: bool,
) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert(
        "title".to_string(),
        serde_json::Value::String(title.trim().to_string()),
    );
    obj.insert(
        "description".to_string(),
        serde_json::Value::String(body.to_string()),
    );
    obj.insert(
        "source".to_string(),
        serde_json::json!({ "branch": { "name": head.trim() } }),
    );
    obj.insert(
        "destination".to_string(),
        serde_json::json!({ "branch": { "name": base.trim() } }),
    );
    if draft {
        obj.insert("draft".to_string(), serde_json::Value::Bool(true));
    }
    serde_json::Value::Object(obj)
}

pub fn build_bitbucket_merge_payload(
    method: PrMergeMethod,
    delete_branch: bool,
) -> serde_json::Value {
    serde_json::json!({
        "merge_strategy": map_bitbucket_merge_strategy(method),
        "close_source_branch": delete_branch,
    })
}

pub fn bitbucket_http_error(action: &str, status: u16, body: &[u8]) -> CommandError {
    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(body) {
        if let Some(detail) = val
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
            .filter(|s| !s.trim().is_empty())
        {
            return CommandError::from(format!(
                "Bitbucket {action} failed with HTTP {status}: {detail}"
            ));
        }
    }
    CommandError::from(format!("Bitbucket {action} failed with HTTP {status}"))
}

fn map_bitbucket_pr_raw(pr: BbPrRaw) -> ForgePullRequest {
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

pub fn parse_bitbucket_pr(bytes: &[u8]) -> Result<ForgePullRequest, CommandError> {
    let raw: BbPrRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket PR JSON: {e}")))?;
    Ok(map_bitbucket_pr_raw(raw))
}

pub fn parse_bitbucket_pr_detail(
    bytes: &[u8],
    diffstat: &[BitbucketDiffStatEntry],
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
    let additions: u64 = diffstat.iter().map(|d| d.lines_added).sum();
    let deletions: u64 = diffstat.iter().map(|d| d.lines_removed).sum();
    let changed_files = diffstat.len() as u64;
    let review_decision = if pr
        .participants
        .iter()
        .any(|p| p.state.as_deref() == Some("changes_requested"))
    {
        "CHANGES_REQUESTED".to_string()
    } else if pr.participants.iter().any(|p| p.approved) {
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

pub fn parse_bitbucket_prs(bytes: &[u8]) -> Result<Vec<ForgePullRequest>, CommandError> {
    let page: BbPage<BbPrRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket PR JSON: {e}")))?;
    Ok(page.values.into_iter().map(map_bitbucket_pr_raw).collect())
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

    #[test]
    fn parses_bitbucket_pr_detail_with_diffstat_and_builds_payloads() {
        let pr_json = br#"{
            "id": 19,
            "title": "feat: bitbucket inline review",
            "state": "OPEN",
            "description": "Adds diffstat wiring.",
            "draft": false,
            "source": {"branch": {"name": "feat/bb-review"}, "commit": {"hash": "abcdef123456"}},
            "destination": {"branch": {"name": "main"}},
            "links": {"html": {"href": "https://bitbucket.org/acme/app/pull-requests/19"}},
            "author": {"nickname": "grace", "display_name": "Grace Hopper"},
            "participants": [{"approved": true, "state": "approved"}]
        }"#;
        let diffstat = vec![
            BitbucketDiffStatEntry {
                path: "src/lib.rs".to_string(),
                status: "modified".to_string(),
                lines_added: 20,
                lines_removed: 5,
            },
            BitbucketDiffStatEntry {
                path: "src/main.rs".to_string(),
                status: "added".to_string(),
                lines_added: 10,
                lines_removed: 0,
            },
        ];
        let detail = parse_bitbucket_pr_detail(pr_json, &diffstat).unwrap();
        assert_eq!(detail.number, 19);
        assert_eq!(detail.state, "OPEN");
        assert_eq!(detail.head_ref, "feat/bb-review");
        assert_eq!(detail.head_oid, "abcdef123456");
        assert_eq!(detail.additions, 30);
        assert_eq!(detail.deletions, 5);
        assert_eq!(detail.changed_files, 2);
        assert_eq!(detail.review_decision, "APPROVED");

        let create_payload =
            build_bitbucket_create_payload("New PR", "body", "feat/x", "main", true);
        assert_eq!(create_payload["title"], "New PR");
        assert_eq!(create_payload["source"]["branch"]["name"], "feat/x");
        assert_eq!(create_payload["destination"]["branch"]["name"], "main");
        assert_eq!(create_payload["draft"], true);

        let merge_payload = build_bitbucket_merge_payload(PrMergeMethod::Rebase, true);
        assert_eq!(merge_payload["merge_strategy"], "fast_forward");
        assert_eq!(merge_payload["close_source_branch"], true);
        assert_eq!(
            map_bitbucket_merge_strategy(PrMergeMethod::Merge),
            "merge_commit"
        );
        assert_eq!(
            map_bitbucket_merge_strategy(PrMergeMethod::Squash),
            "squash"
        );

        let err = bitbucket_http_error(
            "pull request merge",
            409,
            br#"{"error":{"message":"Merge conflict detected"}}"#,
        );
        assert!(err.into_message().contains("Merge conflict detected"));

        assert!(parse_bitbucket_pr(b"not json").is_err());
        assert!(parse_bitbucket_pr_detail(b"{", &[]).is_err());
    }
}
