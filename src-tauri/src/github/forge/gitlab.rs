//! GitLab REST v4 provider (Merge Requests, Pipelines, Issues, Note posting).
//!
//! Uses SSRF-validated HTTPS endpoints and OS Keychain (`com.gitpulse.desktop.forge.gitlab`)
//! with `GITLAB_TOKEN` / `GL_TOKEN` environment fallback. Zero proxy/relay coupling.

use super::{
    forge_auth_guidance, forge_http_request, lookup_forge_token, validate_https_api_base,
    ForgeIssue, ForgeKind, ForgeNoteReceipt, ForgePipelineRun, ForgeProvider, ForgePullRequest,
    ForgeRepoRef,
};
use crate::github::actions::WorkflowInfo;
use crate::github::{
    parse_pr_diff, sanitize_gh_body, sanitize_gh_title, PrMergeMethod, PrReviewVerdict,
    PullRequestDetail, PullRequestDiff, PR_BODY_DISPLAY_BYTES,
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
            return Err(CommandError::from(forge_auth_guidance(
                ForgeKind::GitLab,
                &repo.host,
                Some(resp.status),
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

    fn send_authed(
        &self,
        method: Method,
        repo: &ForgeRepoRef,
        suffix: &str,
        json_body: Option<&serde_json::Value>,
        action_label: &str,
    ) -> Result<Vec<u8>, CommandError> {
        let token = Self::auth_token(&repo.host).ok_or_else(|| {
            CommandError::from(forge_auth_guidance(ForgeKind::GitLab, &repo.host, None))
        })?;
        let url = Self::project_endpoint(repo, suffix)?;
        let headers = [("PRIVATE-TOKEN", token.as_str(), true)];
        let resp = forge_http_request(method, url, &headers, json_body)?;
        if resp.status == 401 || resp.status == 403 {
            return Err(CommandError::from(forge_auth_guidance(
                ForgeKind::GitLab,
                &repo.host,
                Some(resp.status),
            )));
        }
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "GitLab {action_label} failed with HTTP {}",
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
        let resp = self.send_authed(
            Method::POST,
            repo,
            &format!("merge_requests/{mr_iid}/notes"),
            Some(&payload),
            "note post",
        )?;
        parse_gitlab_note(&resp)
    }

    fn get_pull_request(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDetail, CommandError> {
        let body = self.get_json(repo, &format!("merge_requests/{number}"))?;
        parse_gitlab_mr_detail(&body)
    }

    fn get_pull_request_diff(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDiff, CommandError> {
        let body = self.get_json(repo, &format!("merge_requests/{number}/diffs?per_page=100"))?;
        parse_gitlab_mr_diffs(number, &body)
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
        let mr_title = if draft && !title.trim().to_ascii_lowercase().starts_with("draft:") {
            format!("Draft: {}", title.trim())
        } else {
            title.trim().to_string()
        };
        let payload = serde_json::json!({
            "source_branch": head_branch,
            "target_branch": base_branch,
            "title": mr_title,
            "description": body,
        });
        let resp = self.send_authed(
            Method::POST,
            repo,
            "merge_requests",
            Some(&payload),
            "merge request creation",
        )?;
        parse_gitlab_created_mr(&resp)
    }

    fn review_pull_request(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
        verdict: PrReviewVerdict,
        body: &str,
    ) -> Result<String, CommandError> {
        match verdict {
            PrReviewVerdict::Approve => {
                let payload = serde_json::json!({});
                self.send_authed(
                    Method::POST,
                    repo,
                    &format!("merge_requests/{number}/approve"),
                    Some(&payload),
                    "merge request approval",
                )?;
                if !body.trim().is_empty() {
                    let _ = self.post_note(repo, number, body)?;
                }
                Ok(format!("Approved Merge Request !{number}."))
            }
            PrReviewVerdict::RequestChanges => {
                let text = format!("Changes requested:\n\n{}", body.trim());
                let receipt = self.post_note(repo, number, &text)?;
                Ok(receipt
                    .url
                    .unwrap_or_else(|| format!("Requested changes on Merge Request !{number}.")))
            }
            PrReviewVerdict::Comment => {
                let receipt = self.post_note(repo, number, body)?;
                Ok(receipt
                    .url
                    .unwrap_or_else(|| format!("Commented on Merge Request !{number}.")))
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
        let payload = serde_json::json!({
            "sha": head_oid,
            "squash": matches!(method, PrMergeMethod::Squash),
            "should_remove_source_branch": delete_branch,
        });
        let resp = self.send_authed(
            Method::PUT,
            repo,
            &format!("merge_requests/{number}/merge"),
            Some(&payload),
            "merge request merge",
        )?;
        let merged = parse_gitlab_created_mr(&resp).unwrap_or_else(|_| format!("!{number}"));
        Ok(format!("Merged {merged}."))
    }

    fn create_issue(
        &self,
        repo: &ForgeRepoRef,
        title: &str,
        body: &str,
        labels: &[String],
    ) -> Result<String, CommandError> {
        let cleaned_labels: Vec<&str> = labels
            .iter()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect();
        let mut payload = serde_json::json!({
            "title": title.trim(),
            "description": body,
        });
        if !cleaned_labels.is_empty() {
            payload["labels"] = serde_json::Value::String(cleaned_labels.join(","));
        }
        let resp = self.send_authed(
            Method::POST,
            repo,
            "issues",
            Some(&payload),
            "issue creation",
        )?;
        parse_gitlab_created_issue(&resp)
    }

    fn list_workflows(&self, _repo: &ForgeRepoRef) -> Result<Vec<WorkflowInfo>, CommandError> {
        Ok(vec![WorkflowInfo {
            id: 1,
            name: "GitLab CI Pipeline".to_string(),
            path: ".gitlab-ci.yml".to_string(),
            state: "active".to_string(),
        }])
    }

    fn trigger_pipeline(
        &self,
        repo: &ForgeRepoRef,
        _workflow: &str,
        git_ref: &str,
    ) -> Result<String, CommandError> {
        let payload = serde_json::json!({ "ref": git_ref });
        let resp = self.send_authed(
            Method::POST,
            repo,
            "pipeline",
            Some(&payload),
            "pipeline trigger",
        )?;
        parse_gitlab_pipeline_action(&resp, "Triggered")
    }

    fn retry_pipeline(&self, repo: &ForgeRepoRef, run_id: u64) -> Result<String, CommandError> {
        let payload = serde_json::json!({});
        let resp = self.send_authed(
            Method::POST,
            repo,
            &format!("pipelines/{run_id}/retry"),
            Some(&payload),
            "pipeline retry",
        )?;
        parse_gitlab_pipeline_action(&resp, "Retried")
    }

    fn cancel_pipeline(&self, repo: &ForgeRepoRef, run_id: u64) -> Result<String, CommandError> {
        let payload = serde_json::json!({});
        let resp = self.send_authed(
            Method::POST,
            repo,
            &format!("pipelines/{run_id}/cancel"),
            Some(&payload),
            "pipeline cancel",
        )?;
        parse_gitlab_pipeline_action(&resp, "Canceled")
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
    diff_refs: Option<GitLabDiffRefsRaw>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    changes_count: Option<String>,
    #[serde(default)]
    has_conflicts: bool,
    #[serde(default)]
    detailed_merge_status: String,
    #[serde(default)]
    merge_status: String,
    #[serde(default)]
    head_pipeline: Option<GitLabHeadPipelineRaw>,
}

#[derive(Debug, Deserialize)]
struct GitLabMrDiffEntryRaw {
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

pub fn parse_gitlab_mr_detail(bytes: &[u8]) -> Result<PullRequestDetail, CommandError> {
    let raw: GitLabMrDetailRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR detail JSON: {e}")))?;
    let clean_body = sanitize_gh_body(raw.description.as_deref().unwrap_or(""));
    let body_truncated = clean_body.len() > PR_BODY_DISPLAY_BYTES;
    let body = if body_truncated {
        let mut cut = PR_BODY_DISPLAY_BYTES;
        while cut > 0 && !clean_body.is_char_boundary(cut) {
            cut -= 1;
        }
        clean_body[..cut].to_string()
    } else {
        clean_body
    };
    let head_oid = raw
        .diff_refs
        .as_ref()
        .map(|refs| refs.head_sha.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(raw.sha.trim())
        .to_string();
    let changed_files = raw
        .changes_count
        .as_deref()
        .and_then(|s| s.trim_end_matches('+').parse::<u64>().ok())
        .unwrap_or(0);
    let mergeable = if raw.has_conflicts {
        "CONFLICTING".to_string()
    } else if raw.merge_status.eq_ignore_ascii_case("can_be_merged") {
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
        .as_ref()
        .map(|p| {
            let (status, conclusion) = map_gitlab_pipeline_status(&p.status);
            if conclusion.is_empty() {
                status.to_string()
            } else {
                conclusion.to_string()
            }
        })
        .unwrap_or_else(|| "unknown".to_string());
    Ok(PullRequestDetail {
        number: raw.iid,
        title: sanitize_gh_title(&raw.title),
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

pub fn parse_gitlab_mr_diffs(number: u64, bytes: &[u8]) -> Result<PullRequestDiff, CommandError> {
    let entries: Vec<GitLabMrDiffEntryRaw> = serde_json::from_slice(bytes)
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
        if !patch.is_empty() && !patch.ends_with('\n') {
            patch.push('\n');
        }
        patch.push_str(&format!("diff --git a/{old_p} b/{new_p}\n"));
        if entry.new_file {
            patch.push_str("--- /dev/null\n");
            patch.push_str(&format!("+++ b/{new_p}\n"));
        } else if entry.deleted_file {
            patch.push_str(&format!("--- a/{old_p}\n"));
            patch.push_str("+++ /dev/null\n");
        } else {
            patch.push_str(&format!("--- a/{old_p}\n"));
            patch.push_str(&format!("+++ b/{new_p}\n"));
        }
        patch.push_str(&entry.diff);
    }
    Ok(parse_pr_diff(number, &patch))
}

pub fn parse_gitlab_created_mr(bytes: &[u8]) -> Result<String, CommandError> {
    let raw: GitLabMrRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR response JSON: {e}")))?;
    if !raw.web_url.is_empty() {
        Ok(raw.web_url)
    } else {
        Ok(format!("!{}", raw.iid))
    }
}

pub fn parse_gitlab_created_issue(bytes: &[u8]) -> Result<String, CommandError> {
    let raw: GitLabIssueRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab issue response JSON: {e}")))?;
    if !raw.web_url.is_empty() {
        Ok(raw.web_url)
    } else {
        Ok(format!("#{}", raw.iid))
    }
}

pub fn parse_gitlab_pipeline_action(bytes: &[u8], verb: &str) -> Result<String, CommandError> {
    let raw: GitLabPipelineRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab pipeline response JSON: {e}")))?;
    if !raw.web_url.is_empty() {
        Ok(format!("{verb} pipeline #{}: {}", raw.id, raw.web_url))
    } else {
        Ok(format!("{verb} pipeline #{}", raw.id))
    }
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
    fn parses_gitlab_mr_detail_diffs_and_actions() {
        let detail = parse_gitlab_mr_detail(
            br#"{
                "iid": 18,
                "title": "Add multi-forge dispatch",
                "state": "opened",
                "web_url": "https://gitlab.com/acme/app/-/merge_requests/18",
                "draft": false,
                "author": {"username": "ada"},
                "source_branch": "feat/forge",
                "target_branch": "main",
                "sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "diff_refs": {"head_sha": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"},
                "description": "Unifies forge dispatch.",
                "changes_count": "3",
                "has_conflicts": false,
                "merge_status": "can_be_merged",
                "detailed_merge_status": "mergeable",
                "head_pipeline": {"status": "success"}
            }"#,
        )
        .unwrap();
        assert_eq!(detail.number, 18);
        assert_eq!(detail.head_oid, "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
        assert_eq!(detail.changed_files, 3);
        assert_eq!(detail.mergeable, "MERGEABLE");
        assert_eq!(detail.ci_status, "success");

        let diff = parse_gitlab_mr_diffs(
            18,
            br#"[{
                "old_path": "src/lib.rs",
                "new_path": "src/lib.rs",
                "diff": "@@ -1,1 +1,2 @@\n fn a() {}\n+fn b() {}\n",
                "new_file": false,
                "deleted_file": false
            }]"#,
        )
        .unwrap();
        assert_eq!(diff.number, 18);
        assert!(diff.patch.contains("diff --git a/src/lib.rs b/src/lib.rs"));
        assert!(diff.patch.contains("+fn b() {}"));

        let created = parse_gitlab_created_mr(
            br#"{"iid": 19, "web_url": "https://gitlab.com/acme/app/-/merge_requests/19"}"#,
        )
        .unwrap();
        assert_eq!(created, "https://gitlab.com/acme/app/-/merge_requests/19");

        let pipe = parse_gitlab_pipeline_action(
            br#"{"id": 301, "status": "pending", "ref": "main", "web_url": "https://gitlab.com/acme/app/-/pipelines/301"}"#,
            "Triggered",
        )
        .unwrap();
        assert!(pipe.contains("Triggered pipeline #301"));

        let guidance = forge_auth_guidance(ForgeKind::GitLab, "gitlab.example.com", Some(401));
        assert!(guidance.contains(GITLAB_KEYCHAIN_SERVICE));
        assert!(guidance.contains("GITLAB_TOKEN"));
        assert!(guidance.contains("401"));
    }
}
