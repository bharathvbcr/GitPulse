//! GitLab REST v4 provider (Merge Requests, Pipelines, Issues, Note posting).
//!
//! Uses SSRF-validated HTTPS endpoints and OS Keychain (`com.gitpulse.desktop.forge.gitlab`)
//! with `GITLAB_TOKEN` / `GL_TOKEN` environment fallback. Zero proxy/relay coupling.

use super::{
    forge_http_request, lookup_forge_token, truncate_pr_body, validate_https_api_base, ForgeIssue,
    ForgeKind, ForgeNoteReceipt, ForgePipelineRun, ForgeProvider, ForgePullRequest, ForgeRepoRef,
};
use crate::github::{
    parse_pr_diff, PrMergeMethod, PrReviewVerdict, PullRequestDetail, PullRequestDiff,
};
use crate::ipc_error::CommandError;
use http::Method;
use serde::Deserialize;
use serde_json::Value;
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

    fn get_json(&self, repo: &ForgeRepoRef, suffix: &str) -> Result<Vec<u8>, CommandError> {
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
        Ok(resp.body)
    }
    fn require_auth_token(
        &self,
        repo: &ForgeRepoRef,
        action: &str,
    ) -> Result<zeroize::Zeroizing<String>, CommandError> {
        Self::auth_token(&repo.host).ok_or_else(|| {
            CommandError::from(format!(
                "{action} on {} requires a token in Keychain or GITLAB_TOKEN",
                repo.host
            ))
        })
    }

    fn send_json(
        &self,
        method: Method,
        repo: &ForgeRepoRef,
        suffix: &str,
        payload: Option<&Value>,
        action: &str,
    ) -> Result<Vec<u8>, CommandError> {
        let token = self.require_auth_token(repo, action)?;
        let url = Self::project_endpoint(repo, suffix)?;
        let headers = [("PRIVATE-TOKEN", token.as_str(), true)];
        let resp = forge_http_request(method, url, &headers, payload)?;
        if resp.status == 401 || resp.status == 403 {
            return Err(CommandError::from(format!(
                "GitLab authentication required for {} (HTTP {}). Store a token in Keychain or set GITLAB_TOKEN.",
                repo.host, resp.status
            )));
        }
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "{action} failed on GitLab with HTTP {}",
                resp.status
            )));
        }
        Ok(resp.body)
    }
}

