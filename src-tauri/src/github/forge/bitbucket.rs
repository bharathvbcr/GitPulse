//! Bitbucket 2.0 REST provider (Pull Requests, Diffstat, Comments, Issues, Pipelines).
//!
//! Uses SSRF-validated `https://api.bitbucket.org/2.0` endpoints and OS Keychain
//! (`com.gitpulse.desktop.forge.bitbucket`) with `BITBUCKET_TOKEN` / `BITBUCKET_APP_PASSWORD` fallback.

use super::{
    forge_http_request, forge_http_request_with_accept, lookup_forge_token, truncate_pr_body,
    validate_https_api_base, ForgeIssue, ForgeKind, ForgeNoteReceipt, ForgePipelineRun,
    ForgeProvider, ForgePullRequest, ForgeRepoRef,
};
use crate::github::{
    parse_pr_diff, PrMergeMethod, PrReviewVerdict, PullRequestDetail, PullRequestDiff,
};
use crate::ipc_error::CommandError;
use base64::Engine;
use http::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;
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

    fn get_with_accept(
        &self,
        repo: &ForgeRepoRef,
        suffix: &str,
        accept: &str,
    ) -> Result<Vec<u8>, CommandError> {
        let url = Self::repo_endpoint(repo, suffix)?;
        let auth = Self::auth_header_value(&repo.host);
        let mut headers = Vec::new();
        if let Some(ref value) = auth {
            headers.push(("Authorization", value.as_str(), true));
        }
        let resp = forge_http_request_with_accept(Method::GET, url, &headers, None, accept)?;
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

    fn post_json(
        &self,
        repo: &ForgeRepoRef,
        suffix: &str,
        payload: Option<&Value>,
        action: &str,
    ) -> Result<Vec<u8>, CommandError> {
        let auth = Self::auth_header_value(&repo.host).ok_or_else(|| {
            CommandError::from(format!(
                "{action} requires a token in Keychain or BITBUCKET_TOKEN"
            ))
        })?;
        let url = Self::repo_endpoint(repo, suffix)?;
        let headers = [("Authorization", auth.as_str(), true)];
        let resp = forge_http_request(Method::POST, url, &headers, payload)?;
        if resp.status == 401 || resp.status == 403 {
            return Err(CommandError::from(format!(
                "Bitbucket authentication required for {} (HTTP {}). Store a token in Keychain or set BITBUCKET_TOKEN.",
                repo.slug(),
                resp.status
            )));
        }
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "{action} failed on Bitbucket with HTTP {}",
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

    /// Fetches CI build statuses for a Bitbucket pull request.
    pub fn fetch_pr_statuses(
        &self,
        repo: &ForgeRepoRef,
        pr_id: u64,
    ) -> Result<String, CommandError> {
        let body = self.get_json(repo, &format!("pullrequests/{pr_id}/statuses?pagelen=50"))?;
        parse_bitbucket_ci_status(&body)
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
        parse_bitbucket_pipelines_for(&body, Some(repo))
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
        let payload = serde_json::json!({ "content": { "raw": trimmed } });
        let bytes = self.post_json(
            repo,
            &format!("pullrequests/{pr_number}/comments"),
            Some(&payload),
            "Posting a Bitbucket comment",
        )?;
        parse_bitbucket_comment(&bytes)
    }

    fn view_pull_request(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDetail, CommandError> {
        if number == 0 {
            return Err(CommandError::from("Invalid Bitbucket pull request number"));
        }
        let pr_bytes = self.get_json(repo, &format!("pullrequests/{number}"))?;
        let diffstat = self.fetch_pr_diffstat(repo, number).unwrap_or_default();
        let ci_status = self
            .fetch_pr_statuses(repo, number)
            .unwrap_or_else(|_| "unknown".to_string());
        parse_bitbucket_pr_detail(&pr_bytes, &diffstat, &ci_status)
    }

    fn fetch_pull_request_diff(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDiff, CommandError> {
        if number == 0 {
            return Err(CommandError::from("Invalid Bitbucket pull request number"));
        }
        let bytes =
            self.get_with_accept(repo, &format!("pullrequests/{number}/diff"), "text/plain")?;
        let patch = String::from_utf8_lossy(&bytes);
        Ok(parse_pr_diff(number, &patch))
    }

    fn create_pull_request(
        &self,
        repo: &ForgeRepoRef,
        title: &str,
        body: &str,
        head_branch: &str,
        base_branch: &str,
        draft: bool,
    ) -> Result<String, CommandError> {
        let payload =
            build_bitbucket_create_pr_payload(title, body, head_branch, base_branch, draft)?;
        let bytes = self.post_json(
            repo,
            "pullrequests",
            Some(&payload),
            "Creating a Bitbucket pull request",
        )?;
        parse_bitbucket_created_pr(&bytes)
    }

    fn review_pull_request(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
        verdict: PrReviewVerdict,
        body: &str,
    ) -> Result<String, CommandError> {
        if number == 0 {
            return Err(CommandError::from("Invalid Bitbucket pull request number"));
        }
        match verdict {
            PrReviewVerdict::Approve => {
                self.post_json(
                    repo,
                    &format!("pullrequests/{number}/approve"),
                    None,
                    "Approving a Bitbucket pull request",
                )?;
                if !body.trim().is_empty() {
                    let _ = self.post_note(repo, number, body)?;
                }
                Ok(format!("Approved Bitbucket pull request #{number}."))
            }
            PrReviewVerdict::RequestChanges => {
                self.post_json(
                    repo,
                    &format!("pullrequests/{number}/request-changes"),
                    None,
                    "Requesting changes on a Bitbucket pull request",
                )?;
                if !body.trim().is_empty() {
                    let _ = self.post_note(repo, number, body)?;
                }
                Ok(format!(
                    "Requested changes on Bitbucket pull request #{number}."
                ))
            }
            PrReviewVerdict::Comment => {
                let receipt = self.post_note(repo, number, body)?;
                Ok(format!("Posted comment #{} on #{number}.", receipt.id))
            }
        }
    }

    fn merge_pull_request(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
        method: PrMergeMethod,
        delete_branch: bool,
        head_oid: &str,
    ) -> Result<String, CommandError> {
        if number == 0 {
            return Err(CommandError::from("Invalid Bitbucket pull request number"));
        }
        let expected_oid = head_oid.trim();
        if !expected_oid.is_empty() {
            let latest = self.view_pull_request(repo, number)?;
            if !latest.head_oid.is_empty()
                && !latest.head_oid.starts_with(expected_oid)
                && !expected_oid.starts_with(&latest.head_oid)
            {
                return Err(CommandError::from(format!(
                    "Bitbucket PR #{number} head commit changed (expected {}, now {}); refresh before merging.",
                    &expected_oid[..expected_oid.len().min(7)],
                    &latest.head_oid[..latest.head_oid.len().min(7)],
                )));
            }
        }
        let payload = build_bitbucket_merge_pr_payload(method, delete_branch)?;
        let bytes = self.post_json(
            repo,
            &format!("pullrequests/{number}/merge"),
            Some(&payload),
            "Merging a Bitbucket pull request",
        )?;
        let pr: BbPrRaw = serde_json::from_slice(&bytes)
            .map_err(|e| CommandError::from(format!("Invalid Bitbucket merge JSON: {e}")))?;
        Ok(format!("Merged Bitbucket pull request #{}.", pr.id))
    }

    fn create_issue(
        &self,
        repo: &ForgeRepoRef,
        title: &str,
        body: &str,
        labels: &[String],
    ) -> Result<String, CommandError> {
        let payload = build_bitbucket_create_issue_payload(title, body, labels)?;
        let bytes = self.post_json(repo, "issues", Some(&payload), "Creating a Bitbucket issue")?;
        let issue: BbIssueRaw = serde_json::from_slice(&bytes)
            .map_err(|e| CommandError::from(format!("Invalid Bitbucket issue JSON: {e}")))?;
        Ok(issue
            .links
            .and_then(|l| l.html)
            .map(|h| h.href)
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| format!("Created Bitbucket issue #{}", issue.id)))
    }

    fn trigger_pipeline(
        &self,
        repo: &ForgeRepoRef,
        git_ref: &str,
        _workflow: Option<&str>,
    ) -> Result<String, CommandError> {
        let payload = build_bitbucket_trigger_pipeline_payload(git_ref)?;
        let bytes = self.post_json(
            repo,
            "pipelines/",
            Some(&payload),
            "Triggering a Bitbucket pipeline",
        )?;
        let pipe: BbPipelineRaw = serde_json::from_slice(&bytes)
            .map_err(|e| CommandError::from(format!("Invalid Bitbucket pipeline JSON: {e}")))?;
        Ok(format!("Triggered Bitbucket Build #{}.", pipe.build_number))
    }

    fn rerun_pipeline(&self, repo: &ForgeRepoRef, run_id: u64) -> Result<String, CommandError> {
        if run_id == 0 {
            return Err(CommandError::from(
                "Invalid Bitbucket pipeline build number",
            ));
        }
        let body = self.get_json(repo, &format!("pipelines/{run_id}"))?;
        let pipe: BbPipelineRaw = serde_json::from_slice(&body)
            .map_err(|e| CommandError::from(format!("Invalid Bitbucket pipeline JSON: {e}")))?;
        let target_ref = pipe
            .target
            .map(|t| t.ref_name)
            .filter(|r| !r.is_empty())
            .ok_or_else(|| {
                CommandError::from(format!(
                    "Bitbucket Build #{run_id} has no branch ref to re-run"
                ))
            })?;
        self.trigger_pipeline(repo, &target_ref, None)
    }

    fn cancel_pipeline(&self, repo: &ForgeRepoRef, run_id: u64) -> Result<String, CommandError> {
        if run_id == 0 {
            return Err(CommandError::from(
                "Invalid Bitbucket pipeline build number",
            ));
        }
        let body = self.get_json(repo, &format!("pipelines/{run_id}"))?;
        let pipe: BbPipelineRaw = serde_json::from_slice(&body)
            .map_err(|e| CommandError::from(format!("Invalid Bitbucket pipeline JSON: {e}")))?;
        let uuid = pipe.uuid.trim();
        if uuid.is_empty() {
            return Err(CommandError::from(format!(
                "Bitbucket Build #{run_id} did not return a pipeline UUID"
            )));
        }
        self.post_json(
            repo,
            &format!("pipelines/{uuid}/stopPipeline"),
            None,
            "Stopping a Bitbucket pipeline",
        )?;
        Ok(format!(
            "Requested cancellation for Bitbucket Build #{run_id}."
        ))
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
struct BbEndpoint {
    #[serde(default)]
    branch: Option<BbBranch>,
    #[serde(default)]
    commit: Option<BbPipelineCommit>,
}

#[derive(Debug, Deserialize)]
struct BbParticipant {
    #[serde(default)]
    approved: bool,
    #[serde(default)]
    state: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BbBuildStatusRaw {
    #[serde(default)]
    state: String,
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
    uuid: String,
    #[serde(default)]
    build_number: u64,
    #[serde(default)]
    state: Option<BbPipelineState>,
    #[serde(default)]
    target: Option<BbPipelineTarget>,
    #[serde(default)]
    links: Option<BbLinks>,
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
                is_draft: pr.draft,
                ci_status: "unknown".to_string(),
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
    parse_bitbucket_pipelines_for(bytes, None)
}

pub fn parse_bitbucket_pipelines_for(
    bytes: &[u8],
    repo: Option<&ForgeRepoRef>,
) -> Result<Vec<ForgePipelineRun>, CommandError> {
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
            let url = p
                .links
                .and_then(|l| l.html)
                .map(|h| h.href)
                .filter(|u| !u.is_empty())
                .or_else(|| {
                    repo.map(|r| {
                        format!(
                            "https://{}/{}/pipelines/results/{}",
                            r.host, r.full_path, p.build_number
                        )
                    })
                })
                .unwrap_or_default();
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
                url,
                created_at: p.created_on.clone(),
                updated_at: p.completed_on.unwrap_or(p.created_on),
            }
        })
        .collect())
}

pub fn parse_bitbucket_ci_status(bytes: &[u8]) -> Result<String, CommandError> {
    let page: BbPage<BbBuildStatusRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket statuses JSON: {e}")))?;
    if page.values.is_empty() {
        return Ok("unknown".to_string());
    }
    let mut saw_pending = false;
    let mut saw_success = false;
    for item in &page.values {
        match item.state.to_ascii_uppercase().as_str() {
            "FAILED" | "STOPPED" => return Ok("failure".to_string()),
            "INPROGRESS" => saw_pending = true,
            "SUCCESSFUL" => saw_success = true,
            _ => {}
        }
    }
    if saw_pending {
        Ok("pending".to_string())
    } else if saw_success {
        Ok("success".to_string())
    } else {
        Ok("unknown".to_string())
    }
}

pub fn parse_bitbucket_pr_detail(
    bytes: &[u8],
    diffstat: &[BitbucketDiffStatEntry],
    ci_status: &str,
) -> Result<PullRequestDetail, CommandError> {
    let pr: BbPrRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket PR detail JSON: {e}")))?;
    let (body, body_truncated) = truncate_pr_body(&pr.description);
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
        merge_state: pr.state.to_ascii_lowercase(),
        review_decision,
        ci_status: if ci_status.is_empty() {
            "unknown".to_string()
        } else {
            ci_status.to_string()
        },
    })
}

