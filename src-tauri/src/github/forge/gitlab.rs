//! GitLab REST v4 provider (Merge Requests, Pipelines, Issues, Note posting).
//!
//! Uses SSRF-validated HTTPS endpoints and OS Keychain (`com.gitpulse.desktop.forge.gitlab`)
//! with `GITLAB_TOKEN` / `GL_TOKEN` environment fallback. Zero proxy/relay coupling.

use super::{
    configured_self_hosted_gitlab_hosts, forge_http_request, is_trusted_gitlab_host,
    is_valid_forge_host, lookup_forge_token, normalize_forge_host, validate_https_api_base,
    ForgeCapabilities, ForgeIssue, ForgeKind, ForgeNoteReceipt, ForgePage, ForgePipelineRun,
    ForgePrActionResult, ForgeProvider, ForgePullRequest, ForgeRepoRef,
};
use crate::github::{
    parse_pr_diff, PrMergeMethod, PrReviewVerdict, PullRequestDetail, PullRequestDiff,
    PR_BODY_DISPLAY_BYTES,
};
use crate::ipc_error::CommandError;
use http::Method;
use serde::Deserialize;
use url::Url;

pub const GITLAB_KEYCHAIN_SERVICE: &str = "com.gitpulse.desktop.forge.gitlab";
const GITLAB_TOKEN_ENVS: &[&str] = &["GITLAB_TOKEN", "GL_TOKEN"];

/// GitLab REST v4 [`ForgeProvider`] implementation supporting gitlab.com and self-hosted GitLab.
#[derive(Debug, Default, Clone)]
pub struct GitLabProvider;

impl GitLabProvider {
    pub fn new() -> Self {
        Self
    }

    /// URL-encodes a GitLab project path (`group/subgroup/repo` -> `group%2Fsubgroup%2Frepo`).
    pub fn encode_project_path(full_path: &str) -> String {
        let mut out = String::with_capacity(full_path.len() + 8);
        for b in full_path.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    out.push(b as char);
                }
                _ => {
                    use std::fmt::Write;
                    let _ = write!(&mut out, "%{b:02X}");
                }
            }
        }
        out
    }

    /// Builds an SSRF-validated GitLab REST v4 URL for a project endpoint.
    pub fn project_endpoint(repo: &ForgeRepoRef, suffix: &str) -> Result<Url, CommandError> {
        if !is_valid_forge_host(&repo.host) {
            return Err(CommandError::from("Invalid GitLab host"));
        }
        let encoded = Self::encode_project_path(&repo.full_path);
        let raw = format!("https://{}/api/v4/projects/{encoded}/{suffix}", repo.host);
        validate_https_api_base(&raw)
    }

    fn auth_token(host: &str) -> Option<zeroize::Zeroizing<String>> {
        let normalized = normalize_forge_host(host);
        let extra_hosts = configured_self_hosted_gitlab_hosts();
        let allow_env_fallback = is_trusted_gitlab_host(&normalized, &extra_hosts);
        lookup_forge_token(
            GITLAB_KEYCHAIN_SERVICE,
            &normalized,
            GITLAB_TOKEN_ENVS,
            allow_env_fallback,
        )
    }

    fn get_json(&self, repo: &ForgeRepoRef, suffix: &str) -> Result<Vec<u8>, CommandError> {
        Ok(self.get_json_with_headers(repo, suffix)?.0)
    }

    fn get_json_with_headers(
        &self,
        repo: &ForgeRepoRef,
        suffix: &str,
    ) -> Result<(Vec<u8>, std::collections::HashMap<String, String>), CommandError> {
        let url = Self::project_endpoint(repo, suffix)?;
        let token = Self::auth_token(&repo.host);
        let mut headers = Vec::new();
        if let Some(ref tok) = token {
            headers.push(("PRIVATE-TOKEN", tok.as_str(), true));
        }
        let resp = forge_http_request(Method::GET, url, &headers, None)?;
        if resp.status == 401 || resp.status == 403 {
            return Err(CommandError::from(format!(
                "GitLab authentication required for {} (HTTP {}). Store a token in Keychain or set GITLAB_TOKEN.",
                repo.host, resp.status
            )));
        }
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "GitLab API returned HTTP {} for {}",
                resp.status, repo.full_path
            )));
        }
        Ok((resp.body, resp.headers))
    }

    fn require_token(host: &str, action: &str) -> Result<zeroize::Zeroizing<String>, CommandError> {
        Self::auth_token(host).ok_or_else(|| {
            CommandError::from(format!(
                "{action} on {host} requires a GitLab token in Accounts & Forges or GITLAB_TOKEN."
            ))
        })
    }

    fn mutate_json(
        &self,
        method: Method,
        repo: &ForgeRepoRef,
        suffix: &str,
        action: &str,
        payload: Option<&serde_json::Value>,
    ) -> Result<Vec<u8>, CommandError> {
        let token = Self::require_token(&repo.host, action)?;
        let url = Self::project_endpoint(repo, suffix)?;
        let headers = [("PRIVATE-TOKEN", token.as_str(), true)];
        let resp = forge_http_request(method, url, &headers, payload)?;
        if resp.status == 401 || resp.status == 403 {
            return Err(CommandError::from(format!(
                "GitLab authentication required for {} (HTTP {}). Save a token with api scope in Accounts & Forges or set GITLAB_TOKEN.",
                repo.host, resp.status
            )));
        }
        if !(200..300).contains(&resp.status) {
            let detail = extract_gitlab_error_message(&resp.body);
            return Err(CommandError::from(if detail.is_empty() {
                format!("{action} failed with HTTP {}", resp.status)
            } else {
                format!("{action} failed (HTTP {}): {detail}", resp.status)
            }));
        }
        Ok(resp.body)
    }

    /// Fetches the bounded trace log of the first failed job in a GitLab
    /// pipeline (capped by [`super::MAX_FORGE_RESPONSE_BYTES`]).
    pub fn fetch_failed_pipeline_log(
        &self,
        repo: &ForgeRepoRef,
        pipeline_id: u64,
    ) -> Result<String, CommandError> {
        #[derive(Deserialize)]
        struct GitLabJobId {
            id: u64,
        }
        let jobs_body = self.get_json(
            repo,
            &format!("pipelines/{pipeline_id}/jobs?scope[]=failed&per_page=5"),
        )?;
        let jobs: Vec<GitLabJobId> = serde_json::from_slice(&jobs_body)
            .map_err(|e| CommandError::from(format!("Invalid GitLab jobs JSON: {e}")))?;
        let Some(job) = jobs.first() else {
            return Ok(String::new());
        };
        let trace_bytes = self.get_json(repo, &format!("jobs/{}/trace", job.id))?;
        Ok(String::from_utf8_lossy(&trace_bytes).into_owned())
    }
}