impl ForgeProvider for GitLabProvider {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitLab
    }

    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<Vec<ForgePullRequest>, CommandError> {
        let body = self.get_json(repo, "merge_requests?state=opened&per_page=30")?;
        parse_gitlab_mrs(&body)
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
        let payload = serde_json::json!({ "body": trimmed });
        let bytes = self.send_json(
            Method::POST,
            repo,
            &format!("merge_requests/{mr_iid}/notes"),
            Some(&payload),
            "Posting a GitLab note",
        )?;
        parse_gitlab_note(&bytes)
    }

    fn view_pull_request(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDetail, CommandError> {
        if number == 0 {
            return Err(CommandError::from("Invalid GitLab merge request number"));
        }
        let mr_bytes = self.get_json(repo, &format!("merge_requests/{number}"))?;
        let diffs_bytes = self
            .get_json(repo, &format!("merge_requests/{number}/diffs?per_page=100"))
            .ok();
        parse_gitlab_mr_detail(&mr_bytes, diffs_bytes.as_deref())
    }

    fn fetch_pull_request_diff(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDiff, CommandError> {
        if number == 0 {
            return Err(CommandError::from("Invalid GitLab merge request number"));
        }
        let body = self.get_json(repo, &format!("merge_requests/{number}/diffs?per_page=100"))?;
        parse_gitlab_mr_diff(number, &body)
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
        let payload = build_gitlab_create_mr_payload(title, body, head_branch, base_branch, draft)?;
        let bytes = self.send_json(
            Method::POST,
            repo,
            "merge_requests",
            Some(&payload),
            "Creating a GitLab merge request",
        )?;
        parse_gitlab_created_mr(&bytes)
    }

    fn review_pull_request(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
        verdict: PrReviewVerdict,
        body: &str,
    ) -> Result<String, CommandError> {
        if number == 0 {
            return Err(CommandError::from("Invalid GitLab merge request number"));
        }
        match verdict {
            PrReviewVerdict::Approve => {
                self.send_json(
                    Method::POST,
                    repo,
                    &format!("merge_requests/{number}/approve"),
                    None,
                    "Approving a GitLab merge request",
                )?;
                if !body.trim().is_empty() {
                    let _ = self.post_note(repo, number, body)?;
                }
                Ok(format!("Approved GitLab merge request !{number}."))
            }
            PrReviewVerdict::Comment => {
                let receipt = self.post_note(repo, number, body)?;
                Ok(format!("Posted note #{} on !{number}.", receipt.id))
            }
            PrReviewVerdict::RequestChanges => Err(CommandError::from(
                "GitLab REST v4 does not support a separate Request Changes verdict; post a review comment instead.",
            )),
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
            return Err(CommandError::from("Invalid GitLab merge request number"));
        }
        let payload = build_gitlab_merge_mr_payload(method, delete_branch, head_oid)?;
        let bytes = self.send_json(
            Method::PUT,
            repo,
            &format!("merge_requests/{number}/merge"),
            Some(&payload),
            "Merging a GitLab merge request",
        )?;
        let mr: GitLabMrRaw = serde_json::from_slice(&bytes)
            .map_err(|e| CommandError::from(format!("Invalid GitLab merge response JSON: {e}")))?;
        Ok(if !mr.web_url.is_empty() {
            format!("Merged !{} ({})", mr.iid, mr.web_url)
        } else {
            format!("Merged GitLab merge request !{number}.")
        })
    }

    fn create_issue(
        &self,
        repo: &ForgeRepoRef,
        title: &str,
        body: &str,
        labels: &[String],
    ) -> Result<String, CommandError> {
        let payload = build_gitlab_create_issue_payload(title, body, labels)?;
        let bytes = self.send_json(
            Method::POST,
            repo,
            "issues",
            Some(&payload),
            "Creating a GitLab issue",
        )?;
        let issue: GitLabIssueRaw = serde_json::from_slice(&bytes)
            .map_err(|e| CommandError::from(format!("Invalid GitLab issue response JSON: {e}")))?;
        Ok(if !issue.web_url.is_empty() {
            issue.web_url
        } else {
            format!("Created GitLab issue #{}", issue.iid)
        })
    }

    fn trigger_pipeline(
        &self,
        repo: &ForgeRepoRef,
        git_ref: &str,
        _workflow: Option<&str>,
    ) -> Result<String, CommandError> {
        let payload = build_gitlab_trigger_pipeline_payload(git_ref)?;
        let bytes = self.send_json(
            Method::POST,
            repo,
            "pipeline",
            Some(&payload),
            "Triggering a GitLab pipeline",
        )?;
        let pipe: GitLabPipelineRaw = serde_json::from_slice(&bytes).map_err(|e| {
            CommandError::from(format!("Invalid GitLab pipeline response JSON: {e}"))
        })?;
        Ok(if !pipe.web_url.is_empty() {
            format!("Triggered Pipeline #{} ({})", pipe.id, pipe.web_url)
        } else {
            format!("Triggered GitLab Pipeline #{}.", pipe.id)
        })
    }

    fn rerun_pipeline(&self, repo: &ForgeRepoRef, run_id: u64) -> Result<String, CommandError> {
        if run_id == 0 {
            return Err(CommandError::from("Invalid GitLab pipeline ID"));
        }
        let bytes = self.send_json(
            Method::POST,
            repo,
            &format!("pipelines/{run_id}/retry"),
            None,
            "Retrying a GitLab pipeline",
        )?;
        let pipe: GitLabPipelineRaw = serde_json::from_slice(&bytes)
            .map_err(|e| CommandError::from(format!("Invalid GitLab pipeline retry JSON: {e}")))?;
        Ok(format!("Retried GitLab Pipeline #{}.", pipe.id))
    }

    fn cancel_pipeline(&self, repo: &ForgeRepoRef, run_id: u64) -> Result<String, CommandError> {
        if run_id == 0 {
            return Err(CommandError::from("Invalid GitLab pipeline ID"));
        }
        let bytes = self.send_json(
            Method::POST,
            repo,
            &format!("pipelines/{run_id}/cancel"),
            None,
            "Canceling a GitLab pipeline",
        )?;
        let pipe: GitLabPipelineRaw = serde_json::from_slice(&bytes)
            .map_err(|e| CommandError::from(format!("Invalid GitLab pipeline cancel JSON: {e}")))?;
        Ok(format!("Canceled GitLab Pipeline #{}.", pipe.id))
    }
}

#[derive(Debug, Deserialize)]
struct GitLabUser {
    #[serde(default)]
    username: String,
}

#[derive(Debug, Deserialize)]
struct GitLabDiffRefs {
    #[serde(default)]
    head_sha: String,
}

#[derive(Debug, Deserialize)]
struct GitLabHeadPipeline {
    #[serde(default)]
    status: String,
}

#[derive(Debug, Deserialize)]
struct GitLabMrDiffEntry {
    #[serde(default)]
    old_path: String,
    #[serde(default)]
    new_path: String,
    #[serde(default)]
    new_file: bool,
    #[serde(default)]
    deleted_file: bool,
    #[serde(default)]
    diff: String,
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
    diff_refs: Option<GitLabDiffRefs>,
    #[serde(default)]
    has_conflicts: bool,
    #[serde(default)]
    head_pipeline: Option<GitLabHeadPipeline>,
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

pub fn build_gitlab_create_mr_payload(
    title: &str,
    body: &str,
    head_branch: &str,
    base_branch: &str,
    draft: bool,
) -> Result<Value, CommandError> {
    let clean_title = title.trim();
    if clean_title.is_empty() {
        return Err(CommandError::from("Merge request title cannot be empty"));
    }
    let clean_head = head_branch.trim();
    let clean_base = base_branch.trim();
    if clean_head.is_empty() || clean_base.is_empty() {
        return Err(CommandError::from(
            "Source and target branches must not be empty",
        ));
    }
    let formatted_title = if draft && !clean_title.to_ascii_lowercase().starts_with("draft:") {
        format!("Draft: {clean_title}")
    } else {
        clean_title.to_string()
    };
    Ok(serde_json::json!({
        "source_branch": clean_head,
        "target_branch": clean_base,
        "title": formatted_title,
        "description": body,
    }))
}

pub fn build_gitlab_merge_mr_payload(
    method: PrMergeMethod,
    delete_branch: bool,
    head_oid: &str,
) -> Result<Value, CommandError> {
    if method == PrMergeMethod::Rebase {
        return Err(CommandError::from(
            "GitLab REST v4 merge endpoint supports merge commit or squash; rebase is not supported here.",
        ));
    }
    let mut obj = serde_json::Map::new();
    obj.insert(
        "squash".to_string(),
        Value::Bool(method == PrMergeMethod::Squash),
    );
    obj.insert(
        "should_remove_source_branch".to_string(),
        Value::Bool(delete_branch),
    );
    let sha = head_oid.trim();
    if !sha.is_empty() {
        obj.insert("sha".to_string(), Value::String(sha.to_string()));
    }
    Ok(Value::Object(obj))
}

pub fn build_gitlab_create_issue_payload(
    title: &str,
    body: &str,
    labels: &[String],
) -> Result<Value, CommandError> {
    let clean_title = title.trim();
    if clean_title.is_empty() {
        return Err(CommandError::from("Issue title cannot be empty"));
    }
    let clean_labels: Vec<&str> = labels
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let mut obj = serde_json::Map::new();
    obj.insert("title".to_string(), Value::String(clean_title.to_string()));
    obj.insert("description".to_string(), Value::String(body.to_string()));
    if !clean_labels.is_empty() {
        obj.insert("labels".to_string(), Value::String(clean_labels.join(",")));
    }
    Ok(Value::Object(obj))
}

pub fn build_gitlab_trigger_pipeline_payload(git_ref: &str) -> Result<Value, CommandError> {
    let clean_ref = git_ref.trim();
    if clean_ref.is_empty() {
        return Err(CommandError::from("Git ref cannot be empty"));
    }
    Ok(serde_json::json!({ "ref": clean_ref }))
}

pub fn parse_gitlab_created_mr(bytes: &[u8]) -> Result<String, CommandError> {
    let mr: GitLabMrRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab created MR JSON: {e}")))?;
    Ok(if !mr.web_url.is_empty() {
        mr.web_url
    } else {
        format!("Opened GitLab merge request !{}.", mr.iid)
    })
}

pub fn parse_gitlab_mr_detail(
    mr_bytes: &[u8],
    diffs_bytes: Option<&[u8]>,
) -> Result<PullRequestDetail, CommandError> {
    let mr: GitLabMrRaw = serde_json::from_slice(mr_bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR detail JSON: {e}")))?;
    let (body, body_truncated) = truncate_pr_body(mr.description.as_deref().unwrap_or_default());
    let head_oid = mr
        .diff_refs
        .map(|d| d.head_sha)
        .filter(|s| !s.is_empty())
        .unwrap_or(mr.sha);

    let (additions, deletions, changed_files) = diffs_bytes
        .and_then(|bytes| serde_json::from_slice::<Vec<GitLabMrDiffEntry>>(bytes).ok())
        .map(|entries| count_gitlab_diff_stats(&entries))
        .unwrap_or((0, 0, 0));

    let ci_status = mr
        .head_pipeline
        .map(|p| normalize_gitlab_ci_status(&p.status))
        .unwrap_or_else(|| "unknown".to_string());

    let mergeable = if mr.has_conflicts {
        "CONFLICTING".to_string()
    } else if mr.detailed_merge_status.eq_ignore_ascii_case("mergeable") {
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
        head_oid,
        body,
        body_truncated,
        additions,
        deletions,
        changed_files,
        mergeable,
        merge_state: if mr.detailed_merge_status.is_empty() {
            "unknown".to_string()
        } else {
            mr.detailed_merge_status
        },
        review_decision: String::new(),
        ci_status,
    })
}

pub fn parse_gitlab_mr_diff(number: u64, bytes: &[u8]) -> Result<PullRequestDiff, CommandError> {
    let entries: Vec<GitLabMrDiffEntry> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR diffs JSON: {e}")))?;
    let mut patch = String::new();
    for entry in entries {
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
        if entry.new_file {
            patch.push_str("--- /dev/null\n");
        } else {
            patch.push_str(&format!("--- a/{old_p}\n"));
        }
        if entry.deleted_file {
            patch.push_str("+++ /dev/null\n");
        } else {
            patch.push_str(&format!("+++ b/{new_p}\n"));
        }
        patch.push_str(&entry.diff);
        if !entry.diff.ends_with('\n') {
            patch.push('\n');
        }
    }
    Ok(parse_pr_diff(number, &patch))
}

fn count_gitlab_diff_stats(entries: &[GitLabMrDiffEntry]) -> (u64, u64, u64) {
    let mut additions = 0u64;
    let mut deletions = 0u64;
    for entry in entries {
        for line in entry.diff.lines() {
            if line.starts_with('+') && !line.starts_with("+++") {
                additions = additions.saturating_add(1);
            } else if line.starts_with('-') && !line.starts_with("---") {
                deletions = deletions.saturating_add(1);
            }
        }
    }
    (additions, deletions, entries.len() as u64)
}

fn normalize_gitlab_ci_status(status: &str) -> String {
    match status.to_ascii_lowercase().as_str() {
        "success" => "success".to_string(),
        "failed" => "failure".to_string(),
        "canceled" | "cancelled" => "cancelled".to_string(),
        "running" | "pending" | "created" | "preparing" | "waiting_for_resource" => {
            "pending".to_string()
        }
        other if !other.is_empty() => other.to_string(),
        _ => "unknown".to_string(),
    }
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
    fn builds_gitlab_write_payloads_and_gates_capabilities() {
        let provider = GitLabProvider::new();
        let caps = provider.capabilities();
        assert!(caps.can_create_pr);
        assert!(caps.can_approve_pr);
        assert!(!caps.can_request_changes);
        assert!(caps.supports_squash_merge);
        assert!(!caps.supports_rebase_merge);
        assert!(!caps.supports_security_alerts);

        let create =
            build_gitlab_create_mr_payload("Add feature", "Details", "feat/x", "main", true)
                .unwrap();
        assert_eq!(create["title"], "Draft: Add feature");
        assert_eq!(create["source_branch"], "feat/x");
        assert_eq!(create["target_branch"], "main");

        let merge = build_gitlab_merge_mr_payload(PrMergeMethod::Squash, true, "abc1234").unwrap();
        assert_eq!(merge["squash"], true);
        assert_eq!(merge["should_remove_source_branch"], true);
        assert_eq!(merge["sha"], "abc1234");
        assert!(build_gitlab_merge_mr_payload(PrMergeMethod::Rebase, false, "abc1234").is_err());

        let issue = build_gitlab_create_issue_payload("Bug", "Repro", &["bug".into(), "p1".into()])
            .unwrap();
        assert_eq!(issue["labels"], "bug,p1");

        let pipe = build_gitlab_trigger_pipeline_payload("main").unwrap();
        assert_eq!(pipe["ref"], "main");
    }

    #[test]
    fn parses_gitlab_mr_detail_and_unified_diff() {
        let mr_json = br#"{
            "iid": 42,
            "title": "feat: unified forge",
            "state": "opened",
            "source_branch": "feat/forge",
            "target_branch": "main",
            "web_url": "https://gitlab.com/acme/app/-/merge_requests/42",
            "draft": false,
            "description": "Implements REST v4 detail",
            "diff_refs": {"head_sha": "deadbeef1234"},
            "has_conflicts": false,
            "detailed_merge_status": "mergeable",
            "head_pipeline": {"status": "success"},
            "author": {"username": "ada"}
        }"#;
        let diffs_json = br#"[{
            "old_path": "src/lib.rs",
            "new_path": "src/lib.rs",
            "new_file": false,
            "deleted_file": false,
            "diff": "@@ -1,2 +1,3 @@\n fn a() {}\n+fn b() {}\n-fn c() {}\n"
        }]"#;
        let detail = parse_gitlab_mr_detail(mr_json, Some(diffs_json)).unwrap();
        assert_eq!(detail.number, 42);
        assert_eq!(detail.head_oid, "deadbeef1234");
        assert_eq!(detail.additions, 1);
        assert_eq!(detail.deletions, 1);
        assert_eq!(detail.changed_files, 1);
        assert_eq!(detail.ci_status, "success");
        assert_eq!(detail.mergeable, "MERGEABLE");

        let diff = parse_gitlab_mr_diff(42, diffs_json).unwrap();
        assert_eq!(diff.number, 42);
        assert!(diff.patch.contains("diff --git a/src/lib.rs b/src/lib.rs"));
        assert!(diff.patch.contains("+fn b() {}"));
    }
}