pub fn build_bitbucket_create_pr_payload(
    title: &str,
    body: &str,
    head_branch: &str,
    base_branch: &str,
    draft: bool,
) -> Result<Value, CommandError> {
    let clean_title = title.trim();
    if clean_title.is_empty() {
        return Err(CommandError::from("Pull request title cannot be empty"));
    }
    let clean_head = head_branch.trim();
    let clean_base = base_branch.trim();
    if clean_head.is_empty() || clean_base.is_empty() {
        return Err(CommandError::from(
            "Source and destination branches must not be empty",
        ));
    }
    Ok(serde_json::json!({
        "title": clean_title,
        "description": body,
        "source": { "branch": { "name": clean_head } },
        "destination": { "branch": { "name": clean_base } },
        "draft": draft,
    }))
}

pub fn build_bitbucket_merge_pr_payload(
    method: PrMergeMethod,
    delete_branch: bool,
) -> Result<Value, CommandError> {
    let strategy = match method {
        PrMergeMethod::Squash => "squash",
        PrMergeMethod::Merge => "merge_commit",
        PrMergeMethod::Rebase => {
            return Err(CommandError::from(
                "Bitbucket Cloud REST 2.0 does not support rebase merges; choose squash or merge commit.",
            ))
        }
    };
    Ok(serde_json::json!({
        "merge_strategy": strategy,
        "close_source_branch": delete_branch,
    }))
}