/// Parses GitLab REST pagination headers (`X-Total`, `X-Next-Page`) into
/// `(total_count, has_more, next_cursor)`.
pub fn parse_gitlab_pagination_headers(
    headers: &std::collections::HashMap<String, String>,
) -> (Option<u64>, bool, Option<String>) {
    let total_count = headers
        .get("x-total")
        .and_then(|v| v.trim().parse::<u64>().ok());
    let next_cursor = headers
        .get("x-next-page")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    let has_more = next_cursor.is_some();
    (total_count, has_more, next_cursor)
}

impl ForgeProvider for GitLabProvider {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitLab
    }

    fn capabilities(&self) -> ForgeCapabilities {
        ForgeCapabilities {
            diffs: true,
            approvals: true,
            merges: true,
            pipelines: true,
            releases: false,
            comments: true,
            checkout: true,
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
        mr_iid: u64,
    ) -> Result<PullRequestDetail, CommandError> {
        let body = self.get_json(repo, &format!("merge_requests/{mr_iid}"))?;
        parse_gitlab_mr_detail(&body)
    }

    fn get_pull_request_diff(
        &self,
        repo: &ForgeRepoRef,
        mr_iid: u64,
    ) -> Result<PullRequestDiff, CommandError> {
        let body = self.get_json(repo, &format!("merge_requests/{mr_iid}/changes"))?;
        parse_gitlab_mr_diff(mr_iid, &body)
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
        let (body, headers) =
            self.get_json_with_headers(repo, "merge_requests?state=opened&per_page=50")?;
        let items = parse_gitlab_mrs(&body)?;
        let (total_count, has_more, next_cursor) = parse_gitlab_pagination_headers(&headers);
        Ok(ForgePage {
            items,
            total_count,
            has_more,
            next_cursor,
        })
    }

    fn list_pipelines_page(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<ForgePage<ForgePipelineRun>, CommandError> {
        let (body, headers) = self.get_json_with_headers(repo, "pipelines?per_page=20")?;
        let items = parse_gitlab_pipelines(&body)?;
        let (total_count, has_more, next_cursor) = parse_gitlab_pagination_headers(&headers);
        Ok(ForgePage {
            items,
            total_count,
            has_more,
            next_cursor,
        })
    }

    fn list_issues_page(&self, repo: &ForgeRepoRef) -> Result<ForgePage<ForgeIssue>, CommandError> {
        let (body, headers) =
            self.get_json_with_headers(repo, "issues?state=opened&per_page=50")?;
        let items = parse_gitlab_issues(&body)?;
        let (total_count, has_more, next_cursor) = parse_gitlab_pagination_headers(&headers);
        Ok(ForgePage {
            items,
            total_count,
            has_more,
            next_cursor,
        })
    }

    fn post_note(
        &self,
        repo: &ForgeRepoRef,
        mr_iid: u64,
        body: &str,
    ) -> Result<ForgeNoteReceipt, CommandError> {
        let trimmed = body.trim();
        if trimmed.is_empty() {
            return Err(CommandError::from("GitLab note body cannot be empty"));
        }
        let token = Self::auth_token(&repo.host).ok_or_else(|| {
            CommandError::from(format!(
                "Posting a GitLab note to {} requires a token in Keychain or GITLAB_TOKEN",
                repo.host
            ))
        })?;
        let url = Self::project_endpoint(repo, &format!("merge_requests/{mr_iid}/notes"))?;
        let payload = serde_json::json!({ "body": trimmed });
        let headers = [("PRIVATE-TOKEN", token.as_str(), true)];
        let resp = forge_http_request(Method::POST, url, &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "GitLab note post failed with HTTP {}",
                resp.status
            )));
        }
        parse_gitlab_note(&resp.body)
    }

    fn submit_review(
        &self,
        repo: &ForgeRepoRef,
        mr_iid: u64,
        verdict: PrReviewVerdict,
        body: &str,
    ) -> Result<String, CommandError> {
        let token = Self::auth_token(&repo.host).ok_or_else(|| {
            CommandError::from(format!(
                "Submitting a GitLab review on {} requires a token in Accounts & Forges or GITLAB_TOKEN",
                repo.host
            ))
        })?;
        let trimmed = body.trim();
        match verdict {
            PrReviewVerdict::Approve => {
                let url =
                    Self::project_endpoint(repo, &format!("merge_requests/{mr_iid}/approve"))?;
                let headers = [("PRIVATE-TOKEN", token.as_str(), true)];
                let resp = forge_http_request(Method::POST, url, &headers, None)?;
                if !(200..300).contains(&resp.status) {
                    return Err(CommandError::from(format!(
                        "GitLab MR approval failed with HTTP {}",
                        resp.status
                    )));
                }
                if !trimmed.is_empty() {
                    let _ = self.post_note(repo, mr_iid, trimmed);
                }
                Ok(format!("Approved merge request !{mr_iid} on GitLab"))
            }
            PrReviewVerdict::Comment | PrReviewVerdict::RequestChanges => {
                if trimmed.is_empty() {
                    return Err(CommandError::from("Review comment body cannot be empty"));
                }
                let note_text = if verdict == PrReviewVerdict::RequestChanges {
                    format!("Changes requested:\n\n{trimmed}")
                } else {
                    trimmed.to_string()
                };
                let receipt = self.post_note(repo, mr_iid, &note_text)?;
                Ok(format!(
                    "Posted review note #{} on merge request !{mr_iid}",
                    receipt.id
                ))
            }
        }
    }

    fn merge_pull_request(
        &self,
        repo: &ForgeRepoRef,
        mr_iid: u64,
        method: PrMergeMethod,
        delete_branch: bool,
        head_oid: &str,
    ) -> Result<String, CommandError> {
        let token = Self::auth_token(&repo.host).ok_or_else(|| {
            CommandError::from(format!(
                "Merging a GitLab MR on {} requires a token in Accounts & Forges or GITLAB_TOKEN",
                repo.host
            ))
        })?;
        let url = Self::project_endpoint(repo, &format!("merge_requests/{mr_iid}/merge"))?;
        let mut payload = serde_json::json!({
            "squash": matches!(method, PrMergeMethod::Squash),
            "should_remove_source_branch": delete_branch,
        });
        if !head_oid.trim().is_empty() {
            payload["sha"] = serde_json::Value::String(head_oid.trim().to_string());
        }
        let headers = [("PRIVATE-TOKEN", token.as_str(), true)];
        let resp = forge_http_request(Method::PUT, url, &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "GitLab merge failed with HTTP {}",
                resp.status
            )));
        }
        Ok(format!("Merged merge request !{mr_iid} on GitLab"))
    }

    fn create_issue(
        &self,
        repo: &ForgeRepoRef,
        title: &str,
        body: &str,
        labels: &[String],
    ) -> Result<String, CommandError> {
        let mut payload = serde_json::json!({
            "title": title.trim(),
            "description": body,
        });
        let joined_labels: Vec<&str> = labels
            .iter()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect();
        if !joined_labels.is_empty() {
            payload["labels"] = serde_json::Value::String(joined_labels.join(","));
        }
        let resp_body = self.mutate_json(
            Method::POST,
            repo,
            "issues",
            "Creating a GitLab issue",
            Some(&payload),
        )?;
        let created: GitLabIssueCreated = serde_json::from_slice(&resp_body)
            .map_err(|e| CommandError::from(format!("Invalid GitLab issue response JSON: {e}")))?;
        if !created.web_url.is_empty() {
            Ok(created.web_url)
        } else {
            Ok(format!("Created issue #{}.", created.iid))
        }
    }

    fn retry_pipeline(
        &self,
        repo: &ForgeRepoRef,
        pipeline_id: u64,
    ) -> Result<String, CommandError> {
        if pipeline_id == 0 {
            return Err(CommandError::from("Invalid pipeline ID"));
        }
        let _ = self.mutate_json(
            Method::POST,
            repo,
            &format!("pipelines/{pipeline_id}/retry"),
            "Retrying a GitLab pipeline",
            None,
        )?;
        Ok(format!("Retried pipeline #{pipeline_id}."))
    }

    fn cancel_pipeline(
        &self,
        repo: &ForgeRepoRef,
        pipeline_id: u64,
    ) -> Result<String, CommandError> {
        if pipeline_id == 0 {
            return Err(CommandError::from("Invalid pipeline ID"));
        }
        let _ = self.mutate_json(
            Method::POST,
            repo,
            &format!("pipelines/{pipeline_id}/cancel"),
            "Canceling a GitLab pipeline",
            None,
        )?;
        Ok(format!("Canceled pipeline #{pipeline_id}."))
    }

    fn verify_auth(&self, host: &str) -> Result<Option<String>, CommandError> {
        let token = Self::auth_token(host).ok_or_else(|| {
            CommandError::from(format!(
                "No GitLab token configured for {host}. Save a token in Accounts & Forges."
            ))
        })?;
        let url = validate_https_api_base(&format!("https://{host}/api/v4/user"))?;
        let headers = [("PRIVATE-TOKEN", token.as_str(), true)];
        let resp = forge_http_request(Method::GET, url, &headers, None)?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "GitLab authentication failed for {host} (HTTP {})",
                resp.status
            )));
        }
        let user: GitLabUser = serde_json::from_slice(&resp.body)
            .map_err(|e| CommandError::from(format!("Invalid GitLab user JSON: {e}")))?;
        Ok(if user.username.is_empty() {
            None
        } else {
            Some(user.username)
        })
    }

    fn get_pull_request_body(
        &self,
        repo: &ForgeRepoRef,
        mr_iid: u64,
    ) -> Result<String, CommandError> {
        let body = self.get_json(repo, &format!("merge_requests/{mr_iid}"))?;
        parse_gitlab_mr_body(&body)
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
        let token = Self::auth_token(&repo.host).ok_or_else(|| {
            CommandError::from(format!(
                "Creating a GitLab merge request on {} requires a token in Keychain or GITLAB_TOKEN",
                repo.host
            ))
        })?;
        let url = Self::project_endpoint(repo, "merge_requests")?;
        let payload = build_gitlab_create_mr_payload(head, base, title, body, draft);
        let headers = [("PRIVATE-TOKEN", token.as_str(), true)];
        let resp = forge_http_request(Method::POST, url, &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "GitLab MR create failed with HTTP {}",
                resp.status
            )));
        }
        parse_gitlab_mr_action_result(&resp.body)
    }

    fn edit_pull_request(
        &self,
        repo: &ForgeRepoRef,
        mr_iid: u64,
        base: Option<&str>,
        body: Option<&str>,
    ) -> Result<ForgePrActionResult, CommandError> {
        let token = Self::auth_token(&repo.host).ok_or_else(|| {
            CommandError::from(format!(
                "Updating a GitLab merge request on {} requires a token in Keychain or GITLAB_TOKEN",
                repo.host
            ))
        })?;
        let url = Self::project_endpoint(repo, &format!("merge_requests/{mr_iid}"))?;
        let payload = build_gitlab_edit_mr_payload(base, body);
        let headers = [("PRIVATE-TOKEN", token.as_str(), true)];
        let resp = forge_http_request(Method::PUT, url, &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "GitLab MR update failed with HTTP {}",
                resp.status
            )));
        }
        parse_gitlab_mr_action_result(&resp.body)
    }
}

