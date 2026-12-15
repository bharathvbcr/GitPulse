//! GitLab REST v4 provider (Merge Requests, Pipelines, Issues, Note posting).
//!
//! Uses SSRF-validated HTTPS endpoints and OS Keychain (`com.gitpulse.desktop.forge.gitlab`)
//! with `GITLAB_TOKEN` / `GL_TOKEN` environment fallback. Zero proxy/relay coupling.

use super::{
    clamp_page_size, forge_http_request, lookup_forge_token, validate_https_api_base,
    BatchedReviewComment, BatchedReviewRequest, ForgeBranch, ForgeHttpResponse, ForgeIssue,
    ForgeKind, ForgeNoteReceipt, ForgePage, ForgePipelineRun, ForgeProvider, ForgePullRequest,
    ForgeRepoRef, ForgeReviewReceipt, ForgeReviewSide, ForgeReviewThread, ForgeReviewThreadComment,
};
use crate::github::PrReviewVerdict;
use crate::ipc_error::CommandError;
use http::Method;
use serde::Deserialize;
use std::collections::HashMap;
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

    fn get_response(
        &self,
        repo: &ForgeRepoRef,
        suffix: &str,
    ) -> Result<ForgeHttpResponse, CommandError> {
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
        Ok(resp)
    }

    fn post_json(
        &self,
        repo: &ForgeRepoRef,
        suffix: &str,
        payload: Option<&serde_json::Value>,
    ) -> Result<ForgeHttpResponse, CommandError> {
        let token = Self::auth_token(&repo.host).ok_or_else(|| {
            CommandError::from(format!(
                "Mutating GitLab {} requires a token in Keychain or GITLAB_TOKEN",
                repo.host
            ))
        })?;
        let url = Self::project_endpoint(repo, suffix)?;
        let headers = [("PRIVATE-TOKEN", token.as_str(), true)];
        let resp = forge_http_request(Method::POST, url, &headers, payload)?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "GitLab API POST {suffix} failed with HTTP {}",
                resp.status
            )));
        }
        Ok(resp)
    }

    fn parse_page_param(cursor: Option<&str>) -> u64 {
        cursor
            .and_then(|c| c.trim().parse::<u64>().ok())
            .filter(|p| *p >= 1)
            .unwrap_or(1)
    }
}

impl ForgeProvider for GitLabProvider {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitLab
    }

    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
        cursor: Option<&str>,
        per_page: usize,
    ) -> Result<ForgePage<ForgePullRequest>, CommandError> {
        let limit = clamp_page_size(per_page);
        let page = Self::parse_page_param(cursor);
        let resp = self.get_response(
            repo,
            &format!("merge_requests?state=opened&per_page={limit}&page={page}"),
        )?;
        let items = parse_gitlab_mrs(&resp.body)?;
        Ok(gitlab_page_from_headers(items, &resp.headers))
    }

    fn list_pipelines(
        &self,
        repo: &ForgeRepoRef,
        cursor: Option<&str>,
        per_page: usize,
    ) -> Result<ForgePage<ForgePipelineRun>, CommandError> {
        let limit = clamp_page_size(per_page);
        let page = Self::parse_page_param(cursor);
        let resp = self.get_response(repo, &format!("pipelines?per_page={limit}&page={page}"))?;
        let items = parse_gitlab_pipelines(&resp.body)?;
        Ok(gitlab_page_from_headers(items, &resp.headers))
    }

    fn list_issues(
        &self,
        repo: &ForgeRepoRef,
        cursor: Option<&str>,
        per_page: usize,
    ) -> Result<ForgePage<ForgeIssue>, CommandError> {
        let limit = clamp_page_size(per_page);
        let page = Self::parse_page_param(cursor);
        let resp = self.get_response(
            repo,
            &format!("issues?state=opened&per_page={limit}&page={page}"),
        )?;
        let items = parse_gitlab_issues(&resp.body)?;
        Ok(gitlab_page_from_headers(items, &resp.headers))
    }

    fn list_branches(
        &self,
        repo: &ForgeRepoRef,
        cursor: Option<&str>,
        per_page: usize,
    ) -> Result<ForgePage<ForgeBranch>, CommandError> {
        let limit = clamp_page_size(per_page);
        let page = Self::parse_page_param(cursor);
        let resp = self.get_response(
            repo,
            &format!("repository/branches?per_page={limit}&page={page}"),
        )?;
        let items = parse_gitlab_branches(&resp.body)?;
        Ok(gitlab_page_from_headers(items, &resp.headers))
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
        let resp = self.post_json(
            repo,
            &format!("merge_requests/{mr_iid}/notes"),
            Some(&payload),
        )?;
        parse_gitlab_note(&resp.body)
    }

    fn list_review_threads(
        &self,
        repo: &ForgeRepoRef,
        mr_iid: u64,
    ) -> Result<Vec<ForgeReviewThread>, CommandError> {
        let resp = self.get_response(
            repo,
            &format!("merge_requests/{mr_iid}/discussions?per_page=100"),
        )?;
        parse_gitlab_discussions(&resp.body)
    }

    fn submit_batched_review(
        &self,
        repo: &ForgeRepoRef,
        review: &BatchedReviewRequest,
    ) -> Result<ForgeReviewReceipt, CommandError> {
        if review.pr_number == 0 {
            return Err(CommandError::from("Invalid merge request IID"));
        }
        let mr_iid = review.pr_number;

        // Fetch MR diff_refs if inline comments are present so draft notes attach to exact SHAs.
        let diff_refs = if !review.comments.is_empty() {
            let mr_resp = self.get_response(repo, &format!("merge_requests/{mr_iid}"))?;
            parse_gitlab_mr_diff_refs(&mr_resp.body).ok()
        } else {
            None
        };

        for comment in &review.comments {
            let payload = build_gitlab_draft_note_payload(comment, diff_refs.as_ref());
            let _ = self.post_json(
                repo,
                &format!("merge_requests/{mr_iid}/draft_notes"),
                Some(&payload),
            )?;
        }

        if !review.comments.is_empty() {
            let _ = self.post_json(
                repo,
                &format!("merge_requests/{mr_iid}/draft_notes/bulk_publish"),
                None,
            )?;
        }

        let mut receipt_id = format!("mr-{mr_iid}");
        if !review.body.trim().is_empty() {
            let note = self.post_note(repo, mr_iid, &review.body)?;
            receipt_id = note.id;
        }

        let state = match review.verdict {
            PrReviewVerdict::Approve => {
                let _ = self.post_json(repo, &format!("merge_requests/{mr_iid}/approve"), None)?;
                "APPROVED"
            }
            PrReviewVerdict::RequestChanges => "CHANGES_REQUESTED",
            PrReviewVerdict::Comment => "COMMENTED",
        };

        Ok(ForgeReviewReceipt {
            review_id: receipt_id,
            url: Some(format!("{}/-/merge_requests/{mr_iid}", repo.html_url())),
            submitted_comments: review.comments.len(),
            state: state.to_string(),
        })
    }
}