pub fn build_bitbucket_create_issue_payload(
    title: &str,
    body: &str,
    labels: &[String],
) -> Result<Value, CommandError> {
    let clean_title = title.trim();
    if clean_title.is_empty() {
        return Err(CommandError::from("Issue title cannot be empty"));
    }
    let kind = labels
        .iter()
        .map(|l| l.trim().to_ascii_lowercase())
        .find(|l| matches!(l.as_str(), "bug" | "enhancement" | "proposal" | "task"))
        .unwrap_or_else(|| "bug".to_string());
    Ok(serde_json::json!({
        "title": clean_title,
        "content": { "raw": body },
        "kind": kind,
    }))
}

pub fn build_bitbucket_trigger_pipeline_payload(git_ref: &str) -> Result<Value, CommandError> {
    let clean_ref = git_ref.trim();
    if clean_ref.is_empty() {
        return Err(CommandError::from("Branch name cannot be empty"));
    }
    Ok(serde_json::json!({
        "target": {
            "ref_type": "branch",
            "type": "pipeline_ref_target",
            "ref_name": clean_ref,
        }
    }))
}

pub fn parse_bitbucket_created_pr(bytes: &[u8]) -> Result<String, CommandError> {
    let pr: BbPrRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket created PR JSON: {e}")))?;
    Ok(pr
        .links
        .and_then(|l| l.html)
        .map(|h| h.href)
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| format!("Opened Bitbucket pull request #{}.", pr.id)))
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
    fn parses_bitbucket_draft_pr_detail_ci_status_and_pipeline_urls() {
        let repo = ForgeRepoRef {
            kind: ForgeKind::Bitbucket,
            host: "bitbucket.org".to_string(),
            owner: "acme".to_string(),
            name: "app".to_string(),
            full_path: "acme/app".to_string(),
        };
        let prs = parse_bitbucket_prs(
            br#"{"values":[{"id":15,"title":"WIP","state":"OPEN","draft":true}]}"#,
        )
        .unwrap();
        assert!(prs[0].is_draft);

        let ci = parse_bitbucket_ci_status(
            br#"{"values":[{"state":"SUCCESSFUL"},{"state":"INPROGRESS"}]}"#,
        )
        .unwrap();
        assert_eq!(ci, "pending");
        let ci_fail =
            parse_bitbucket_ci_status(br#"{"values":[{"state":"SUCCESSFUL"},{"state":"FAILED"}]}"#)
                .unwrap();
        assert_eq!(ci_fail, "failure");

        let diffstat = vec![BitbucketDiffStatEntry {
            path: "src/lib.rs".to_string(),
            status: "modified".to_string(),
            lines_added: 14,
            lines_removed: 3,
        }];
        let detail = parse_bitbucket_pr_detail(
            br#"{
                "id": 15,
                "title": "Add Bitbucket detail",
                "description": "Body text",
                "state": "OPEN",
                "draft": false,
                "source": {"branch": {"name": "feat/bb"}, "commit": {"hash": "1122334455"}},
                "destination": {"branch": {"name": "main"}},
                "links": {"html": {"href": "https://bitbucket.org/acme/app/pull-requests/15"}},
                "author": {"nickname": "ada"},
                "participants": [{"approved": true, "state": "approved"}]
            }"#,
            &diffstat,
            "success",
        )
        .unwrap();
        assert_eq!(detail.head_oid, "1122334455");
        assert_eq!(detail.additions, 14);
        assert_eq!(detail.deletions, 3);
        assert_eq!(detail.changed_files, 1);
        assert_eq!(detail.review_decision, "APPROVED");
        assert_eq!(detail.ci_status, "success");

        let pipes = parse_bitbucket_pipelines_for(
            br#"{"values":[{
                "uuid": "{abc}",
                "build_number": 88,
                "state": {"name": "COMPLETED", "result": {"name": "SUCCESSFUL"}},
                "target": {"ref_name": "main", "commit": {"hash": "deadbeef"}},
                "created_on": "2026-02-01T10:00:00Z"
            }]}"#,
            Some(&repo),
        )
        .unwrap();
        assert_eq!(
            pipes[0].url,
            "https://bitbucket.org/acme/app/pipelines/results/88"
        );
    }

    #[test]
    fn builds_bitbucket_write_payloads_and_gates_capabilities() {
        let provider = BitbucketProvider::new();
        let caps = provider.capabilities();
        assert!(caps.can_request_changes);
        assert!(caps.supports_squash_merge);
        assert!(!caps.supports_rebase_merge);
        assert!(!caps.supports_security_alerts);

        let create =
            build_bitbucket_create_pr_payload("Title", "Desc", "feat/x", "main", true).unwrap();
        assert_eq!(create["source"]["branch"]["name"], "feat/x");
        assert_eq!(create["destination"]["branch"]["name"], "main");
        assert_eq!(create["draft"], true);

        let merge = build_bitbucket_merge_pr_payload(PrMergeMethod::Squash, true).unwrap();
        assert_eq!(merge["merge_strategy"], "squash");
        assert_eq!(merge["close_source_branch"], true);
        assert!(build_bitbucket_merge_pr_payload(PrMergeMethod::Rebase, false).is_err());

        let pipe = build_bitbucket_trigger_pipeline_payload("main").unwrap();
        assert_eq!(pipe["target"]["ref_name"], "main");
    }
}