#[derive(Debug, Deserialize)]
struct GitLabUser {
    #[serde(default)]
    username: String,
}

#[derive(Debug, Deserialize)]
struct GitLabMrRaw {
    iid: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    state: String,
    #[serde(default)]
    source_branch: String,
    #[serde(default)]
    target_branch: String,
    #[serde(default)]
    web_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    work_in_progress: bool,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    author: Option<GitLabUser>,
    #[serde(default)]
    detailed_merge_status: String,
    #[serde(default)]
    head_pipeline: Option<GitLabHeadPipeline>,
    #[serde(default)]
    approved: Option<bool>,
    #[serde(default)]
    approvals_left: Option<u64>,
    #[serde(default)]
    first_review_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitLabHeadPipeline {
    #[serde(default)]
    status: String,
}

#[derive(Debug, Deserialize)]
struct GitLabIssueCreated {
    iid: u64,
    #[serde(default)]
    web_url: String,
}

#[derive(Debug, Deserialize)]
struct GitLabPipelineRaw {
    id: u64,
    #[serde(default)]
    status: String,
    #[serde(rename = "ref", default)]
    git_ref: String,
    #[serde(default)]
    sha: String,
    #[serde(default)]
    web_url: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
}

#[derive(Debug, Deserialize)]
struct GitLabIssueRaw {
    iid: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    web_url: String,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    author: Option<GitLabUser>,
}

#[derive(Debug, Deserialize)]
struct GitLabMrDetailRaw {
    iid: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    source_branch: String,
    #[serde(default)]
    target_branch: String,
    #[serde(default)]
    web_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    work_in_progress: bool,
    #[serde(default)]
    sha: String,
    #[serde(default)]
    merge_status: String,
    #[serde(default)]
    detailed_merge_status: String,
    #[serde(default)]
    changes_count: Option<String>,
    #[serde(default)]
    author: Option<GitLabUser>,
}

#[derive(Debug, Deserialize)]
struct GitLabChangeEntry {
    #[serde(default)]
    old_path: String,
    #[serde(default)]
    new_path: String,
    #[serde(default)]
    diff: String,
}

#[derive(Debug, Deserialize)]
struct GitLabChangesResponse {
    #[serde(default)]
    changes: Vec<GitLabChangeEntry>,
}

pub fn parse_gitlab_mr_detail(bytes: &[u8]) -> Result<PullRequestDetail, CommandError> {
    let mr: GitLabMrDetailRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR detail JSON: {e}")))?;
    let body_truncated = mr.description.len() > PR_BODY_DISPLAY_BYTES;
    let body = if body_truncated {
        let mut cut = PR_BODY_DISPLAY_BYTES;
        while !mr.description.is_char_boundary(cut) {
            cut -= 1;
        }
        mr.description[..cut].to_string()
    } else {
        mr.description
    };
    let changed_files = mr
        .changes_count
        .as_deref()
        .and_then(|s| s.trim_end_matches('+').parse::<u64>().ok())
        .unwrap_or(0);
    let mergeable = match mr.merge_status.as_str() {
        "can_be_merged" => "MERGEABLE",
        "cannot_be_merged" => "CONFLICTING",
        _ => "UNKNOWN",
    };
    Ok(PullRequestDetail {
        number: mr.iid,
        title: mr.title,
        state: normalize_gitlab_mr_state(&mr.state),
        url: mr.web_url,
        is_draft: mr.draft || mr.work_in_progress,
        author: mr.author.map(|u| u.username).unwrap_or_default(),
        head_ref: mr.source_branch,
        base_ref: mr.target_branch,
        head_oid: mr.sha,
        body,
        body_truncated,
        additions: 0,
        deletions: 0,
        changed_files,
        mergeable: mergeable.to_string(),
        merge_state: if mr.detailed_merge_status.is_empty() {
            "UNKNOWN".to_string()
        } else {
            mr.detailed_merge_status.to_ascii_uppercase()
        },
        review_decision: String::new(),
        ci_status: mr.detailed_merge_status,
        commits: Vec::new(),
        checks: Vec::new(),
        checks_truncated: false,
        comments: Vec::new(),
        comments_truncated: false,
        reviews: Vec::new(),
        reviews_truncated: false,
    })
}

pub fn parse_gitlab_mr_diff(mr_iid: u64, bytes: &[u8]) -> Result<PullRequestDiff, CommandError> {
    let resp: GitLabChangesResponse = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR changes JSON: {e}")))?;
    let mut patch = String::new();
    for entry in resp.changes {
        let old_p = if entry.old_path.is_empty() {
            &entry.new_path
        } else {
            &entry.old_path
        };
        let new_p = if entry.new_path.is_empty() {
            &entry.old_path
        } else {
            &entry.new_path
        };
        patch.push_str(&format!("diff --git a/{old_p} b/{new_p}\n"));
        patch.push_str(&format!("--- a/{old_p}\n+++ b/{new_p}\n"));
        patch.push_str(&entry.diff);
        if !patch.ends_with('\n') {
            patch.push('\n');
        }
    }
    Ok(parse_pr_diff(mr_iid, &patch))
}

#[derive(Debug, Deserialize)]
struct GitLabNoteRaw {
    id: u64,
    #[serde(default)]
    body: String,
}

fn extract_gitlab_error_message(bytes: &[u8]) -> String {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return String::new();
    };
    if let Some(msg) = val.get("message") {
        if let Some(s) = msg.as_str() {
            return s.chars().take(240).collect();
        }
        return msg.to_string().chars().take(240).collect();
    }
    if let Some(err) = val.get("error").and_then(|v| v.as_str()) {
        return err.chars().take(240).collect();
    }
    String::new()
}

