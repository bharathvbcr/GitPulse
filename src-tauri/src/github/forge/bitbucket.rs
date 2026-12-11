//! Bitbucket 2.0 REST provider (Pull Requests, Diffstat, Comments, Issues, Pipelines).
//!
//! Uses SSRF-validated `https://api.bitbucket.org/2.0` endpoints and OS Keychain
//! (`com.gitpulse.desktop.forge.bitbucket`) with `BITBUCKET_TOKEN` / `BITBUCKET_APP_PASSWORD` fallback.

use super::{
    forge_http_request, lookup_forge_token, validate_https_api_base, ForgeCapabilities, ForgeIssue,
    ForgeKind, ForgeNoteReceipt, ForgePipelineRun, ForgePrAction, ForgeProvider, ForgePullRequest,
    ForgeRepoRef,
};
use crate::github::{PrMergeMethod, PrReviewVerdict, PullRequestDetail, PR_BODY_DISPLAY_BYTES};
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

    fn require_auth_header(host: &str, action_desc: &str) -> Result<String, CommandError> {
        Self::auth_header_value(host).ok_or_else(|| {
            CommandError::from(format!(
                "{action_desc} requires a Bitbucket token in Keychain or BITBUCKET_TOKEN"
            ))
        })
    }

    fn request_json(
        &self,
        method: Method,
        repo: &ForgeRepoRef,
        suffix: &str,
        payload: Option<&serde_json::Value>,
        action_desc: &str,
    ) -> Result<Vec<u8>, CommandError> {
        let auth = Self::require_auth_header(&repo.host, action_desc)?;
        let url = Self::repo_endpoint(repo, suffix)?;
        let headers = [("Authorization", auth.as_str(), true)];
        let resp = forge_http_request(method, url, &headers, payload)?;
        check_bitbucket_http_status(resp.status, &resp.body, &repo.slug(), action_desc)?;
        Ok(resp.body)
    }

    fn get_json(&self, repo: &ForgeRepoRef, suffix: &str) -> Result<Vec<u8>, CommandError> {
        let url = Self::repo_endpoint(repo, suffix)?;
        let auth = Self::auth_header_value(&repo.host);
        let mut headers = Vec::new();
        if let Some(ref value) = auth {
            headers.push(("Authorization", value.as_str(), true));
        }
        let resp = forge_http_request(Method::GET, url, &headers, None)?;
        check_bitbucket_http_status(resp.status, &resp.body, &repo.slug(), &repo.slug())?;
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
        ForgeKind::Bitbucket.capabilities()
    }

    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<Vec<ForgePullRequest>, CommandError> {
        let body = self.get_json(repo, "pullrequests?state=OPEN&pagelen=30")?;
        parse_bitbucket_prs(&body)
    }

    fn get_pull_request_detail(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDetail, CommandError> {
        if number == 0 {
            return Err(CommandError::from("Invalid pull request number"));
        }
        let body = self.get_json(repo, &format!("pullrequests/{number}"))?;
        parse_bitbucket_pr_detail(&body)
    }

    fn execute_pr_action(
        &self,
        repo: &ForgeRepoRef,
        action: &ForgePrAction,
        head_branch: Option<&str>,
    ) -> Result<String, CommandError> {
        match action {
            ForgePrAction::Create {
                title,
                body,
                base,
                draft,
                ..
            } => {
                if *draft {
                    return Err(CommandError::from(
                        "Bitbucket Cloud pull requests do not support draft state",
                    ));
                }
                let head = head_branch.ok_or_else(|| {
                    CommandError::from("A pull request is opened from a branch; HEAD is detached")
                })?;
                let payload = build_bitbucket_create_payload(title, body, head, base)?;
                let resp = self.request_json(
                    Method::POST,
                    repo,
                    "pullrequests",
                    Some(&payload),
                    "Creating a Bitbucket pull request",
                )?;
                let detail = parse_bitbucket_pr_detail(&resp)?;
                Ok(if !detail.url.is_empty() {
                    detail.url
                } else {
                    format!("Opened pull request #{}", detail.number)
                })
            }
            ForgePrAction::Ready { .. } => Err(CommandError::from(
                "Bitbucket Cloud pull requests do not support draft/ready transitions",
            )),
            ForgePrAction::Edit {
                number,
                title,
                body,
                base,
                ..
            } => {
                // Bitbucket 2.0 PUT /pullrequests/{id} requires `title` in the payload.
                let effective_title = match title.as_deref() {
                    Some(t) => t.to_string(),
                    None => self.get_pull_request_detail(repo, *number)?.title,
                };
                let payload = build_bitbucket_edit_payload(
                    &effective_title,
                    body.as_deref(),
                    base.as_deref(),
                )?;
                self.request_json(
                    Method::PUT,
                    repo,
                    &format!("pullrequests/{number}"),
                    Some(&payload),
                    "Updating a Bitbucket pull request",
                )?;
                Ok(format!("Updated pull request #{number}"))
            }
            ForgePrAction::Review {
                number,
                verdict,
                body,
            } => match verdict {
                PrReviewVerdict::Approve => {
                    self.request_json(
                        Method::POST,
                        repo,
                        &format!("pullrequests/{number}/approve"),
                        None,
                        "Approving a Bitbucket pull request",
                    )?;
                    if !body.trim().is_empty() {
                        let _ = self.post_note(repo, *number, body)?;
                    }
                    Ok(format!("Approved pull request #{number}"))
                }
                PrReviewVerdict::RequestChanges => {
                    self.request_json(
                        Method::POST,
                        repo,
                        &format!("pullrequests/{number}/request-changes"),
                        None,
                        "Requesting changes on a Bitbucket pull request",
                    )?;
                    if !body.trim().is_empty() {
                        let _ = self.post_note(repo, *number, body)?;
                    }
                    Ok(format!("Requested changes on pull request #{number}"))
                }
                PrReviewVerdict::Comment => {
                    let receipt = self.post_note(repo, *number, body)?;
                    Ok(format!(
                        "Commented on pull request #{number} (comment #{})",
                        receipt.id
                    ))
                }
            },
            ForgePrAction::Merge {
                number,
                method,
                delete_branch,
                ..
            } => {
                let payload = build_bitbucket_merge_payload(*method, *delete_branch)?;
                self.request_json(
                    Method::POST,
                    repo,
                    &format!("pullrequests/{number}/merge"),
                    Some(&payload),
                    "Merging a Bitbucket pull request",
                )?;
                Ok(format!("Merged pull request #{number}"))
            }
            ForgePrAction::Close { number, comment } => {
                if let Some(note) = comment.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    let _ = self.post_note(repo, *number, note)?;
                }
                self.request_json(
                    Method::POST,
                    repo,
                    &format!("pullrequests/{number}/decline"),
                    None,
                    "Declining a Bitbucket pull request",
                )?;
                Ok(format!("Declined pull request #{number}"))
            }
            ForgePrAction::Reopen { .. } => Err(CommandError::from(
                "Bitbucket Cloud does not support reopening declined pull requests",
            )),
            ForgePrAction::UpdateBranch { .. } => Err(CommandError::from(
                "Bitbucket Cloud REST API does not support remote branch updates",
            )),
        }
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
struct BbCommitRef {
    #[serde(default)]
    hash: String,
}

#[derive(Debug, Deserialize)]
struct BbEndpoint {
    #[serde(default)]
    branch: Option<BbBranch>,
    #[serde(default)]
    commit: Option<BbCommitRef>,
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
    #[serde(default)]
    description: String,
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

pub fn parse_bitbucket_pr_detail(bytes: &[u8]) -> Result<PullRequestDetail, CommandError> {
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
    let body_truncated = pr.description.len() > PR_BODY_DISPLAY_BYTES;
    let body = if body_truncated {
        let mut cut = PR_BODY_DISPLAY_BYTES;
        while cut > 0 && !pr.description.is_char_boundary(cut) {
            cut -= 1;
        }
        pr.description[..cut].to_string()
    } else {
        pr.description
    };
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
    let state = match pr.state.to_ascii_uppercase().as_str() {
        "DECLINED" | "SUPERSEDED" => "CLOSED".to_string(),
        other => other.to_string(),
    };
    Ok(PullRequestDetail {
        number: pr.id,
        title: pr.title,
        state,
        url: pr
            .links
            .and_then(|l| l.html)
            .map(|h| h.href)
            .unwrap_or_default(),
        is_draft: false,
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
        merge_state: String::new(),
        review_decision: String::new(),
        ci_status: String::new(),
    })
}

pub fn check_bitbucket_http_status(
    status: u16,
    body: &[u8],
    slug: &str,
    context: &str,
) -> Result<(), CommandError> {
    if (200..300).contains(&status) {
        return Ok(());
    }
    if status == 401 || status == 403 {
        return Err(CommandError::from(format!(
            "Bitbucket authentication required for {slug} (HTTP {status}). Store a token in Keychain or set BITBUCKET_TOKEN."
        )));
    }
    let detail = extract_bitbucket_error_message(body);
    let suffix = detail
        .map(|msg| format!(": {msg}"))
        .unwrap_or_default();
    Err(CommandError::from(format!(
        "Bitbucket API returned HTTP {status} for {context}{suffix}"
    )))
}

fn extract_bitbucket_error_message(body: &[u8]) -> Option<String> {
    let val: serde_json::Value = serde_json::from_slice(body).ok()?;
    val.get("error")
        .and_then(|err| err.get("message"))
        .and_then(|m| m.as_str())
        .map(String::from)
}

pub fn build_bitbucket_create_payload(
    title: &str,
    body: &str,
    source_branch: &str,
    destination_branch: &str,
) -> Result<serde_json::Value, CommandError> {
    let trimmed_title = title.trim();
    if trimmed_title.is_empty() {
        return Err(CommandError::from("Pull Request title cannot be empty"));
    }
    let mut obj = serde_json::Map::new();
    obj.insert("title".into(), serde_json::json!(trimmed_title));
    if !body.is_empty() {
        obj.insert("description".into(), serde_json::json!(body));
    }
    obj.insert(
        "source".into(),
        serde_json::json!({ "branch": { "name": source_branch } }),
    );
    obj.insert(
        "destination".into(),
        serde_json::json!({ "branch": { "name": destination_branch } }),
    );
    Ok(serde_json::Value::Object(obj))
}

pub fn build_bitbucket_edit_payload(
    title: &str,
    body: Option<&str>,
    destination_branch: Option<&str>,
) -> Result<serde_json::Value, CommandError> {
    let trimmed_title = title.trim();
    if trimmed_title.is_empty() {
        return Err(CommandError::from("Pull Request title cannot be empty"));
    }
    let mut obj = serde_json::Map::new();
    obj.insert("title".into(), serde_json::json!(trimmed_title));
    if let Some(desc) = body {
        obj.insert("description".into(), serde_json::json!(desc));
    }
    if let Some(dest) = destination_branch {
        let trimmed_dest = dest.trim();
        if trimmed_dest.is_empty() {
            return Err(CommandError::from("Destination branch cannot be empty"));
        }
        obj.insert(
            "destination".into(),
            serde_json::json!({ "branch": { "name": trimmed_dest } }),
        );
    }
    Ok(serde_json::Value::Object(obj))
}

pub fn build_bitbucket_merge_payload(
    method: PrMergeMethod,
    delete_branch: bool,
) -> Result<serde_json::Value, CommandError> {
    let strategy = match method {
        PrMergeMethod::Merge => "merge_commit",
        PrMergeMethod::Squash => "squash",
        PrMergeMethod::Rebase => {
            return Err(CommandError::from(
                "Bitbucket Cloud does not support rebase merge strategy; choose merge commit or squash",
            ))
        }
    };
    Ok(serde_json::json!({
        "merge_strategy": strategy,
        "close_source_branch": delete_branch,
    }))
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
    fn reports_bitbucket_capability_flags() {
        let caps = BitbucketProvider::new().capabilities();
        assert!(!caps.supports_draft);
        assert!(!caps.supports_ready);
        assert!(caps.supports_edit);
        assert!(caps.supports_retarget);
        assert!(caps.supports_review_approve);
        assert!(caps.supports_review_request_changes);
        assert!(caps.supports_review_comment);
        assert!(caps.supports_merge);
        assert!(caps.supports_merge_squash);
        assert!(!caps.supports_merge_rebase);
        assert!(caps.supports_close);
        assert!(!caps.supports_reopen);
        assert!(!caps.supports_update_branch);
    }

    #[test]
    fn serializes_bitbucket_lifecycle_payloads_and_rejects_unsupported() {
        let create = build_bitbucket_create_payload(
            "Add Bitbucket capability flags",
            "Expose explicit capabilities",
            "feat/bitbucket-caps",
            "main",
        )
        .unwrap();
        assert_eq!(create["title"], "Add Bitbucket capability flags");
        assert_eq!(create["description"], "Expose explicit capabilities");
        assert_eq!(create["source"]["branch"]["name"], "feat/bitbucket-caps");
        assert_eq!(create["destination"]["branch"]["name"], "main");

        let edit = build_bitbucket_edit_payload(
            "Add Bitbucket capability flags",
            Some("Updated description"),
            Some("develop"),
        )
        .unwrap();
        assert_eq!(edit["title"], "Add Bitbucket capability flags");
        assert_eq!(edit["description"], "Updated description");
        assert_eq!(edit["destination"]["branch"]["name"], "develop");

        let merge = build_bitbucket_merge_payload(PrMergeMethod::Squash, true).unwrap();
        assert_eq!(merge["merge_strategy"], "squash");
        assert_eq!(merge["close_source_branch"], true);
        assert!(build_bitbucket_merge_payload(PrMergeMethod::Rebase, false).is_err());

        let repo = ForgeRepoRef {
            kind: ForgeKind::Bitbucket,
            host: "bitbucket.org".into(),
            owner: "acme".into(),
            name: "app".into(),
            full_path: "acme/app".into(),
        };
        let provider = BitbucketProvider::new();
        assert!(provider
            .execute_pr_action(&repo, &ForgePrAction::Ready { number: 12 }, None)
            .is_err());
        assert!(provider
            .execute_pr_action(&repo, &ForgePrAction::Reopen { number: 12 }, None)
            .is_err());
        assert!(provider
            .execute_pr_action(&repo, &ForgePrAction::UpdateBranch { number: 12 }, None)
            .is_err());
        assert!(provider
            .execute_pr_action(
                &repo,
                &ForgePrAction::Create {
                    title: "Draft".into(),
                    body: String::new(),
                    base: "main".into(),
                    draft: true,
                    reviewers: vec![],
                    labels: vec![],
                },
                Some("feat/x"),
            )
            .is_err());
    }

    #[test]
    fn handles_bitbucket_http_errors_and_pr_detail() {
        assert!(check_bitbucket_http_status(200, b"{}", "acme/app", "merge").is_ok());
        let auth_err =
            check_bitbucket_http_status(403, b"{}", "acme/app", "approve").unwrap_err();
        assert!(auth_err.message().contains("authentication required"));

        let api_err = check_bitbucket_http_status(
            409,
            br#"{"error":{"message":"Pull request has merge conflicts"}}"#,
            "acme/app",
            "merge",
        )
        .unwrap_err();
        assert!(api_err.message().contains("409"));
        assert!(api_err.message().contains("Pull request has merge conflicts"));

        let detail = parse_bitbucket_pr_detail(
            br#"{
                "id": 12,
                "title": "Add Bitbucket provider",
                "state": "OPEN",
                "description": "Implements 2.0 endpoints",
                "source": {"branch": {"name": "feat/bb"}, "commit": {"hash": "deadbeef1234"}},
                "destination": {"branch": {"name": "main"}},
                "links": {"html": {"href": "https://bitbucket.org/acme/app/pull-requests/12"}},
                "author": {"nickname": "linus"}
            }"#,
        )
        .unwrap();
        assert_eq!(detail.number, 12);
        assert_eq!(detail.head_oid, "deadbeef1234");
        assert!(!detail.is_draft);
        assert_eq!(detail.state, "OPEN");
    }
}
