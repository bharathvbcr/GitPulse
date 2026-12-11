//! GitLab REST v4 provider (Merge Requests, Pipelines, Issues, Note posting).
//!
//! Uses SSRF-validated HTTPS endpoints and OS Keychain (`com.gitpulse.desktop.forge.gitlab`)
//! with `GITLAB_TOKEN` / `GL_TOKEN` environment fallback. Zero proxy/relay coupling.

use super::{
    forge_http_request, lookup_forge_token, validate_https_api_base, ForgeCapabilities, ForgeIssue,
    ForgeKind, ForgeNoteReceipt, ForgePipelineRun, ForgePrAction, ForgeProvider, ForgePullRequest,
    ForgeRepoRef,
};
use crate::github::{PrMergeMethod, PrReviewVerdict, PullRequestDetail, PR_BODY_DISPLAY_BYTES};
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
        let encoded = Self::encode_project_path(&repo.full_path);
        let raw = format!("https://{}/api/v4/projects/{encoded}/{suffix}", repo.host);
        validate_https_api_base(&raw)
    }

    fn auth_token(host: &str) -> Option<zeroize::Zeroizing<String>> {
        lookup_forge_token(GITLAB_KEYCHAIN_SERVICE, host, GITLAB_TOKEN_ENVS)
    }

    fn require_auth_token(host: &str, action_desc: &str) -> Result<zeroize::Zeroizing<String>, CommandError> {
        Self::auth_token(host).ok_or_else(|| {
            CommandError::from(format!(
                "{action_desc} on {host} requires a GitLab token in Keychain or GITLAB_TOKEN"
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
        let token = Self::require_auth_token(&repo.host, action_desc)?;
        let url = Self::project_endpoint(repo, suffix)?;
        let headers = [("PRIVATE-TOKEN", token.as_str(), true)];
        let resp = forge_http_request(method, url, &headers, payload)?;
        check_gitlab_http_status(resp.status, &resp.body, &repo.host, action_desc)?;
        Ok(resp.body)
    }

    fn get_json(&self, repo: &ForgeRepoRef, suffix: &str) -> Result<Vec<u8>, CommandError> {
        let url = Self::project_endpoint(repo, suffix)?;
        let token = Self::auth_token(&repo.host);
        let mut headers = Vec::new();
        if let Some(ref tok) = token {
            headers.push(("PRIVATE-TOKEN", tok.as_str(), true));
        }
        let resp = forge_http_request(Method::GET, url, &headers, None)?;
        check_gitlab_http_status(resp.status, &resp.body, &repo.host, &repo.full_path)?;
        Ok(resp.body)
    }
}

impl ForgeProvider for GitLabProvider {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitLab
    }

    fn capabilities(&self) -> ForgeCapabilities {
        ForgeKind::GitLab.capabilities()
    }

    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<Vec<ForgePullRequest>, CommandError> {
        let body = self.get_json(repo, "merge_requests?state=opened&per_page=30")?;
        parse_gitlab_mrs(&body)
    }

    fn get_pull_request_detail(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDetail, CommandError> {
        if number == 0 {
            return Err(CommandError::from("Invalid merge request number"));
        }
        let body = self.get_json(repo, &format!("merge_requests/{number}"))?;
        parse_gitlab_mr_detail(&body)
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
                labels,
                ..
            } => {
                let head = head_branch.ok_or_else(|| {
                    CommandError::from("A merge request is opened from a branch; HEAD is detached")
                })?;
                let payload = build_gitlab_create_payload(title, body, head, base, *draft, labels)?;
                let resp = self.request_json(
                    Method::POST,
                    repo,
                    "merge_requests",
                    Some(&payload),
                    "Creating a GitLab merge request",
                )?;
                let detail = parse_gitlab_mr_detail(&resp)?;
                Ok(if !detail.url.is_empty() {
                    detail.url
                } else {
                    format!("Opened merge request !{}", detail.number)
                })
            }
            ForgePrAction::Ready { number } => {
                let current = self.get_pull_request_detail(repo, *number)?;
                let ready_title = strip_gitlab_draft_prefix(&current.title);
                let payload = build_gitlab_ready_payload(&ready_title)?;
                self.request_json(
                    Method::PUT,
                    repo,
                    &format!("merge_requests/{number}"),
                    Some(&payload),
                    "Marking a GitLab merge request ready",
                )?;
                Ok(format!("Marked merge request !{number} ready for review"))
            }
            ForgePrAction::Edit {
                number,
                title,
                body,
                base,
                add_labels,
                remove_labels,
                ..
            } => {
                let payload = build_gitlab_edit_payload(
                    title.as_deref(),
                    body.as_deref(),
                    base.as_deref(),
                    add_labels,
                    remove_labels,
                )?;
                self.request_json(
                    Method::PUT,
                    repo,
                    &format!("merge_requests/{number}"),
                    Some(&payload),
                    "Updating a GitLab merge request",
                )?;
                Ok(format!("Updated merge request !{number}"))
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
                        &format!("merge_requests/{number}/approve"),
                        None,
                        "Approving a GitLab merge request",
                    )?;
                    if !body.trim().is_empty() {
                        let _ = self.post_note(repo, *number, body)?;
                    }
                    Ok(format!("Approved merge request !{number}"))
                }
                PrReviewVerdict::Comment => {
                    let receipt = self.post_note(repo, *number, body)?;
                    Ok(format!(
                        "Commented on merge request !{number} (note #{})",
                        receipt.id
                    ))
                }
                PrReviewVerdict::RequestChanges => Err(CommandError::from(
                    "GitLab REST API does not support request-changes reviews; post a comment instead",
                )),
            },
            ForgePrAction::Merge {
                number,
                method,
                delete_branch,
                head_oid,
            } => {
                let payload = build_gitlab_merge_payload(*method, *delete_branch, head_oid)?;
                self.request_json(
                    Method::PUT,
                    repo,
                    &format!("merge_requests/{number}/merge"),
                    Some(&payload),
                    "Merging a GitLab merge request",
                )?;
                Ok(format!("Merged merge request !{number}"))
            }
            ForgePrAction::Close { number, comment } => {
                if let Some(note) = comment.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    let _ = self.post_note(repo, *number, note)?;
                }
                let payload = build_gitlab_state_event_payload("close");
                self.request_json(
                    Method::PUT,
                    repo,
                    &format!("merge_requests/{number}"),
                    Some(&payload),
                    "Closing a GitLab merge request",
                )?;
                Ok(format!("Closed merge request !{number}"))
            }
            ForgePrAction::Reopen { number } => {
                let payload = build_gitlab_state_event_payload("reopen");
                self.request_json(
                    Method::PUT,
                    repo,
                    &format!("merge_requests/{number}"),
                    Some(&payload),
                    "Reopening a GitLab merge request",
                )?;
                Ok(format!("Reopened merge request !{number}"))
            }
            ForgePrAction::UpdateBranch { number } => {
                self.request_json(
                    Method::PUT,
                    repo,
                    &format!("merge_requests/{number}/rebase"),
                    None,
                    "Rebasing a GitLab merge request",
                )?;
                Ok(format!("Requested rebase for merge request !{number}"))
            }
        }
    }

    fn list_pipelines(&self, repo: &ForgeRepoRef) -> Result<Vec<ForgePipelineRun>, CommandError> {
        let body = self.get_json(repo, "pipelines?per_page=20")?;
        parse_gitlab_pipelines(&body)
    }

    fn list_issues(&self, repo: &ForgeRepoRef) -> Result<Vec<ForgeIssue>, CommandError> {
        let body = self.get_json(repo, "issues?state=opened&per_page=30")?;
        parse_gitlab_issues(&body)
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
    description: Option<String>,
    #[serde(default)]
    sha: String,
    #[serde(default)]
    has_conflicts: bool,
    #[serde(default)]
    merge_status: String,
    #[serde(default)]
    changes_count: Option<String>,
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
struct GitLabNoteRaw {
    id: u64,
    #[serde(default)]
    body: String,
}

pub fn parse_gitlab_mrs(bytes: &[u8]) -> Result<Vec<ForgePullRequest>, CommandError> {
    let raw: Vec<GitLabMrRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR JSON: {e}")))?;
    Ok(raw
        .into_iter()
        .map(|mr| ForgePullRequest {
            number: mr.iid,
            title: mr.title,
            state: normalize_gitlab_mr_state(&mr.state),
            head_ref: mr.source_branch,
            base_ref: mr.target_branch,
            url: mr.web_url,
            is_draft: mr.draft || mr.work_in_progress,
            ci_status: mr.detailed_merge_status,
            created_at: mr.created_at,
            updated_at: mr.updated_at,
            author: mr.author.map(|u| u.username).unwrap_or_default(),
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

pub fn parse_gitlab_mr_detail(bytes: &[u8]) -> Result<PullRequestDetail, CommandError> {
    let mr: GitLabMrRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR detail JSON: {e}")))?;
    let raw_body = mr.description.unwrap_or_default();
    let body_truncated = raw_body.len() > PR_BODY_DISPLAY_BYTES;
    let body = if body_truncated {
        let mut cut = PR_BODY_DISPLAY_BYTES;
        while cut > 0 && !raw_body.is_char_boundary(cut) {
            cut -= 1;
        }
        raw_body[..cut].to_string()
    } else {
        raw_body
    };
    let changed_files = mr
        .changes_count
        .as_deref()
        .and_then(|s| s.trim_end_matches('+').parse::<u64>().ok())
        .unwrap_or(0);
    let mergeable = if mr.has_conflicts {
        "CONFLICTING".to_string()
    } else if mr.merge_status.eq_ignore_ascii_case("can_be_merged") {
        "MERGEABLE".to_string()
    } else {
        "UNKNOWN".to_string()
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
        mergeable,
        merge_state: mr.detailed_merge_status.clone(),
        review_decision: String::new(),
        ci_status: mr.detailed_merge_status,
    })
}

pub fn check_gitlab_http_status(
    status: u16,
    body: &[u8],
    host: &str,
    context: &str,
) -> Result<(), CommandError> {
    if (200..300).contains(&status) {
        return Ok(());
    }
    if status == 401 || status == 403 {
        return Err(CommandError::from(format!(
            "GitLab authentication required for {host} (HTTP {status}). Store a token in Keychain or set GITLAB_TOKEN."
        )));
    }
    let detail = extract_gitlab_error_message(body);
    let suffix = detail
        .map(|msg| format!(": {msg}"))
        .unwrap_or_default();
    Err(CommandError::from(format!(
        "GitLab API returned HTTP {status} for {context}{suffix}"
    )))
}

fn extract_gitlab_error_message(body: &[u8]) -> Option<String> {
    let val: serde_json::Value = serde_json::from_slice(body).ok()?;
    if let Some(msg) = val.get("message") {
        if let Some(s) = msg.as_str() {
            return Some(s.to_string());
        }
        if let Some(arr) = msg.as_array() {
            let joined: Vec<&str> = arr.iter().filter_map(|v| v.as_str()).collect();
            if !joined.is_empty() {
                return Some(joined.join("; "));
            }
        }
    }
    val.get("error").and_then(|v| v.as_str()).map(String::from)
}

pub fn strip_gitlab_draft_prefix(title: &str) -> String {
    let mut current = title.trim();
    loop {
        let lower = current.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("draft:") {
            let offset = current.len() - rest.len();
            current = current[offset..].trim_start();
        } else if let Some(rest) = lower.strip_prefix("[draft]") {
            let offset = current.len() - rest.len();
            current = current[offset..].trim_start();
        } else if let Some(rest) = lower.strip_prefix("wip:") {
            let offset = current.len() - rest.len();
            current = current[offset..].trim_start();
        } else if let Some(rest) = lower.strip_prefix("[wip]") {
            let offset = current.len() - rest.len();
            current = current[offset..].trim_start();
        } else {
            break;
        }
    }
    current.to_string()
}

pub fn build_gitlab_create_payload(
    title: &str,
    body: &str,
    source_branch: &str,
    target_branch: &str,
    draft: bool,
    labels: &[String],
) -> Result<serde_json::Value, CommandError> {
    let trimmed_title = title.trim();
    if trimmed_title.is_empty() {
        return Err(CommandError::from("Merge Request title cannot be empty"));
    }
    let final_title = if draft && !trimmed_title.to_ascii_lowercase().starts_with("draft:") {
        format!("Draft: {trimmed_title}")
    } else {
        trimmed_title.to_string()
    };
    let mut obj = serde_json::Map::new();
    obj.insert("source_branch".into(), serde_json::json!(source_branch));
    obj.insert("target_branch".into(), serde_json::json!(target_branch));
    obj.insert("title".into(), serde_json::json!(final_title));
    if !body.is_empty() {
        obj.insert("description".into(), serde_json::json!(body));
    }
    let clean_labels: Vec<&str> = labels
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if !clean_labels.is_empty() {
        obj.insert("labels".into(), serde_json::json!(clean_labels.join(",")));
    }
    Ok(serde_json::Value::Object(obj))
}

pub fn build_gitlab_ready_payload(ready_title: &str) -> Result<serde_json::Value, CommandError> {
    let trimmed = ready_title.trim();
    if trimmed.is_empty() {
        return Err(CommandError::from(
            "Merge Request title cannot be empty after removing Draft prefix",
        ));
    }
    Ok(serde_json::json!({ "title": trimmed }))
}

pub fn build_gitlab_edit_payload(
    title: Option<&str>,
    body: Option<&str>,
    target_branch: Option<&str>,
    add_labels: &[String],
    remove_labels: &[String],
) -> Result<serde_json::Value, CommandError> {
    let mut obj = serde_json::Map::new();
    if let Some(t) = title {
        let trimmed = t.trim();
        if trimmed.is_empty() {
            return Err(CommandError::from("Merge Request title cannot be empty"));
        }
        obj.insert("title".into(), serde_json::json!(trimmed));
    }
    if let Some(desc) = body {
        obj.insert("description".into(), serde_json::json!(desc));
    }
    if let Some(base) = target_branch {
        let trimmed = base.trim();
        if trimmed.is_empty() {
            return Err(CommandError::from("Target branch cannot be empty"));
        }
        obj.insert("target_branch".into(), serde_json::json!(trimmed));
    }
    let add: Vec<&str> = add_labels
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if !add.is_empty() {
        obj.insert("add_labels".into(), serde_json::json!(add.join(",")));
    }
    let remove: Vec<&str> = remove_labels
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if !remove.is_empty() {
        obj.insert("remove_labels".into(), serde_json::json!(remove.join(",")));
    }
    if obj.is_empty() {
        return Err(CommandError::from("Edit requires at least one change"));
    }
    Ok(serde_json::Value::Object(obj))
}

pub fn build_gitlab_merge_payload(
    method: PrMergeMethod,
    delete_branch: bool,
    head_oid: &str,
) -> Result<serde_json::Value, CommandError> {
    if matches!(method, PrMergeMethod::Rebase) {
        return Err(CommandError::from(
            "GitLab REST merge endpoint supports merge commit or squash; use rebase via Update branch",
        ));
    }
    let mut obj = serde_json::Map::new();
    obj.insert(
        "squash".into(),
        serde_json::json!(matches!(method, PrMergeMethod::Squash)),
    );
    obj.insert(
        "should_remove_source_branch".into(),
        serde_json::json!(delete_branch),
    );
    let sha = head_oid.trim();
    if !sha.is_empty() {
        obj.insert("sha".into(), serde_json::json!(sha));
    }
    Ok(serde_json::Value::Object(obj))
}

pub fn build_gitlab_state_event_payload(state_event: &str) -> serde_json::Value {
    serde_json::json!({ "state_event": state_event })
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
            ..repo
        };
        assert!(GitLabProvider::project_endpoint(&ssrf_repo, "merge_requests").is_err());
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
    fn reports_gitlab_capability_flags() {
        let caps = GitLabProvider::new().capabilities();
        assert!(caps.supports_draft);
        assert!(caps.supports_ready);
        assert!(caps.supports_edit);
        assert!(caps.supports_retarget);
        assert!(caps.supports_review_approve);
        assert!(!caps.supports_review_request_changes);
        assert!(caps.supports_review_comment);
        assert!(caps.supports_merge);
        assert!(caps.supports_merge_squash);
        assert!(!caps.supports_merge_rebase);
        assert!(caps.supports_close);
        assert!(caps.supports_reopen);
        assert!(caps.supports_update_branch);
    }

    #[test]
    fn serializes_gitlab_lifecycle_payloads() {
        let create = build_gitlab_create_payload(
            "Sync stacked target branches",
            "Body text",
            "feat/forge-mutations",
            "feat/base-refactor",
            true,
            &["backend".into(), "forge".into()],
        )
        .unwrap();
        assert_eq!(create["source_branch"], "feat/forge-mutations");
        assert_eq!(create["target_branch"], "feat/base-refactor");
        assert_eq!(create["title"], "Draft: Sync stacked target branches");
        assert_eq!(create["description"], "Body text");
        assert_eq!(create["labels"], "backend,forge");

        assert_eq!(
            strip_gitlab_draft_prefix("Draft: WIP: Sync stacked target branches"),
            "Sync stacked target branches"
        );
        let ready = build_gitlab_ready_payload("Sync stacked target branches").unwrap();
        assert_eq!(ready["title"], "Sync stacked target branches");

        let edit = build_gitlab_edit_payload(
            Some("Updated title"),
            Some("Updated body"),
            Some("main"),
            &["ready".into()],
            &["wip".into()],
        )
        .unwrap();
        assert_eq!(edit["title"], "Updated title");
        assert_eq!(edit["description"], "Updated body");
        assert_eq!(edit["target_branch"], "main");
        assert_eq!(edit["add_labels"], "ready");
        assert_eq!(edit["remove_labels"], "wip");
        assert!(build_gitlab_edit_payload(None, None, None, &[], &[]).is_err());

        let merge = build_gitlab_merge_payload(PrMergeMethod::Squash, true, "abc123").unwrap();
        assert_eq!(merge["squash"], true);
        assert_eq!(merge["should_remove_source_branch"], true);
        assert_eq!(merge["sha"], "abc123");
        assert!(build_gitlab_merge_payload(PrMergeMethod::Rebase, false, "").is_err());

        assert_eq!(build_gitlab_state_event_payload("close")["state_event"], "close");
        assert_eq!(build_gitlab_state_event_payload("reopen")["state_event"], "reopen");
    }

    #[test]
    fn handles_gitlab_http_errors_and_mr_detail() {
        assert!(check_gitlab_http_status(200, b"{}", "gitlab.com", "merge").is_ok());
        let auth_err = check_gitlab_http_status(401, b"{}", "gitlab.com", "merge").unwrap_err();
        assert!(auth_err.message().contains("authentication required"));

        let api_err = check_gitlab_http_status(
            422,
            br#"{"message":["Another open merge request already exists"]}"#,
            "gitlab.com",
            "create",
        )
        .unwrap_err();
        assert!(api_err.message().contains("422"));
        assert!(api_err
            .message()
            .contains("Another open merge request already exists"));

        let detail = parse_gitlab_mr_detail(
            br#"{
                "iid": 184,
                "title": "Draft: Sync stacked target branches",
                "state": "opened",
                "source_branch": "feat/forge-mutations",
                "target_branch": "feat/base-refactor",
                "web_url": "https://gitlab.com/org/platform/api/-/merge_requests/184",
                "draft": true,
                "description": "Unify mutations",
                "sha": "0123456789abcdef0123456789abcdef01234567",
                "has_conflicts": false,
                "merge_status": "can_be_merged",
                "detailed_merge_status": "draft_status",
                "changes_count": "4",
                "author": {"username": "ada"}
            }"#,
        )
        .unwrap();
        assert_eq!(detail.number, 184);
        assert!(detail.is_draft);
        assert_eq!(detail.mergeable, "MERGEABLE");
        assert_eq!(detail.changed_files, 4);
        assert_eq!(detail.head_oid, "0123456789abcdef0123456789abcdef01234567");
    }
}