/// Normalizes GitLab `head_pipeline.status` into the shared CI status vocabulary
/// (`success`, `failure`, `cancelled`, `in_progress`, `pending`, `skipped`, `unknown`)
/// expected by `GitHubPanel` and `src/lib/work/projection.ts`.
pub fn normalize_gitlab_ci_status(
    head_pipeline_status: Option<&str>,
    detailed_merge_status: &str,
) -> String {
    if let Some(raw) = head_pipeline_status {
        let lower = raw.trim().to_ascii_lowercase();
        if !lower.is_empty() {
            return match lower.as_str() {
                "success" => "success".to_string(),
                "failed" => "failure".to_string(),
                "canceled" | "cancelled" => "cancelled".to_string(),
                "running" => "in_progress".to_string(),
                "pending"
                | "created"
                | "waiting_for_resource"
                | "preparing"
                | "manual"
                | "scheduled" => "pending".to_string(),
                "skipped" => "skipped".to_string(),
                _ => "unknown".to_string(),
            };
        }
    }
    match detailed_merge_status.trim().to_ascii_lowercase().as_str() {
        "ci_still_running" => "in_progress".to_string(),
        "ci_must_pass" => "pending".to_string(),
        _ => "unknown".to_string(),
    }
}

/// Normalizes GitLab approval and merge-status metadata into the shared review decision
/// vocabulary (`APPROVED`, `CHANGES_REQUESTED`, `REVIEW_REQUIRED`, or empty).
pub fn normalize_gitlab_review_decision(
    approved: Option<bool>,
    approvals_left: Option<u64>,
    detailed_merge_status: &str,
) -> String {
    let status = detailed_merge_status.trim().to_ascii_lowercase();
    if status == "requested_changes" {
        return "CHANGES_REQUESTED".to_string();
    }
    if approved == Some(true) || status == "approved" {
        return "APPROVED".to_string();
    }
    if status == "not_approved" || approvals_left.is_some_and(|n| n > 0) {
        return "REVIEW_REQUIRED".to_string();
    }
    String::new()
}

