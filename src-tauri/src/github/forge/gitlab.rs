//! GitLab REST v4 provider (Merge Requests, Pipelines, Issues, Note posting).
//!
//! Uses SSRF-validated HTTPS endpoints and OS Keychain (`com.gitpulse.desktop.forge.gitlab`)
//! with `GITLAB_TOKEN` / `GL_TOKEN` environment fallback. Zero proxy/relay coupling.

use super::{
    forge_http_request, lookup_forge_token, validate_https_api_base, ForgeIssue, ForgeKind,
    ForgeMergeReceipt, ForgeNoteReceipt, ForgePipelineRun, ForgeProvider, ForgePullRequest,
    ForgeRepoRef, ForgeReviewReceipt,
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
            return Err(CommandError::from("Invalid GitLab merge request number"));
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
            return Err(CommandError::from("Invalid GitLab merge request number"));
        }
        let body = self.get_json(repo, &format!("merge_requests/{mr_iid}/diffs?per_page=100"))?;
        parse_gitlab_mr_diffs(mr_iid, &body)
    }

    fn submit_review(
        &self,
        repo: &ForgeRepoRef,
        mr_iid: u64,
        verdict: PrReviewVerdict,
        body: &str,
    ) -> Result<ForgeReviewReceipt, CommandError> {
        if mr_iid == 0 {
            return Err(CommandError::from("Invalid GitLab merge request number"));
        }
        let trimmed = body.trim();
        let token = Self::auth_token(&repo.host).ok_or_else(|| {
            CommandError::from(format!(
                "Submitting a GitLab review on {} requires a token in Keychain or GITLAB_TOKEN",
                repo.host
            ))
        })?;
        let headers = [("PRIVATE-TOKEN", token.as_str(), true)];

        match verdict {
            PrReviewVerdict::Approve => {
                let url =
                    Self::project_endpoint(repo, &format!("merge_requests/{mr_iid}/approve"))?;
                let payload = serde_json::json!({});
                let resp = forge_http_request(Method::POST, url, &headers, Some(&payload))?;
                if !(200..300).contains(&resp.status) {
                    return Err(CommandError::from(format!(
                        "GitLab MR approval failed with HTTP {}",
                        resp.status
                    )));
                }
                if !trimmed.is_empty() {
                    let _ = self.post_note(repo, mr_iid, trimmed)?;
                }
                Ok(ForgeReviewReceipt {
                    pr_number: mr_iid,
                    verdict,
                    message: format!("Approved GitLab merge request !{mr_iid}."),
                    url: Some(format!("{}/-/merge_requests/{mr_iid}", repo.html_url())),
                })
            }
            PrReviewVerdict::Comment => {
                let receipt = self.post_note(repo, mr_iid, trimmed)?;
                Ok(ForgeReviewReceipt {
                    pr_number: mr_iid,
                    verdict,
                    message: format!("Posted comment #{} on GitLab MR !{mr_iid}.", receipt.id),
                    url: receipt.url,
                })
            }
            PrReviewVerdict::RequestChanges => {
                if trimmed.is_empty() {
                    return Err(CommandError::from(
                        "A comment is required when requesting changes on a GitLab merge request",
                    ));
                }
                let url =
                    Self::project_endpoint(repo, &format!("merge_requests/{mr_iid}/discussions"))?;
                let payload = serde_json::json!({ "body": trimmed });
                let resp = forge_http_request(Method::POST, url, &headers, Some(&payload))?;
                if !(200..300).contains(&resp.status) {
                    return Err(CommandError::from(format!(
                        "GitLab change-request discussion failed with HTTP {}",
                        resp.status
                    )));
                }
                Ok(ForgeReviewReceipt {
                    pr_number: mr_iid,
                    verdict,
                    message: format!(
                        "Opened blocking discussion requesting changes on GitLab MR !{mr_iid}."
                    ),
                    url: Some(format!("{}/-/merge_requests/{mr_iid}", repo.html_url())),
                })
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
    ) -> Result<ForgeMergeReceipt, CommandError> {
        if mr_iid == 0 {
            return Err(CommandError::from("Invalid GitLab merge request number"));
        }
        let clean_sha = head_oid.trim();
        if clean_sha.is_empty() {
            return Err(CommandError::from(
                "A head commit SHA is required for SHA-pinned GitLab merge",
            ));
        }
        let token = Self::auth_token(&repo.host).ok_or_else(|| {
            CommandError::from(format!(
                "Merging a GitLab MR on {} requires a token in Keychain or GITLAB_TOKEN",
                repo.host
            ))
        })?;
        let url = Self::project_endpoint(repo, &format!("merge_requests/{mr_iid}/merge"))?;
        let payload = serde_json::json!({
            "sha": clean_sha,
            "squash": matches!(method, PrMergeMethod::Squash),
            "should_remove_source_branch": delete_branch,
        });
        let headers = [("PRIVATE-TOKEN", token.as_str(), true)];
        let resp = forge_http_request(Method::PUT, url, &headers, Some(&payload))?;
        if resp.status == 409 {
            return Err(CommandError::from(format!(
                "GitLab refused merge of !{mr_iid} (HTTP 409): head SHA no longer matches {clean_sha} or merge checks are failing."
            )));
        }
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "GitLab MR merge failed with HTTP {}",
                resp.status
            )));
        }
        parse_gitlab_merge_response(mr_iid, &resp.body)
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
    author: Option<GitLabUser>,
    #[serde(default)]
    sha: String,
    #[serde(default)]
    diff_refs: Option<GitLabDiffRefsRaw>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    changes_count: Option<String>,
    #[serde(default)]
    merge_status: String,
    #[serde(default)]
    detailed_merge_status: String,
    #[serde(default)]
    head_pipeline: Option<GitLabHeadPipelineRaw>,
    #[serde(default)]
    approved: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct GitLabDiffEntryRaw {
    #[serde(default)]
    old_path: String,
    #[serde(default)]
    new_path: String,
    #[serde(default)]
    new_file: bool,
    #[serde(default)]
    renamed_file: bool,
    #[serde(default)]
    deleted_file: bool,
    #[serde(default)]
    diff: String,
}