/// Builds a [`ForgePage<T>`] from GitLab's `X-Total` and `X-Next-Page` response headers.
pub fn gitlab_page_from_headers<T>(
    items: Vec<T>,
    headers: &HashMap<String, String>,
) -> ForgePage<T> {
    let total_count = headers
        .get("x-total")
        .and_then(|v| v.trim().parse::<u64>().ok());
    let next_cursor = headers
        .get("x-next-page")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty() && v != "0");
    let has_more = next_cursor.is_some();
    ForgePage {
        items,
        total_count,
        next_cursor,
        has_more,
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
struct GitLabBranchCommit {
    #[serde(default)]
    id: String,
    #[serde(default)]
    committed_date: String,
}

#[derive(Debug, Deserialize)]
struct GitLabBranchRaw {
    #[serde(default)]
    name: String,
    #[serde(default)]
    default: bool,
    #[serde(default)]
    commit: Option<GitLabBranchCommit>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GitLabDiffRefs {
    #[serde(default)]
    pub base_sha: String,
    #[serde(default)]
    pub head_sha: String,
    #[serde(default)]
    pub start_sha: String,
}

#[derive(Debug, Deserialize)]
struct GitLabMrDetailRaw {
    diff_refs: Option<GitLabDiffRefs>,
}

#[derive(Debug, Deserialize)]
struct GitLabNotePosition {
    #[serde(default)]
    new_path: Option<String>,
    #[serde(default)]
    old_path: Option<String>,
    #[serde(default)]
    new_line: Option<u32>,
    #[serde(default)]
    old_line: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct GitLabDiscussionNoteRaw {
    id: u64,
    #[serde(default)]
    body: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    resolved: bool,
    #[serde(default)]
    author: Option<GitLabUser>,
    #[serde(default)]
    position: Option<GitLabNotePosition>,
}

#[derive(Debug, Deserialize)]
struct GitLabDiscussionRaw {
    id: String,
    #[serde(default)]
    notes: Vec<GitLabDiscussionNoteRaw>,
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

pub fn parse_gitlab_branches(bytes: &[u8]) -> Result<Vec<ForgeBranch>, CommandError> {
    let raw: Vec<GitLabBranchRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab branches JSON: {e}")))?;
    Ok(raw
        .into_iter()
        .map(|b| {
            let (head_oid, updated_at) = match b.commit {
                Some(c) => (c.id, c.committed_date),
                None => (String::new(), String::new()),
            };
            ForgeBranch {
                name: b.name,
                head_oid,
                is_default: b.default,
                updated_at,
            }
        })
        .collect())
}

pub fn parse_gitlab_mr_diff_refs(bytes: &[u8]) -> Result<GitLabDiffRefs, CommandError> {
    let raw: GitLabMrDetailRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR detail JSON: {e}")))?;
    raw.diff_refs
        .ok_or_else(|| CommandError::from("GitLab MR response missing diff_refs"))
}

pub fn build_gitlab_draft_note_payload(
    comment: &BatchedReviewComment,
    diff_refs: Option<&GitLabDiffRefs>,
) -> serde_json::Value {
    let mut position = serde_json::json!({
        "position_type": "text",
        "new_path": comment.file_path,
        "old_path": comment.file_path,
    });
    if let Some(map) = position.as_object_mut() {
        match comment.side {
            ForgeReviewSide::Left => {
                map.insert("old_line".to_string(), serde_json::json!(comment.end_line));
            }
            ForgeReviewSide::Right => {
                map.insert("new_line".to_string(), serde_json::json!(comment.end_line));
            }
        }
        if let Some(refs) = diff_refs {
            if !refs.base_sha.is_empty() {
                map.insert("base_sha".to_string(), serde_json::json!(refs.base_sha));
            }
            if !refs.head_sha.is_empty() {
                map.insert("head_sha".to_string(), serde_json::json!(refs.head_sha));
            }
            if !refs.start_sha.is_empty() {
                map.insert("start_sha".to_string(), serde_json::json!(refs.start_sha));
            }
        }
    }
    serde_json::json!({
        "note": comment.body,
        "position": position,
    })
}

pub fn parse_gitlab_discussions(bytes: &[u8]) -> Result<Vec<ForgeReviewThread>, CommandError> {
    let raw: Vec<GitLabDiscussionRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab discussions JSON: {e}")))?;
    let mut threads = Vec::new();
    for disc in raw {
        let Some(first_pos) = disc.notes.iter().find_map(|n| n.position.as_ref()) else {
            continue;
        };
        let file_path = first_pos
            .new_path
            .clone()
            .filter(|p| !p.is_empty())
            .or_else(|| first_pos.old_path.clone())
            .unwrap_or_default();
        if file_path.is_empty() {
            continue;
        }
        let (side, line) = if first_pos.new_line.is_some() {
            (ForgeReviewSide::Right, first_pos.new_line)
        } else {
            (ForgeReviewSide::Left, first_pos.old_line)
        };
        let is_resolved = disc.notes.iter().all(|n| n.resolved);
        let comments = disc
            .notes
            .into_iter()
            .map(|n| ForgeReviewThreadComment {
                id: n.id.to_string(),
                author: n.author.map(|a| a.username).unwrap_or_default(),
                body: n.body,
                created_at: n.created_at,
                url: None,
            })
            .collect();
        threads.push(ForgeReviewThread {
            id: disc.id,
            file_path,
            line,
            original_line: line,
            side,
            is_resolved,
            is_outdated: false,
            comments,
        });
    }
    Ok(threads)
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
    fn parses_gitlab_pagination_headers_533_branches_and_discussions() {
        let branches_json = br#"[
            {"name":"main","default":true,"commit":{"id":"abc123","committed_date":"2026-12-09T00:00:00Z"}},
            {"name":"feat/paginated","default":false,"commit":{"id":"def456","committed_date":"2026-12-09T01:00:00Z"}}
        ]"#;
        let branches = parse_gitlab_branches(branches_json).unwrap();
        let mut headers = HashMap::new();
        headers.insert("x-total".to_string(), "533".to_string());
        headers.insert("x-next-page".to_string(), "2".to_string());
        let page = gitlab_page_from_headers(branches, &headers);
        assert_eq!(page.total_count, Some(533));
        assert_eq!(page.next_cursor.as_deref(), Some("2"));
        assert!(page.has_more);
        assert_eq!(page.items.len(), 2);
        assert!(page.items[0].is_default);

        let discussions_json = br#"[{
            "id": "disc-1",
            "notes": [{
                "id": 901,
                "body": "Check bounds here",
                "created_at": "2026-12-09T02:00:00Z",
                "resolved": false,
                "author": {"username": "ada"},
                "position": {"new_path": "src/app.rs", "new_line": 27}
            }]
        }]"#;
        let threads = parse_gitlab_discussions(discussions_json).unwrap();
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].file_path, "src/app.rs");
        assert_eq!(threads[0].line, Some(27));
        assert_eq!(threads[0].side, ForgeReviewSide::Right);
    }
}
