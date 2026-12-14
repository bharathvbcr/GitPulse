//! GitLab REST v4 provider (Merge Requests, Pipelines, Issues, Note posting).
//!
//! Uses SSRF-validated HTTPS endpoints and OS Keychain (`com.gitpulse.desktop.forge.gitlab`)
//! with `GITLAB_TOKEN` / `GL_TOKEN` environment fallback. Zero proxy/relay coupling.

use super::{
    forge_http_request, forge_http_request_with_accept, lookup_forge_token, paginate_body,
    tail_cap_log, validate_https_api_base, ForgeBodyPage, ForgeCheckLog, ForgeCheckRun,
    ForgeCheckSummary, ForgeConversationItem, ForgeFileStat, ForgeIssue, ForgeKind,
    ForgeNoteReceipt, ForgePipelineRun, ForgePrDetail, ForgeProvider, ForgePullRequest,
    ForgeRepoRef, FORGE_BODY_PAGE_BYTES, MAX_FORGE_LOG_BYTES,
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

    fn get_text_trace(
        &self,
        repo: &ForgeRepoRef,
        job_id: &str,
    ) -> Result<(u16, Vec<u8>), CommandError> {
        let trimmed = job_id.trim();
        if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
            return Err(CommandError::from("Invalid GitLab job id"));
        }
        let url = Self::project_endpoint(repo, &format!("jobs/{trimmed}/trace"))?;
        let token = Self::auth_token(&repo.host);
        let mut headers = Vec::new();
        if let Some(ref tok) = token {
            headers.push(("PRIVATE-TOKEN", tok.as_str(), true));
        }
        let resp = forge_http_request_with_accept(Method::GET, url, "text/plain", &headers, None)?;
        Ok((resp.status, resp.body))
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

    fn get_pr_detail(
        &self,
        repo: &ForgeRepoRef,
        mr_iid: u64,
    ) -> Result<ForgePrDetail, CommandError> {
        if mr_iid == 0 {
            return Err(CommandError::from("Invalid GitLab merge request iid"));
        }
        let mr_bytes = self.get_json(repo, &format!("merge_requests/{mr_iid}"))?;
        let mr = parse_gitlab_mr_single(&mr_bytes)?;
        let checks = self.list_pr_checks(repo, mr_iid).unwrap_or_default();
        let conversation = self
            .get_json(
                repo,
                &format!("merge_requests/{mr_iid}/notes?per_page=50&sort=asc"),
            )
            .ok()
            .and_then(|bytes| parse_gitlab_notes_list(&bytes).ok())
            .unwrap_or_default();
        let files = self
            .get_json(repo, &format!("merge_requests/{mr_iid}/diffs?per_page=100"))
            .ok()
            .and_then(|bytes| parse_gitlab_mr_diffs(&bytes).ok())
            .unwrap_or_default();
        Ok(build_gitlab_pr_detail(mr, checks, conversation, files))
    }

    fn get_pr_body_page(
        &self,
        repo: &ForgeRepoRef,
        mr_iid: u64,
        offset: usize,
    ) -> Result<ForgeBodyPage, CommandError> {
        if mr_iid == 0 {
            return Err(CommandError::from("Invalid GitLab merge request iid"));
        }
        let mr_bytes = self.get_json(repo, &format!("merge_requests/{mr_iid}"))?;
        let mr = parse_gitlab_mr_single(&mr_bytes)?;
        Ok(paginate_body(
            &mr.description,
            offset,
            FORGE_BODY_PAGE_BYTES,
        ))
    }

    fn list_pr_checks(
        &self,
        repo: &ForgeRepoRef,
        mr_iid: u64,
    ) -> Result<Vec<ForgeCheckRun>, CommandError> {
        if mr_iid == 0 {
            return Err(CommandError::from("Invalid GitLab merge request iid"));
        }
        let pipes_bytes = self.get_json(
            repo,
            &format!("merge_requests/{mr_iid}/pipelines?per_page=1"),
        )?;
        let pipes = parse_gitlab_pipelines(&pipes_bytes)?;
        let Some(latest) = pipes.first() else {
            return Ok(Vec::new());
        };
        let jobs_bytes =
            self.get_json(repo, &format!("pipelines/{}/jobs?per_page=50", latest.id))?;
        parse_gitlab_pipeline_jobs(&jobs_bytes, latest.id)
    }

    fn get_check_log(
        &self,
        repo: &ForgeRepoRef,
        mr_iid: u64,
        check_id: &str,
    ) -> Result<ForgeCheckLog, CommandError> {
        let web_url = self
            .list_pr_checks(repo, mr_iid)
            .ok()
            .and_then(|checks| {
                checks
                    .into_iter()
                    .find(|c| c.id == check_id || c.job_id.as_deref() == Some(check_id))
                    .map(|c| c.url)
            })
            .filter(|u| !u.is_empty());

        match self.get_text_trace(repo, check_id) {
            Ok((status, body)) if (200..300).contains(&status) => {
                let raw = String::from_utf8_lossy(&body);
                let (log, truncated) = tail_cap_log(&raw, MAX_FORGE_LOG_BYTES);
                Ok(ForgeCheckLog {
                    check_id: check_id.to_string(),
                    available: true,
                    log,
                    truncated,
                    unavailable_reason: None,
                    web_url,
                })
            }
            Ok((status, _)) => Ok(ForgeCheckLog {
                check_id: check_id.to_string(),
                available: false,
                log: String::new(),
                truncated: false,
                unavailable_reason: Some(format!(
                    "GitLab job trace is unavailable (HTTP {status}). Check token read_api/read_job permissions or open in GitLab."
                )),
                web_url,
            }),
            Err(err) => Ok(ForgeCheckLog {
                check_id: check_id.to_string(),
                available: false,
                log: String::new(),
                truncated: false,
                unavailable_reason: Some(err.into_message()),
                web_url,
            }),
        }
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
struct GitLabMrRaw {
    iid: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: String,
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
    labels: Vec<String>,
    #[serde(default)]
    detailed_merge_status: String,
    #[serde(default)]
    merge_status: String,
    #[serde(default)]
    sha: String,
    #[serde(default)]
    diff_refs: Option<GitLabDiffRefs>,
    #[serde(default)]
    head_pipeline: Option<GitLabHeadPipeline>,
    #[serde(default)]
    changes_count: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitLabJobRaw {
    id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    web_url: String,
}

#[derive(Debug, Deserialize)]
struct GitLabNoteItemRaw {
    id: u64,
    #[serde(default)]
    body: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    system: bool,
    #[serde(default)]
    author: Option<GitLabUser>,
}

#[derive(Debug, Deserialize)]
struct GitLabDiffEntryRaw {
    #[serde(default)]
    new_path: String,
    #[serde(default)]
    old_path: String,
    #[serde(default)]
    new_file: bool,
    #[serde(default)]
    deleted_file: bool,
    #[serde(default)]
    renamed_file: bool,
    #[serde(default)]
    diff: String,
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
        .map(|mr| {
            let ci_status = normalize_gitlab_ci_status(
                mr.head_pipeline.as_ref().map(|p| p.status.as_str()),
                &mr.detailed_merge_status,
            );
            let review_decision = normalize_gitlab_review_decision(&mr.detailed_merge_status);
            let changed_files = mr
                .changes_count
                .as_deref()
                .and_then(|s| s.trim_end_matches('+').parse::<u64>().ok())
                .unwrap_or(0);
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
                labels: mr.labels,
                review_decision,
                first_review_at: String::new(),
                additions: 0,
                deletions: 0,
                changed_files,
                check_summary: ForgeCheckSummary::default(),
            }
        })
        .collect())
}

fn parse_gitlab_mr_single(bytes: &[u8]) -> Result<GitLabMrRaw, CommandError> {
    serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR detail JSON: {e}")))
}

pub fn parse_gitlab_pipeline_jobs(
    bytes: &[u8],
    pipeline_id: u64,
) -> Result<Vec<ForgeCheckRun>, CommandError> {
    let raw: Vec<GitLabJobRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab jobs JSON: {e}")))?;
    Ok(raw
        .into_iter()
        .map(|job| {
            let (status, conclusion) = map_gitlab_pipeline_status(&job.status);
            let id = job.id.to_string();
            ForgeCheckRun {
                id: id.clone(),
                name: job.name,
                status: status.to_string(),
                conclusion: conclusion.to_string(),
                url: job.web_url,
                job_id: Some(id),
                run_id: Some(pipeline_id),
                log_available: true,
            }
        })
        .collect())
}

pub fn parse_gitlab_notes_list(bytes: &[u8]) -> Result<Vec<ForgeConversationItem>, CommandError> {
    let raw: Vec<GitLabNoteItemRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab notes JSON: {e}")))?;
    Ok(raw
        .into_iter()
        .map(|n| ForgeConversationItem {
            id: n.id.to_string(),
            author: n.author.map(|u| u.username).unwrap_or_default(),
            body: n.body,
            created_at: n.created_at,
            kind: if n.system { "system" } else { "comment" }.to_string(),
            state: String::new(),
            url: String::new(),
        })
        .collect())
}

pub fn parse_gitlab_mr_diffs(bytes: &[u8]) -> Result<Vec<ForgeFileStat>, CommandError> {
    let raw: Vec<GitLabDiffEntryRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR diffs JSON: {e}")))?;
    Ok(raw
        .into_iter()
        .map(|d| {
            let mut additions = 0u64;
            let mut deletions = 0u64;
            for line in d.diff.lines() {
                if line.starts_with('+') && !line.starts_with("+++") {
                    additions += 1;
                } else if line.starts_with('-') && !line.starts_with("---") {
                    deletions += 1;
                }
            }
            let status = if d.new_file {
                "added"
            } else if d.deleted_file {
                "removed"
            } else if d.renamed_file {
                "renamed"
            } else {
                "modified"
            };
            let path = if !d.new_path.is_empty() {
                d.new_path
            } else {
                d.old_path
            };
            ForgeFileStat {
                path,
                status: status.to_string(),
                additions,
                deletions,
            }
        })
        .collect())
}

fn build_gitlab_pr_detail(
    mr: GitLabMrRaw,
    checks: Vec<ForgeCheckRun>,
    conversation: Vec<ForgeConversationItem>,
    files: Vec<ForgeFileStat>,
) -> ForgePrDetail {
    let page = paginate_body(&mr.description, 0, FORGE_BODY_PAGE_BYTES);
    let (check_summary, checks_ci) = ForgeCheckSummary::from_checks(&checks);
    let ci_status = if !checks.is_empty() {
        checks_ci
    } else {
        normalize_gitlab_ci_status(
            mr.head_pipeline.as_ref().map(|p| p.status.as_str()),
            &mr.detailed_merge_status,
        )
    };
    let head_oid = mr
        .diff_refs
        .map(|r| r.head_sha)
        .filter(|s| !s.is_empty())
        .unwrap_or(mr.sha);
    let additions: u64 = files.iter().map(|f| f.additions).sum();
    let deletions: u64 = files.iter().map(|f| f.deletions).sum();
    let changed_files = if !files.is_empty() {
        files.len() as u64
    } else {
        mr.changes_count
            .as_deref()
            .and_then(|s| s.trim_end_matches('+').parse::<u64>().ok())
            .unwrap_or(0)
    };
    let mergeable = if mr.merge_status.eq_ignore_ascii_case("can_be_merged")
        || mr.detailed_merge_status.eq_ignore_ascii_case("mergeable")
    {
        "MERGEABLE".to_string()
    } else if mr.detailed_merge_status.eq_ignore_ascii_case("conflict") {
        "CONFLICTING".to_string()
    } else {
        "UNKNOWN".to_string()
    };
    let merge_state = if !mr.detailed_merge_status.is_empty() {
        mr.detailed_merge_status.to_ascii_uppercase()
    } else {
        mr.merge_status.to_ascii_uppercase()
    };
    let review_decision = normalize_gitlab_review_decision(&mr.detailed_merge_status);
    ForgePrDetail {
        number: mr.iid,
        title: mr.title,
        state: normalize_gitlab_mr_state(&mr.state),
        url: mr.web_url,
        is_draft: mr.draft || mr.work_in_progress,
        author: mr.author.map(|u| u.username).unwrap_or_default(),
        head_ref: mr.source_branch,
        base_ref: mr.target_branch,
        head_oid,
        body: page.body,
        body_truncated: page.has_more,
        body_total_bytes: page.total_bytes,
        body_next_offset: page.next_offset,
        additions,
        deletions,
        changed_files,
        mergeable,
        merge_state,
        review_decision,
        ci_status,
        labels: mr.labels,
        check_summary,
        checks,
        conversation,
        files,
    }
}

/// Normalizes GitLab `head_pipeline.status` and `detailed_merge_status` into the shared
/// `ci_status` vocabulary (`success` | `failure` | `pending` | `none` | `unknown`).
pub fn normalize_gitlab_ci_status(
    head_pipeline_status: Option<&str>,
    detailed_merge_status: &str,
) -> String {
    if let Some(status) = head_pipeline_status {
        let lower = status.trim().to_ascii_lowercase();
        if !lower.is_empty() {
            return match lower.as_str() {
                "success" | "skipped" => "success".to_string(),
                "failed" | "canceled" | "cancelled" => "failure".to_string(),
                "running"
                | "pending"
                | "created"
                | "waiting_for_resource"
                | "preparing"
                | "manual"
                | "scheduled" => "pending".to_string(),
                _ => "unknown".to_string(),
            };
        }
    }
    match detailed_merge_status.trim().to_ascii_lowercase().as_str() {
        "ci_must_pass" => "failure".to_string(),
        "ci_still_running" | "checking" | "unchecked" => "pending".to_string(),
        "mergeable" => "success".to_string(),
        "" => "none".to_string(),
        _ => "unknown".to_string(),
    }
}

fn normalize_gitlab_review_decision(detailed_merge_status: &str) -> String {
    match detailed_merge_status.trim().to_ascii_lowercase().as_str() {
        "not_approved" => "REVIEW_REQUIRED".to_string(),
        "requested_changes" => "CHANGES_REQUESTED".to_string(),
        _ => String::new(),
    }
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
        assert_eq!(mrs[0].ci_status, "pending");

        assert_eq!(
            normalize_gitlab_ci_status(Some("failed"), "mergeable"),
            "failure"
        );
        assert_eq!(
            normalize_gitlab_ci_status(Some("success"), "not_approved"),
            "success"
        );
        assert_eq!(normalize_gitlab_ci_status(None, "ci_must_pass"), "failure");
        assert_eq!(normalize_gitlab_ci_status(None, "mergeable"), "success");

        let jobs = parse_gitlab_pipeline_jobs(
            br#"[{"id": 301, "name": "cargo-test", "status": "failed", "web_url": "https://gitlab.com/acme/app/-/jobs/301"}]"#,
            99,
        )
        .unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].id, "301");
        assert_eq!(jobs[0].conclusion, "failure");
        assert!(jobs[0].log_available);

        let notes = parse_gitlab_notes_list(
            br#"[{"id": 10, "body": "Looks good", "created_at": "2026-01-02T00:00:00Z", "system": false, "author": {"username": "grace"}}]"#,
        )
        .unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].kind, "comment");
        assert_eq!(notes[0].author, "grace");

        let diffs = parse_gitlab_mr_diffs(
            br#"[{"new_path": "src/main.rs", "old_path": "src/main.rs", "new_file": false, "deleted_file": false, "renamed_file": false, "diff": "@@ -1,2 +1,3 @@\n-old\n+new1\n+new2\n"}]"#,
        )
        .unwrap();
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].additions, 2);
        assert_eq!(diffs[0].deletions, 1);
        assert_eq!(diffs[0].status, "modified");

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
}