#[derive(Debug, Deserialize)]
struct GitLabMergeResponseRaw {
    #[serde(default)]
    state: String,
    #[serde(default)]
    merge_commit_sha: Option<String>,
    #[serde(default)]
    squash_commit_sha: Option<String>,
    #[serde(default)]
    sha: Option<String>,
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
    let raw: GitLabMrDetailRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR detail JSON: {e}")))?;
    let head_oid = if !raw.sha.trim().is_empty() {
        raw.sha
    } else {
        raw.diff_refs.map(|r| r.head_sha).unwrap_or_default()
    };
    let full_body = raw.description.unwrap_or_default();
    let body_truncated = full_body.len() > PR_BODY_DISPLAY_BYTES;
    let body = if body_truncated {
        let mut cut = PR_BODY_DISPLAY_BYTES;
        while cut > 0 && !full_body.is_char_boundary(cut) {
            cut -= 1;
        }
        full_body[..cut].to_string()
    } else {
        full_body
    };
    let changed_files = raw
        .changes_count
        .as_deref()
        .and_then(|s| s.trim_end_matches('+').parse::<u64>().ok())
        .unwrap_or(0);
    let mergeable = match raw.merge_status.to_ascii_lowercase().as_str() {
        "can_be_merged" => "MERGEABLE".to_string(),
        "cannot_be_merged" | "cannot_be_merged_recheck" => "CONFLICTING".to_string(),
        _ => "UNKNOWN".to_string(),
    };
    let ci_status = raw
        .head_pipeline
        .map(|p| p.status)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| raw.detailed_merge_status.clone());
    let review_decision = if raw.approved == Some(true) {
        "APPROVED".to_string()
    } else if raw
        .detailed_merge_status
        .eq_ignore_ascii_case("not_approved")
    {
        "REVIEW_REQUIRED".to_string()
    } else {
        String::new()
    };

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
        merge_state: raw.detailed_merge_status,
        review_decision,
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
        if old_path.is_empty() && new_path.is_empty() {
            continue;
        }
        use std::fmt::Write;
        let _ = writeln!(&mut patch, "diff --git a/{old_path} b/{new_path}");
        if entry.new_file {
            let _ = writeln!(&mut patch, "new file mode 100644");
            let _ = writeln!(&mut patch, "--- /dev/null");
            let _ = writeln!(&mut patch, "+++ b/{new_path}");
        } else if entry.deleted_file {
            let _ = writeln!(&mut patch, "deleted file mode 100644");
            let _ = writeln!(&mut patch, "--- a/{old_path}");
            let _ = writeln!(&mut patch, "+++ /dev/null");
        } else {
            if entry.renamed_file {
                let _ = writeln!(&mut patch, "rename from {old_path}");
                let _ = writeln!(&mut patch, "rename to {new_path}");
            }
            let _ = writeln!(&mut patch, "--- a/{old_path}");
            let _ = writeln!(&mut patch, "+++ b/{new_path}");
        }
        if !entry.diff.is_empty() {
            patch.push_str(&entry.diff);
            if !entry.diff.ends_with('\n') {
                patch.push('\n');
            }
        }
    }
    Ok(parse_pr_diff(mr_iid, &patch))
}