pub fn parse_gitlab_mrs(bytes: &[u8]) -> Result<Vec<ForgePullRequest>, CommandError> {
    let raw: Vec<GitLabMrRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR JSON: {e}")))?;
    Ok(raw
        .into_iter()
        .map(|mr| {
            let ci_status = normalize_gitlab_ci_status(
                mr.head_pipeline.as_ref().map(|p| p.status.as_str()),
                &mr.detailed_merge_status,
            );
            let review_decision = normalize_gitlab_review_decision(
                mr.approved,
                mr.approvals_left,
                &mr.detailed_merge_status,
            );
            ForgePullRequest {
                number: mr.iid,
                title: mr.title,
                state: normalize_gitlab_mr_state(&mr.state),
                head_ref: mr.source_branch,
                base_ref: mr.target_branch,
                url: mr.web_url,
                is_draft: mr.draft || mr.work_in_progress,
                ci_status,
                created_at: mr.created_at,
                updated_at: mr.updated_at,
                author: mr.author.map(|u| u.username).unwrap_or_default(),
                review_decision,
                first_review_at: mr.first_review_at.unwrap_or_default(),
            }
        })
        .collect())
}

pub fn parse_gitlab_pipelines(bytes: &[u8]) -> Result<Vec<ForgePipelineRun>, CommandError> {
    let raw: Vec<GitLabPipelineRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab pipeline JSON: {e}")))?;
    Ok(raw
        .into_iter()
        .map(|p| {
            let (status, conclusion) = map_gitlab_pipeline_status(&p.status);
            ForgePipelineRun {
                id: p.id,
                name: format!("Pipeline #{}", p.id),
                status: status.to_string(),
                conclusion: conclusion.to_string(),
                branch: p.git_ref,
                sha: p.sha,
                url: p.web_url,
                created_at: p.created_at,
                updated_at: p.updated_at,
            }
        })
        .collect())
}

