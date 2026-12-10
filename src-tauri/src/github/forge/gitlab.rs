//! GitLab REST v4 provider (Merge Requests, Pipelines, Issues, Note posting).
//!
//! Uses SSRF-validated HTTPS endpoints and OS Keychain (`com.gitpulse.desktop.forge.gitlab`)
//! with `GITLAB_TOKEN` / `GL_TOKEN` environment fallback. Zero proxy/relay coupling.

use super::{
    forge_http_request, lookup_forge_token, truncate_pr_body, validate_forge_head_oid,
    validate_https_api_base, ForgeCreatePrRequest, ForgeIssue, ForgeKind, ForgeNoteReceipt,
    ForgePipelineRun, ForgeProvider, ForgePullRequest, ForgeRepoRef,
};
use crate::github::{
    parse_pr_diff, PrMergeMethod, PrReviewVerdict, PullRequestDetail, PullRequestDiff,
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

    fn get_pull_request_detail(
        &self,
        repo: &ForgeRepoRef,
        mr_iid: u64,
    ) -> Result<PullRequestDetail, CommandError> {
        if mr_iid == 0 {
            return Err(CommandError::from("Invalid merge request number"));
        }
        let body = self.get_json(repo, &format!("merge_requests/{mr_iid}"))?;
        parse_gitlab_mr_detail(&body)
    }

    fn get_pull_request_diff(
        &self,
        repo: &ForgeRepoRef,
        mr_iid: u64,
    ) -> Result<PullRequestDiff, CommandError> {
        if mr_iid == 0 {
            return Err(CommandError::from("Invalid merge request number"));
        }
        let body = self.get_json(repo, &format!("merge_requests/{mr_iid}/diffs?per_page=100"))?;
        parse_gitlab_mr_diffs(mr_iid, &body)
    }

    fn create_pull_request(
        &self,
        repo: &ForgeRepoRef,
        req: &ForgeCreatePrRequest,
    ) -> Result<ForgePullRequest, CommandError> {
        let title = req.title.trim();
        if title.is_empty() {
            return Err(CommandError::from("Merge request title cannot be empty"));
        }
        let head = req.head_branch.trim();
        let base = req.base_branch.trim();
        if head.is_empty() || base.is_empty() {
            return Err(CommandError::from(
                "Source and target branches are required to open a merge request",
            ));
        }
        if head == base {
            return Err(CommandError::from(format!(
                "Source and target branch are both {head}"
            )));
        }
        let token = Self::auth_token(&repo.host).ok_or_else(|| {
            CommandError::from(format!(
                "Opening a GitLab merge request on {} requires a token in Keychain or GITLAB_TOKEN",
                repo.host
            ))
        })?;
        let final_title = if req.draft
            && !title.to_ascii_lowercase().starts_with("draft:")
            && !title.to_ascii_lowercase().starts_with("wip:")
        {
            format!("Draft: {title}")
        } else {
            title.to_string()
        };
        let url = Self::project_endpoint(repo, "merge_requests")?;
        let payload = serde_json::json!({
            "source_branch": head,
            "target_branch": base,
            "title": final_title,
            "description": req.body,
        });
        let headers = [("PRIVATE-TOKEN", token.as_str(), true)];
        let resp = forge_http_request(Method::POST, url, &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format_gitlab_api_error(
                "Creating GitLab merge request failed",
                resp.status,
                &resp.body,
            )));
        }
        parse_gitlab_mr_single(&resp.body)
    }

    fn submit_review(
        &self,
        repo: &ForgeRepoRef,
        mr_iid: u64,
        verdict: PrReviewVerdict,
        body: &str,
    ) -> Result<String, CommandError> {
        if mr_iid == 0 {
            return Err(CommandError::from("Invalid merge request number"));
        }
        let trimmed = body.trim();
        match verdict {
            PrReviewVerdict::Approve => {
                let token = Self::auth_token(&repo.host).ok_or_else(|| {
                    CommandError::from(format!(
                        "Approving a GitLab merge request on {} requires a token in Keychain or GITLAB_TOKEN",
                        repo.host
                    ))
                })?;
                let url =
                    Self::project_endpoint(repo, &format!("merge_requests/{mr_iid}/approve"))?;
                let headers = [("PRIVATE-TOKEN", token.as_str(), true)];
                let resp = forge_http_request(Method::POST, url, &headers, None)?;
                if !(200..300).contains(&resp.status) {
                    return Err(CommandError::from(format_gitlab_api_error(
                        "GitLab approval failed",
                        resp.status,
                        &resp.body,
                    )));
                }
                if !trimmed.is_empty() {
                    let _ = self.post_note(repo, mr_iid, trimmed)?;
                    return Ok(format!("Approved !{mr_iid} and posted review note."));
                }
                Ok(format!("Approved !{mr_iid}."))
            }
            PrReviewVerdict::Comment => {
                if trimmed.is_empty() {
                    return Err(CommandError::from("A review comment needs a body"));
                }
                let receipt = self.post_note(repo, mr_iid, trimmed)?;
                Ok(format!("Posted review note #{} on !{mr_iid}.", receipt.id))
            }
            PrReviewVerdict::RequestChanges => {
                if trimmed.is_empty() {
                    return Err(CommandError::from(
                        "Requesting changes requires a review comment body",
                    ));
                }
                let receipt = self.post_note(repo, mr_iid, trimmed)?;
                Ok(format!(
                    "Posted change-request note #{} on !{mr_iid}.",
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
        if mr_iid == 0 {
            return Err(CommandError::from("Invalid merge request number"));
        }
        let sha = validate_forge_head_oid(head_oid)?;
        let token = Self::auth_token(&repo.host).ok_or_else(|| {
            CommandError::from(format!(
                "Merging a GitLab merge request on {} requires a token in Keychain or GITLAB_TOKEN",
                repo.host
            ))
        })?;
        let url = Self::project_endpoint(repo, &format!("merge_requests/{mr_iid}/merge"))?;
        let payload = serde_json::json!({
            "sha": sha,
            "squash": matches!(method, PrMergeMethod::Squash),
            "should_remove_source_branch": delete_branch,
        });
        let headers = [("PRIVATE-TOKEN", token.as_str(), true)];
        let resp = forge_http_request(Method::PUT, url, &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format_gitlab_api_error(
                "GitLab merge failed",
                resp.status,
                &resp.body,
            )));
        }
        Ok(format!("Merged !{mr_iid}."))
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

#[derive(Debug, Deserialize)]
struct GitLabDiffRefsRaw {
    #[serde(default)]
    head_sha: String,
}

#[derive(Debug, Deserialize)]
struct GitLabHeadPipelineRaw {
    #[serde(default)]
    status: String,
}

#[derive(Debug, Deserialize)]
struct GitLabMrDetailRaw {
    iid: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    description: Option<String>,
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
    sha: Option<String>,
    #[serde(default)]
    diff_refs: Option<GitLabDiffRefsRaw>,
    #[serde(default)]
    changes_count: Option<serde_json::Value>,
    #[serde(default)]
    merge_status: String,
    #[serde(default)]
    detailed_merge_status: String,
    #[serde(default)]
    has_conflicts: bool,
    #[serde(default)]
    author: Option<GitLabUser>,
    #[serde(default)]
    head_pipeline: Option<GitLabHeadPipelineRaw>,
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

pub fn parse_gitlab_mr_single(bytes: &[u8]) -> Result<ForgePullRequest, CommandError> {
    let mr: GitLabMrRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR JSON: {e}")))?;
    Ok(ForgePullRequest {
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
}

pub fn parse_gitlab_mr_detail(bytes: &[u8]) -> Result<PullRequestDetail, CommandError> {
    let raw: GitLabMrDetailRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR detail JSON: {e}")))?;
    let head_oid = raw
        .sha
        .filter(|s| !s.trim().is_empty())
        .or_else(|| raw.diff_refs.map(|r| r.head_sha))
        .unwrap_or_default();
    let (body, body_truncated) = truncate_pr_body(raw.description.as_deref().unwrap_or(""));
    let changed_files = parse_gitlab_changes_count(raw.changes_count.as_ref());
    let mergeable = if raw.has_conflicts {
        "CONFLICTING".to_string()
    } else if raw.merge_status.eq_ignore_ascii_case("can_be_merged")
        || raw.detailed_merge_status.eq_ignore_ascii_case("mergeable")
    {
        "MERGEABLE".to_string()
    } else {
        "UNKNOWN".to_string()
    };
    let merge_state = if !raw.detailed_merge_status.is_empty() {
        raw.detailed_merge_status.to_ascii_uppercase()
    } else if !raw.merge_status.is_empty() {
        raw.merge_status.to_ascii_uppercase()
    } else {
        "UNKNOWN".to_string()
    };
    let ci_status = raw
        .head_pipeline
        .map(|p| {
            let (status, conclusion) = map_gitlab_pipeline_status(&p.status);
            if !conclusion.is_empty() {
                conclusion.to_string()
            } else {
                status.to_string()
            }
        })
        .unwrap_or_else(|| "unknown".to_string());

    Ok(PullRequestDetail {
        number: raw.iid,
        title: raw.title,
        state: normalize_gitlab_mr_state(&raw.state),
        url: raw.web_url,
        is_draft: raw.draft || raw.work_in_progress,
        author: raw.author.map(|u| u.username).unwrap_or_default(),
        head_ref: raw.source_branch,
        base_ref: raw.target_branch,
        head_oid,
        body,
        body_truncated,
        additions: 0,
        deletions: 0,
        changed_files,
        mergeable,
        merge_state,
        review_decision: String::new(),
        ci_status,
    })
}

pub fn parse_gitlab_mr_diffs(mr_iid: u64, bytes: &[u8]) -> Result<PullRequestDiff, CommandError> {
    let entries: Vec<GitLabDiffEntryRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR diffs JSON: {e}")))?;
    let mut patch = String::new();
    for entry in entries {
        let old_path = if entry.old_path.is_empty() {
            entry.new_path.as_str()
        } else {
            entry.old_path.as_str()
        };
        let new_path = if entry.new_path.is_empty() {
            entry.old_path.as_str()
        } else {
            entry.new_path.as_str()
        };
        patch.push_str(&format!("diff --git a/{old_path} b/{new_path}\n"));
        if entry.new_file {
            patch.push_str("--- /dev/null\n");
        } else {
            patch.push_str(&format!("--- a/{old_path}\n"));
        }
        if entry.deleted_file {
            patch.push_str("+++ /dev/null\n");
        } else {
            patch.push_str(&format!("+++ b/{new_path}\n"));
        }
        patch.push_str(&entry.diff);
        if !entry.diff.ends_with('\n') && !entry.diff.is_empty() {
            patch.push('\n');
        }
    }
    Ok(parse_pr_diff(mr_iid, &patch))
}

fn parse_gitlab_changes_count(val: Option<&serde_json::Value>) -> u64 {
    match val {
        Some(serde_json::Value::Number(n)) => n.as_u64().unwrap_or(0),
        Some(serde_json::Value::String(s)) => {
            s.trim().trim_end_matches('+').parse::<u64>().unwrap_or(0)
        }
        _ => 0,
    }
}

pub fn format_gitlab_api_error(prefix: &str, status: u16, body: &[u8]) -> String {
    if let Ok(json) = serde_json::from_slice::<serde_json::Value>(body) {
        if let Some(msg) = json.get("message").and_then(|v| {
            v.as_str().map(str::to_string).or_else(|| {
                v.as_array().map(|arr| {
                    arr.iter()
                        .filter_map(|item| item.as_str())
                        .collect::<Vec<_>>()
                        .join("; ")
                })
            })
        }) {
            if !msg.trim().is_empty() {
                return format!("{prefix} (HTTP {status}): {}", msg.trim());
            }
        }
        if let Some(err) = json.get("error").and_then(|v| v.as_str()) {
            if !err.trim().is_empty() {
                return format!("{prefix} (HTTP {status}): {}", err.trim());
            }
        }
    }
    format!("{prefix} (HTTP {status})")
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
    fn parses_gitlab_mr_detail_diffs_single_and_errors() {
        let detail_json = br#"{
            "iid": 19,
            "title": "Add unified review",
            "state": "opened",
            "description": "Full review body",
            "source_branch": "feat/review",
            "target_branch": "main",
            "web_url": "https://gitlab.com/acme/app/-/merge_requests/19",
            "draft": false,
            "sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "changes_count": "3",
            "merge_status": "can_be_merged",
            "detailed_merge_status": "mergeable",
            "has_conflicts": false,
            "author": {"username": "ada"},
            "head_pipeline": {"status": "success"}
        }"#;
        let detail = parse_gitlab_mr_detail(detail_json).unwrap();
        assert_eq!(detail.number, 19);
        assert_eq!(detail.state, "OPEN");
        assert_eq!(detail.head_oid, "a".repeat(40));
        assert_eq!(detail.body, "Full review body");
        assert!(!detail.body_truncated);
        assert_eq!(detail.changed_files, 3);
        assert_eq!(detail.mergeable, "MERGEABLE");
        assert_eq!(detail.ci_status, "success");

        let diffs_json = br#"[
            {
                "old_path": "src/lib.rs",
                "new_path": "src/lib.rs",
                "diff": "@@ -1,2 +1,3 @@\n fn main() {}\n+fn helper() {}\n",
                "new_file": false,
                "deleted_file": false
            }
        ]"#;
        let diff = parse_gitlab_mr_diffs(19, diffs_json).unwrap();
        assert_eq!(diff.number, 19);
        assert!(!diff.truncated);
        assert!(diff.patch.contains("diff --git a/src/lib.rs b/src/lib.rs"));
        assert!(diff.patch.contains("+fn helper() {}"));

        let created_json = br#"{
            "iid": 20,
            "title": "Draft: New MR",
            "state": "opened",
            "source_branch": "feat/new",
            "target_branch": "main",
            "web_url": "https://gitlab.com/acme/app/-/merge_requests/20",
            "draft": true,
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
            "author": {"username": "ada"}
        }"#;
        let created = parse_gitlab_mr_single(created_json).unwrap();
        assert_eq!(created.number, 20);
        assert!(created.is_draft);

        let err = format_gitlab_api_error(
            "GitLab merge failed",
            409,
            br#"{"message":"SHA does not match HEAD of source branch"}"#,
        );
        assert!(err.contains("409"));
        assert!(err.contains("SHA does not match"));
    }
}
