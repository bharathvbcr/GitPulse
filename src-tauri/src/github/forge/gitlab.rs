//! GitLab REST v4 provider (Merge Requests, Pipelines, Issues, Note posting).
//!
//! Uses SSRF-validated HTTPS endpoints and OS Keychain (`com.gitpulse.desktop.forge.gitlab`)
//! with `GITLAB_TOKEN` / `GL_TOKEN` environment fallback. Zero proxy/relay coupling.

use super::{
    forge_http_request, lookup_forge_token, validate_https_api_base, ForgeIssue, ForgeKind,
    ForgeNoteReceipt, ForgePipelineRun, ForgeProvider, ForgePullRequest, ForgeRepoRef,
};
use crate::github::{
    parse_pr_diff, sanitize_gh_body, sanitize_gh_title, PrMergeMethod, PullRequestDetail,
    PullRequestDiff, PR_BODY_DISPLAY_BYTES,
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
        let encoded = Self::encode_project_path(&repo.full_path);
        let raw = format!("https://{}/api/v4/projects/{encoded}/{suffix}", repo.host);
        validate_https_api_base(&raw)
    }

    fn auth_token(host: &str) -> Option<zeroize::Zeroizing<String>> {
        lookup_forge_token(GITLAB_KEYCHAIN_SERVICE, host, GITLAB_TOKEN_ENVS)
    }

    fn require_token(host: &str, action: &str) -> Result<zeroize::Zeroizing<String>, CommandError> {
        Self::auth_token(host).ok_or_else(|| {
            CommandError::from(format!(
                "{action} on {host} requires a GitLab token in Keychain or GITLAB_TOKEN."
            ))
        })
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
                "GitLab authentication required for {} (HTTP {}). Store a token with api scope in Keychain or set GITLAB_TOKEN.",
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
        let resp_body = self.mutate_json(
            Method::POST,
            repo,
            &format!("merge_requests/{mr_iid}/notes"),
            "Posting a GitLab note",
            Some(&payload),
        )?;
        parse_gitlab_note(&resp_body)
    }

    fn get_pull_request_detail(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDetail, CommandError> {
        if number == 0 {
            return Err(CommandError::from("Invalid merge request number"));
        }
        let mr_body = self.get_json(repo, &format!("merge_requests/{number}"))?;
        // Best-effort approvals fetch: some GitLab tiers or unauthenticated projects
        // return 403/404 for `/approvals`, in which case we fall back to MR fields alone.
        let approvals_body = self
            .get_json(repo, &format!("merge_requests/{number}/approvals"))
            .ok();
        parse_gitlab_mr_detail(&mr_body, approvals_body.as_deref())
    }

    fn get_pull_request_diff(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDiff, CommandError> {
        if number == 0 {
            return Err(CommandError::from("Invalid merge request number"));
        }
        let body = self.get_json(repo, &format!("merge_requests/{number}/diffs?per_page=100"))?;
        parse_gitlab_mr_diffs(number, &body)
    }

    fn create_pull_request(
        &self,
        repo: &ForgeRepoRef,
        head_branch: &str,
        base_branch: &str,
        title: &str,
        body: &str,
        draft: bool,
    ) -> Result<String, CommandError> {
        let clean_title = title.trim();
        if clean_title.is_empty() {
            return Err(CommandError::from("Merge request title cannot be empty"));
        }
        let final_title =
            if draft && !clean_title.starts_with("Draft:") && !clean_title.starts_with("WIP:") {
                format!("Draft: {clean_title}")
            } else {
                clean_title.to_string()
            };
        let payload = serde_json::json!({
            "source_branch": head_branch.trim(),
            "target_branch": base_branch.trim(),
            "title": final_title,
            "description": body,
        });
        let resp_body = self.mutate_json(
            Method::POST,
            repo,
            "merge_requests",
            "Creating a GitLab merge request",
            Some(&payload),
        )?;
        let created: GitLabMrCreated = serde_json::from_slice(&resp_body)
            .map_err(|e| CommandError::from(format!("Invalid GitLab MR response JSON: {e}")))?;
        if !created.web_url.is_empty() {
            Ok(created.web_url)
        } else {
            Ok(format!("Opened merge request !{}.", created.iid))
        }
    }

    fn approve_pull_request(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
        body: &str,
    ) -> Result<String, CommandError> {
        if number == 0 {
            return Err(CommandError::from("Invalid merge request number"));
        }
        let _ = self.mutate_json(
            Method::POST,
            repo,
            &format!("merge_requests/{number}/approve"),
            "Approving a GitLab merge request",
            None,
        )?;
        if !body.trim().is_empty() {
            self.post_note(repo, number, body)?;
        }
        Ok(format!("Approved merge request !{number}."))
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
            return Err(CommandError::from("Invalid merge request number"));
        }
        let mut payload = serde_json::json!({
            "squash": matches!(method, PrMergeMethod::Squash),
            "should_remove_source_branch": delete_branch,
        });
        if !head_oid.trim().is_empty() {
            payload["sha"] = serde_json::Value::String(head_oid.trim().to_string());
        }
        let _ = self.mutate_json(
            Method::PUT,
            repo,
            &format!("merge_requests/{number}/merge"),
            "Merging a GitLab merge request",
            Some(&payload),
        )?;
        Ok(format!("Merged merge request !{number}."))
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
}

#[derive(Debug, Deserialize)]
struct GitLabUser {
    #[serde(default)]
    username: String,
}

#[derive(Debug, Deserialize)]
struct GitLabHeadPipeline {
    #[serde(default)]
    status: String,
}

#[derive(Debug, Deserialize)]
struct GitLabDiffRefs {
    #[serde(default)]
    head_sha: String,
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
    head_pipeline: Option<GitLabHeadPipeline>,
    #[serde(default)]
    approved: Option<bool>,
    #[serde(default)]
    approvals_left: Option<u64>,
    #[serde(default)]
    first_review_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitLabMrDetailRaw {
    iid: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    web_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    work_in_progress: bool,
    #[serde(default)]
    author: Option<GitLabUser>,
    #[serde(default)]
    source_branch: String,
    #[serde(default)]
    target_branch: String,
    #[serde(default)]
    sha: String,
    #[serde(default)]
    diff_refs: Option<GitLabDiffRefs>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    changes_count: Option<serde_json::Value>,
    #[serde(default)]
    has_conflicts: bool,
    #[serde(default)]
    merge_status: String,
    #[serde(default)]
    detailed_merge_status: String,
    #[serde(default)]
    head_pipeline: Option<GitLabHeadPipeline>,
    #[serde(default)]
    approved: Option<bool>,
    #[serde(default)]
    approvals_left: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct GitLabApprovalsRaw {
    #[serde(default)]
    approved: Option<bool>,
    #[serde(default)]
    approvals_left: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct GitLabDiffEntryRaw {
    #[serde(default)]
    old_path: String,
    #[serde(default)]
    new_path: String,
    #[serde(default)]
    diff: String,
    #[serde(default)]
    new_file: bool,
    #[serde(default)]
    deleted_file: bool,
}

#[derive(Debug, Deserialize)]
struct GitLabMrCreated {
    iid: u64,
    #[serde(default)]
    web_url: String,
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
                title: sanitize_gh_title(&mr.title),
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

pub fn parse_gitlab_mr_detail(
    mr_bytes: &[u8],
    approvals_bytes: Option<&[u8]>,
) -> Result<PullRequestDetail, CommandError> {
    let mr: GitLabMrDetailRaw = serde_json::from_slice(mr_bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR detail JSON: {e}")))?;
    let approvals =
        approvals_bytes.and_then(|b| serde_json::from_slice::<GitLabApprovalsRaw>(b).ok());

    let approved = approvals.as_ref().and_then(|a| a.approved).or(mr.approved);
    let approvals_left = approvals
        .as_ref()
        .and_then(|a| a.approvals_left)
        .or(mr.approvals_left);

    let clean_body = sanitize_gh_body(mr.description.as_deref().unwrap_or_default());
    let body_truncated = clean_body.len() > PR_BODY_DISPLAY_BYTES;
    let body = if body_truncated {
        let mut cut = PR_BODY_DISPLAY_BYTES;
        while !clean_body.is_char_boundary(cut) {
            cut -= 1;
        }
        clean_body[..cut].to_string()
    } else {
        clean_body
    };

    let head_oid = mr
        .diff_refs
        .as_ref()
        .map(|d| d.head_sha.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(mr.sha.as_str())
        .to_string();

    let changed_files = match mr.changes_count {
        Some(serde_json::Value::Number(n)) => n.as_u64().unwrap_or(0),
        Some(serde_json::Value::String(s)) => {
            s.trim().trim_end_matches('+').parse::<u64>().unwrap_or(0)
        }
        _ => 0,
    };

    let mergeable = if mr.has_conflicts {
        "CONFLICTING".to_string()
    } else if mr.detailed_merge_status.eq_ignore_ascii_case("mergeable")
        || mr.merge_status.eq_ignore_ascii_case("can_be_merged")
    {
        "MERGEABLE".to_string()
    } else {
        "UNKNOWN".to_string()
    };

    let merge_state = if !mr.detailed_merge_status.is_empty() {
        mr.detailed_merge_status.to_ascii_uppercase()
    } else if !mr.merge_status.is_empty() {
        mr.merge_status.to_ascii_uppercase()
    } else {
        "UNKNOWN".to_string()
    };

    let ci_status = normalize_gitlab_ci_status(
        mr.head_pipeline.as_ref().map(|p| p.status.as_str()),
        &mr.detailed_merge_status,
    );
    let review_decision =
        normalize_gitlab_review_decision(approved, approvals_left, &mr.detailed_merge_status);

    Ok(PullRequestDetail {
        number: mr.iid,
        title: sanitize_gh_title(&mr.title),
        state: normalize_gitlab_mr_state(&mr.state),
        url: mr.web_url,
        is_draft: mr.draft || mr.work_in_progress,
        author: mr.author.map(|u| u.username).unwrap_or_default(),
        head_ref: mr.source_branch,
        base_ref: mr.target_branch,
        head_oid,
        body,
        body_truncated,
        additions: 0,
        deletions: 0,
        changed_files,
        mergeable,
        merge_state,
        review_decision,
        ci_status,
    })
}

pub fn parse_gitlab_mr_diffs(number: u64, bytes: &[u8]) -> Result<PullRequestDiff, CommandError> {
    let entries: Vec<GitLabDiffEntryRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR diffs JSON: {e}")))?;
    let mut patch = String::new();
    for entry in entries {
        let old_p = if entry.old_path.is_empty() {
            entry.new_path.as_str()
        } else {
            entry.old_path.as_str()
        };
        let new_p = if entry.new_path.is_empty() {
            entry.old_path.as_str()
        } else {
            entry.new_path.as_str()
        };
        use std::fmt::Write;
        let _ = writeln!(&mut patch, "diff --git a/{old_p} b/{new_p}");
        if entry.new_file {
            let _ = writeln!(&mut patch, "--- /dev/null");
        } else {
            let _ = writeln!(&mut patch, "--- a/{old_p}");
        }
        if entry.deleted_file {
            let _ = writeln!(&mut patch, "+++ /dev/null");
        } else {
            let _ = writeln!(&mut patch, "+++ b/{new_p}");
        }
        patch.push_str(&entry.diff);
        if !entry.diff.ends_with('\n') {
            patch.push('\n');
        }
    }
    Ok(parse_pr_diff(number, &patch))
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
            title: sanitize_gh_title(&issue.title),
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
    use crate::github::PullRequestInfo;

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
            "detailed_merge_status": "requested_changes",
            "head_pipeline": {"status": "failed"},
            "first_review_at": "2026-01-01T02:00:00Z"
        }]"#;
        let mrs = parse_gitlab_mrs(mrs_json).unwrap();
        assert_eq!(mrs.len(), 1);
        assert_eq!(mrs[0].number, 42);
        assert_eq!(mrs[0].state, "OPEN");
        assert!(mrs[0].is_draft);
        assert_eq!(mrs[0].author, "ada");
        assert_eq!(mrs[0].ci_status, "failure");
        assert_eq!(mrs[0].review_decision, "CHANGES_REQUESTED");
        assert_eq!(mrs[0].first_review_at, "2026-01-01T02:00:00Z");

        let pr_info = PullRequestInfo::from(mrs[0].clone());
        assert_eq!(pr_info.ci_status, "failure");
        assert_eq!(pr_info.review_decision, "CHANGES_REQUESTED");
        assert_eq!(pr_info.first_review_at, "2026-01-01T02:00:00Z");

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
    fn parses_gitlab_mr_detail_and_unified_diffs() {
        let mr_json = br#"{
            "iid": 18,
            "title": "Add GitLab parity",
            "state": "opened",
            "web_url": "https://gitlab.com/acme/app/-/merge_requests/18",
            "draft": false,
            "author": {"username": "linus"},
            "source_branch": "feat/gitlab",
            "target_branch": "main",
            "sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "diff_refs": {"head_sha": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"},
            "description": "Implements native GitLab MR support.",
            "changes_count": "3",
            "has_conflicts": false,
            "merge_status": "can_be_merged",
            "detailed_merge_status": "mergeable",
            "head_pipeline": {"status": "success"}
        }"#;
        let approvals_json = br#"{"approved": true, "approvals_left": 0}"#;
        let detail = parse_gitlab_mr_detail(mr_json, Some(approvals_json)).unwrap();
        assert_eq!(detail.number, 18);
        assert_eq!(detail.head_oid, "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
        assert_eq!(detail.changed_files, 3);
        assert_eq!(detail.mergeable, "MERGEABLE");
        assert_eq!(detail.ci_status, "success");
        assert_eq!(detail.review_decision, "APPROVED");

        let diffs_json = br#"[{
            "old_path": "src/main.rs",
            "new_path": "src/main.rs",
            "diff": "@@ -1,2 +1,3 @@\n fn main() {}\n+// hello\n",
            "new_file": false,
            "deleted_file": false
        }]"#;
        let diff = parse_gitlab_mr_diffs(18, diffs_json).unwrap();
        assert_eq!(diff.number, 18);
        assert!(!diff.truncated);
        assert!(diff
            .patch
            .contains("diff --git a/src/main.rs b/src/main.rs"));
        assert!(diff.patch.contains("+// hello"));
    }
}