pub fn parse_gitlab_issues(bytes: &[u8]) -> Result<Vec<ForgeIssue>, CommandError> {
    let raw: Vec<GitLabIssueRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab issue JSON: {e}")))?;
    Ok(raw
        .into_iter()
        .map(|issue| ForgeIssue {
            number: issue.iid,
            title: issue.title,
            state: if issue.state.eq_ignore_ascii_case("opened") {
                "OPEN".to_string()
            } else {
                issue.state.to_ascii_uppercase()
            },
            url: issue.web_url,
            labels: issue.labels,
            updated_at: issue.updated_at,
            author: issue.author.map(|u| u.username).unwrap_or_default(),
        })
        .collect())
}

pub fn parse_gitlab_note(bytes: &[u8]) -> Result<ForgeNoteReceipt, CommandError> {
    let raw: GitLabNoteRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab note JSON: {e}")))?;
    Ok(ForgeNoteReceipt {
        id: raw.id.to_string(),
        url: None,
        body: raw.body,
    })
}

pub fn build_gitlab_create_mr_payload(
    head: &str,
    base: &str,
    title: &str,
    body: &str,
    draft: bool,
) -> serde_json::Value {
    let trimmed = title.trim();
    let final_title = if draft && !trimmed.to_ascii_lowercase().starts_with("draft:") {
        format!("Draft: {trimmed}")
    } else {
        trimmed.to_string()
    };
    serde_json::json!({
        "source_branch": head,
        "target_branch": base,
        "title": final_title,
        "description": body,
    })
}