pub fn parse_gitlab_merge_response(
    mr_iid: u64,
    bytes: &[u8],
) -> Result<ForgeMergeReceipt, CommandError> {
    let raw: GitLabMergeResponseRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab merge response JSON: {e}")))?;
    let sha = raw
        .merge_commit_sha
        .or(raw.squash_commit_sha)
        .or(raw.sha)
        .filter(|s| !s.trim().is_empty());
    let merged = raw.state.eq_ignore_ascii_case("merged") || sha.is_some();
    Ok(ForgeMergeReceipt {
        pr_number: mr_iid,
        merged,
        sha,
        message: if merged {
            format!("Merged GitLab merge request !{mr_iid}.")
        } else {
            format!(
                "GitLab merge request !{mr_iid} is in state '{}'.",
                raw.state
            )
        },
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
    fn parses_gitlab_mr_detail_diffs_and_merge_response() {
        let detail_json = br#"{
            "iid": 42,
            "title": "feat: split-pane review",
            "state": "opened",
            "source_branch": "feat/review-drawer",
            "target_branch": "main",
            "web_url": "https://gitlab.com/acme/app/-/merge_requests/42",
            "draft": false,
            "author": {"username": "ada"},
            "sha": "abcdef1234567890",
            "description": "Adds split-pane drawer.",
            "changes_count": "3",
            "merge_status": "can_be_merged",
            "detailed_merge_status": "mergeable",
            "head_pipeline": {"status": "success"},
            "approved": true
        }"#;
        let detail = parse_gitlab_mr_detail(detail_json).unwrap();
        assert_eq!(detail.number, 42);
        assert_eq!(detail.state, "OPEN");
        assert_eq!(detail.head_oid, "abcdef1234567890");
        assert_eq!(detail.changed_files, 3);
        assert_eq!(detail.mergeable, "MERGEABLE");
        assert_eq!(detail.review_decision, "APPROVED");
        assert_eq!(detail.ci_status, "success");

        let diffs_json = br#"[
            {
                "old_path": "src/lib.rs",
                "new_path": "src/lib.rs",
                "new_file": false,
                "renamed_file": false,
                "deleted_file": false,
                "diff": "@@ -1,2 +1,3 @@\n fn main() {}\n+fn review() {}\n"
            },
            {
                "old_path": "src/new.rs",
                "new_path": "src/new.rs",
                "new_file": true,
                "renamed_file": false,
                "deleted_file": false,
                "diff": "@@ -0,0 +1 @@\n+pub const OK: bool = true;\n"
            }
        ]"#;
        let diff = parse_gitlab_mr_diffs(42, diffs_json).unwrap();
        assert_eq!(diff.number, 42);
        assert!(!diff.truncated);
        assert!(diff.patch.contains("diff --git a/src/lib.rs b/src/lib.rs"));
        assert!(diff.patch.contains("new file mode 100644"));
        assert!(diff.patch.contains("+pub const OK: bool = true;"));

        let merge_json = br#"{"state": "merged", "merge_commit_sha": "deadbeef1234"}"#;
        let merged = parse_gitlab_merge_response(42, merge_json).unwrap();
        assert!(merged.merged);
        assert_eq!(merged.sha.as_deref(), Some("deadbeef1234"));
    }
}