pub fn build_gitlab_edit_mr_payload(base: Option<&str>, body: Option<&str>) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    if let Some(base_ref) = base {
        obj.insert(
            "target_branch".into(),
            serde_json::Value::String(base_ref.to_string()),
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

pub fn parse_gitlab_mr_action_result(bytes: &[u8]) -> Result<ForgePrActionResult, CommandError> {
    let raw: GitLabMrRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR JSON: {e}")))?;
    let url = if raw.web_url.is_empty() {
        None
    } else {
        Some(raw.web_url)
    };
    let output = url.clone().unwrap_or_else(|| format!("MR !{}", raw.iid));
    Ok(ForgePrActionResult {
        number: Some(raw.iid),
        url,
        output,
    })
}

pub fn parse_gitlab_mr_body(bytes: &[u8]) -> Result<String, CommandError> {
    let raw: GitLabMrRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR JSON: {e}")))?;
    Ok(raw.description.unwrap_or_default())
}

fn normalize_gitlab_mr_state(state: &str) -> String {
    match state.to_ascii_lowercase().as_str() {
        "opened" => "OPEN".to_string(),
        "merged" => "MERGED".to_string(),
        "closed" => "CLOSED".to_string(),
        other => other.to_ascii_uppercase(),
    }
}

fn map_gitlab_pipeline_status(status: &str) -> (&'static str, &'static str) {
    match status.to_ascii_lowercase().as_str() {
        "success" => ("completed", "success"),
        "failed" => ("completed", "failure"),
        "canceled" | "cancelled" => ("completed", "cancelled"),
        "skipped" => ("completed", "skipped"),
        "running" => ("in_progress", ""),
        "pending" | "created" | "waiting_for_resource" | "preparing" => ("queued", ""),
        _ => ("completed", "neutral"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;

    #[test]
    fn encodes_nested_gitlab_subgroup_project_path() {
        let encoded = GitLabProvider::encode_project_path("acme/platform/core-engine");
        assert_eq!(encoded, "acme%2Fplatform%2Fcore-engine");
    }

    #[test]
    fn builds_ssrf_safe_project_endpoint() {
        let repo = ForgeRepoRef {
            kind: ForgeKind::GitLab,
            host: "gitlab.com".to_string(),
            owner: "acme/team".to_string(),
            name: "app".to_string(),
            full_path: "acme/team/app".to_string(),
        };
        let url = GitLabProvider::project_endpoint(&repo, "merge_requests").unwrap();
        assert_eq!(
            url.as_str(),
            "https://gitlab.com/api/v4/projects/acme%2Fteam%2Fapp/merge_requests"
        );

        let ssrf_repo = ForgeRepoRef {
            host: "127.0.0.1".to_string(),
            ..repo.clone()
        };
        assert!(GitLabProvider::project_endpoint(&ssrf_repo, "merge_requests").is_err());

        for bad_host in [
            "gitlab.com:8443",
            "gitlab.com.",
            "localhost.",
            "127.0.0.1:443",
            "user@gitlab.com",
            "gitlab.com/evil#",
            "",
        ] {
            let bad_repo = ForgeRepoRef {
                host: bad_host.to_string(),
                ..repo.clone()
            };
            assert!(
                GitLabProvider::project_endpoint(&bad_repo, "merge_requests").is_err(),
                "project_endpoint must reject invalid host '{bad_host}'"
            );
        }
    }

    #[test]
    fn parses_gitlab_mrs_pipelines_issues_and_notes() {
        let mrs_json = br#"[{
            "iid": 42,
            "title": "feat: stacked merge requests",
            "state": "opened",
            "source_branch": "feat/stack",
            "target_branch": "main",
            "web_url": "https://gitlab.com/acme/app/-/merge_requests/42",
            "draft": true,
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-02T00:00:00Z",
            "author": {"username": "ada"},
            "detailed_merge_status": "ci_still_running"
        }]"#;
        let mrs = parse_gitlab_mrs(mrs_json).unwrap();
        assert_eq!(mrs.len(), 1);
        assert_eq!(mrs[0].number, 42);
        assert_eq!(mrs[0].state, "OPEN");
        assert!(mrs[0].is_draft);
        assert_eq!(mrs[0].author, "ada");

        let pipes_json = br#"[{
            "id": 99,
            "status": "failed",
            "ref": "main",
            "sha": "deadbeef",
            "web_url": "https://gitlab.com/acme/app/-/pipelines/99",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:05:00Z"
        }]"#;
        let pipes = parse_gitlab_pipelines(pipes_json).unwrap();
        assert_eq!(pipes[0].status, "completed");
        assert_eq!(pipes[0].conclusion, "failure");

        let issues_json = br#"[{
            "iid": 7,
            "title": "Fix timeout",
            "state": "opened",
            "web_url": "https://gitlab.com/acme/app/-/issues/7",
            "labels": ["bug"],
            "updated_at": "2026-01-03T00:00:00Z",
            "author": {"username": "grace"}
        }]"#;
        let issues = parse_gitlab_issues(issues_json).unwrap();
        assert_eq!(issues[0].number, 7);
        assert_eq!(issues[0].labels, vec!["bug"]);

        let note = parse_gitlab_note(br#"{"id": 555, "body": "LGTM"}"#).unwrap();
        assert_eq!(note.id, "555");
        assert_eq!(note.body, "LGTM");
    }

    #[test]
    fn ambient_gitlab_tokens_are_scoped_to_trusted_hosts() {
        let _lock = super::super::test_env::lock();
        let _hosts = super::super::test_env::ScopedEnvVar::set("WAYLODE_GITLAB_HOSTS", "");
        let _token =
            super::super::test_env::ScopedEnvVar::set("GITLAB_TOKEN", "glpat-canary-inert-0000");
        let _gl_token = super::super::test_env::ScopedEnvVar::set("GL_TOKEN", "");

        let dir = tempfile::tempdir().expect("tempdir");
        let repo_path = dir.path().to_str().expect("utf-8 tempdir");
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .status_locked()
            .expect("git init");
        assert!(status.success());
        let status = std::process::Command::new("git")
            .args([
                "remote",
                "add",
                "origin",
                "git@gitlab.untrusted.invalid:team/repo.git",
            ])
            .current_dir(dir.path())
            .status_locked()
            .expect("git remote add");
        assert!(status.success());
        crate::test_support::trust_repo(dir.path());

        let discovered =
            super::super::discover_forge_remote(repo_path).expect("discover_forge_remote failed");
        assert!(
            discovered.is_none(),
            "unconfigured gitlab.* host must not auto-classify"
        );

        let untrusted_repo = ForgeRepoRef {
            kind: ForgeKind::GitLab,
            host: "gitlab.untrusted.invalid".to_string(),
            owner: "team".to_string(),
            name: "repo".to_string(),
            full_path: "team/repo".to_string(),
        };
        assert!(GitLabProvider::auth_token(&untrusted_repo.host).is_none());

        let gl_err = GitLabProvider::new()
            .post_note(&untrusted_repo, 1, "inert-canary-note")
            .expect_err("must reject untrusted host")
            .into_message();
        assert!(
            gl_err.contains("requires a token"),
            "unexpected error: {gl_err}"
        );

        // Canonical gitlab.com and subdomains remain trusted.
        assert_eq!(
            GitLabProvider::auth_token("gitlab.com")
                .as_deref()
                .map(String::as_str),
            Some("glpat-canary-inert-0000")
        );
        assert_eq!(
            GitLabProvider::auth_token("Sub.GitLab.Com.")
                .as_deref()
                .map(String::as_str),
            Some("glpat-canary-inert-0000")
        );

        // Explicitly configured WAYLODE_GITLAB_HOSTS entries are trusted (case- and dot-normalized).
        let _configured = super::super::test_env::ScopedEnvVar::set(
            "WAYLODE_GITLAB_HOSTS",
            "GitLab.Corp.Example.",
        );
        assert_eq!(
            GitLabProvider::auth_token("gitlab.corp.example")
                .as_deref()
                .map(String::as_str),
            Some("glpat-canary-inert-0000")
        );
        assert!(GitLabProvider::auth_token("gitlab.untrusted.invalid").is_none());
    }

    #[test]
    fn normalizes_gitlab_mr_ci_status_and_review_decision() {
        let mrs_json = br#"[{
            "iid": 42,
            "title": "feat: stacked merge requests",
            "state": "opened",
            "source_branch": "feat/stack",
            "target_branch": "main",
            "web_url": "https://gitlab.com/acme/app/-/merge_requests/42",
            "draft": true,
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-02T00:00:00Z",
            "author": {"username": "ada"},
            "detailed_merge_status": "requested_changes",
            "head_pipeline": {"status": "failed"},
            "first_review_at": "2026-01-01T02:00:00Z"
        }]"#;
        let mrs = parse_gitlab_mrs(mrs_json).unwrap();
        assert_eq!(mrs[0].ci_status, "failure");
        assert_eq!(mrs[0].review_decision, "CHANGES_REQUESTED");
        assert_eq!(mrs[0].first_review_at, "2026-01-01T02:00:00Z");

        let pr_info = crate::github::PullRequestInfo::from(mrs[0].clone());
        assert_eq!(pr_info.ci_status, "failure");
        assert_eq!(pr_info.review_decision, "CHANGES_REQUESTED");
        assert_eq!(pr_info.first_review_at, "2026-01-01T02:00:00Z");

        assert_eq!(
            normalize_gitlab_ci_status(None, "ci_still_running"),
            "in_progress"
        );
        assert_eq!(
            normalize_gitlab_review_decision(Some(true), None, "mergeable"),
            "APPROVED"
        );
        assert_eq!(
            normalize_gitlab_review_decision(None, Some(1), "mergeable"),
            "REVIEW_REQUIRED"
        );
    }

    #[test]
    fn parses_gitlab_pagination_headers() {
        let mut headers = std::collections::HashMap::new();
        headers.insert("x-total".to_string(), "142".to_string());
        headers.insert("x-next-page".to_string(), "2".to_string());
        let (total, has_more, next_cursor) = parse_gitlab_pagination_headers(&headers);
        assert_eq!(total, Some(142));
        assert!(has_more);
        assert_eq!(next_cursor.as_deref(), Some("2"));

        let mut last_headers = std::collections::HashMap::new();
        last_headers.insert("x-total".to_string(), "142".to_string());
        last_headers.insert("x-next-page".to_string(), "".to_string());
        let (total2, has_more2, next_cursor2) = parse_gitlab_pagination_headers(&last_headers);
        assert_eq!(total2, Some(142));
        assert!(!has_more2);
        assert_eq!(next_cursor2, None);
    }

    #[test]
    fn builds_and_parses_gitlab_mr_create_edit_and_body() {
        let create_payload =
            build_gitlab_create_mr_payload("feat/b1", "main", "Add feature", "Notes", true);
        assert_eq!(create_payload["source_branch"], "feat/b1");
        assert_eq!(create_payload["target_branch"], "main");
        assert_eq!(create_payload["title"], "Draft: Add feature");
        assert_eq!(create_payload["description"], "Notes");

        let edit_payload = build_gitlab_edit_mr_payload(Some("feat/root"), Some("Updated"));
        assert_eq!(edit_payload["target_branch"], "feat/root");
        assert_eq!(edit_payload["description"], "Updated");

        let single_mr = br#"{"iid": 73, "web_url": "https://gitlab.com/acme/app/-/merge_requests/73", "description": "Author notes"}"#;
        let receipt = parse_gitlab_mr_action_result(single_mr).unwrap();
        assert_eq!(receipt.number, Some(73));
        assert_eq!(
            receipt.url.as_deref(),
            Some("https://gitlab.com/acme/app/-/merge_requests/73")
        );
        assert_eq!(parse_gitlab_mr_body(single_mr).unwrap(), "Author notes");
    }
}
