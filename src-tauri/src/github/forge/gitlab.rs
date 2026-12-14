//! GitLab REST v4 provider (Merge Requests, Pipelines, Issues, Note posting).
//!
//! Uses SSRF-validated HTTPS endpoints and OS Keychain (`com.gitpulse.desktop.forge.gitlab`)
//! with `GITLAB_TOKEN` / `GL_TOKEN` environment fallback. Zero proxy/relay coupling.

use super::{
    forge_http_request, lookup_forge_token, normalize_review_side, validate_https_api_base,
    validate_review_comment_body, validate_review_path, validate_thread_id,
    ForgeBatchedReviewInput, ForgeInlineCommentInput, ForgeIssue, ForgeKind, ForgeNoteReceipt,
    ForgePipelineRun, ForgeProvider, ForgePullRequest, ForgeRepoRef, ForgeReviewCapabilities,
    ForgeReviewComment, ForgeReviewThread,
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

    fn review_capabilities(&self) -> ForgeReviewCapabilities {
        ForgeReviewCapabilities {
            supports_inline_comments: true,
            supports_replies: true,
            supports_resolve: true,
            supports_batched_review: false,
        }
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

    fn list_review_threads(
        &self,
        repo: &ForgeRepoRef,
        mr_iid: u64,
    ) -> Result<Vec<ForgeReviewThread>, CommandError> {
        if mr_iid == 0 {
            return Err(CommandError::plain("Invalid GitLab merge request number"));
        }
        let body = self.get_json(
            repo,
            &format!("merge_requests/{mr_iid}/discussions?per_page=100"),
        )?;
        parse_gitlab_discussions(&body)
    }

    fn post_inline_comment(
        &self,
        repo: &ForgeRepoRef,
        input: &ForgeInlineCommentInput,
    ) -> Result<ForgeReviewComment, CommandError> {
        if input.pr_number == 0 {
            return Err(CommandError::plain("Invalid GitLab merge request number"));
        }
        let body = validate_review_comment_body(&input.body)?;
        let token = Self::auth_token(&repo.host).ok_or_else(|| {
            CommandError::from(format!(
                "Posting a GitLab inline comment to {} requires a token in Keychain or GITLAB_TOKEN",
                repo.host
            ))
        })?;
        let headers = [("PRIVATE-TOKEN", token.as_str(), true)];

        let reply_discussion_id = input
            .thread_id
            .as_deref()
            .or(input.in_reply_to_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if let Some(discussion_raw) = reply_discussion_id {
            let discussion_id = validate_thread_id(discussion_raw)?;
            let url = Self::project_endpoint(
                repo,
                &format!(
                    "merge_requests/{}/discussions/{discussion_id}/notes",
                    input.pr_number
                ),
            )?;
            let payload = serde_json::json!({ "body": body });
            let resp = forge_http_request(Method::POST, url, &headers, Some(&payload))?;
            if !(200..300).contains(&resp.status) {
                return Err(CommandError::from(format!(
                    "GitLab discussion reply failed with HTTP {}",
                    resp.status
                )));
            }
            return parse_gitlab_discussion_note_response(&resp.body, Some(discussion_id));
        }

        let mr_bytes = self.get_json(repo, &format!("merge_requests/{}", input.pr_number))?;
        let diff_refs = parse_gitlab_mr_diff_refs(&mr_bytes)?;
        let payload = build_gitlab_inline_discussion_payload(input, &diff_refs)?;
        let url = Self::project_endpoint(
            repo,
            &format!("merge_requests/{}/discussions", input.pr_number),
        )?;
        let resp = forge_http_request(Method::POST, url, &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "GitLab inline discussion post failed with HTTP {}",
                resp.status
            )));
        }
        parse_gitlab_created_discussion_comment(&resp.body)
    }

    fn set_thread_resolved(
        &self,
        repo: &ForgeRepoRef,
        mr_iid: u64,
        thread_id: &str,
        resolved: bool,
    ) -> Result<bool, CommandError> {
        if mr_iid == 0 {
            return Err(CommandError::plain("Invalid GitLab merge request number"));
        }
        let discussion_id = validate_thread_id(thread_id)?;
        let token = Self::auth_token(&repo.host).ok_or_else(|| {
            CommandError::from(format!(
                "Resolving a GitLab discussion on {} requires a token in Keychain or GITLAB_TOKEN",
                repo.host
            ))
        })?;
        let url = Self::project_endpoint(
            repo,
            &format!("merge_requests/{mr_iid}/discussions/{discussion_id}"),
        )?;
        let payload = serde_json::json!({ "resolved": resolved });
        let headers = [("PRIVATE-TOKEN", token.as_str(), true)];
        let resp = forge_http_request(Method::PUT, url, &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "GitLab discussion resolve update failed with HTTP {}",
                resp.status
            )));
        }
        Ok(resolved)
    }

    fn submit_batched_review(
        &self,
        _repo: &ForgeRepoRef,
        _input: &ForgeBatchedReviewInput,
    ) -> Result<ForgeNoteReceipt, CommandError> {
        Err(CommandError::plain(
            "GitLab does not support batched pending reviews via this API.",
        ))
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

/// GitLab MR `diff_refs` SHAs required to anchor new inline diff discussions.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GitLabDiffRefs {
    pub base_sha: String,
    pub start_sha: String,
    pub head_sha: String,
}

#[derive(Debug, Deserialize)]
struct GitLabMrDetailRaw {
    diff_refs: Option<GitLabDiffRefs>,
}

#[derive(Debug, Deserialize)]
struct GitLabPositionRaw {
    #[serde(default)]
    new_path: Option<String>,
    #[serde(default)]
    old_path: Option<String>,
    #[serde(default)]
    new_line: Option<u64>,
    #[serde(default)]
    old_line: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct GitLabDiscussionNoteRaw {
    id: u64,
    #[serde(default)]
    body: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    author: Option<GitLabUser>,
    #[serde(default)]
    system: bool,
    #[serde(default)]
    resolvable: bool,
    #[serde(default)]
    resolved: bool,
    #[serde(default)]
    position: Option<GitLabPositionRaw>,
}

#[derive(Debug, Deserialize)]
struct GitLabDiscussionRaw {
    id: String,
    #[serde(default)]
    notes: Vec<GitLabDiscussionNoteRaw>,
}

pub fn parse_gitlab_mr_diff_refs(bytes: &[u8]) -> Result<GitLabDiffRefs, CommandError> {
    let raw: GitLabMrDetailRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR metadata JSON: {e}")))?;
    let refs = raw.diff_refs.ok_or_else(|| {
        CommandError::plain("GitLab merge request response omitted diff_refs SHAs")
    })?;
    if refs.base_sha.trim().is_empty()
        || refs.start_sha.trim().is_empty()
        || refs.head_sha.trim().is_empty()
    {
        return Err(CommandError::plain(
            "GitLab merge request diff_refs contains empty SHA values",
        ));
    }
    Ok(refs)
}

pub fn build_gitlab_inline_discussion_payload(
    input: &ForgeInlineCommentInput,
    diff_refs: &GitLabDiffRefs,
) -> Result<serde_json::Value, CommandError> {
    let body = validate_review_comment_body(&input.body)?;
    let path = validate_review_path(&input.path)?;
    if input.line == 0 {
        return Err(CommandError::plain("Line number must be at least 1"));
    }
    let side = normalize_review_side(&input.side)?;
    let mut position = serde_json::Map::new();
    position.insert(
        "position_type".to_string(),
        serde_json::Value::String("text".to_string()),
    );
    position.insert(
        "base_sha".to_string(),
        serde_json::Value::String(diff_refs.base_sha.trim().to_string()),
    );
    position.insert(
        "start_sha".to_string(),
        serde_json::Value::String(diff_refs.start_sha.trim().to_string()),
    );
    position.insert(
        "head_sha".to_string(),
        serde_json::Value::String(diff_refs.head_sha.trim().to_string()),
    );
    position.insert(
        "old_path".to_string(),
        serde_json::Value::String(path.to_string()),
    );
    position.insert(
        "new_path".to_string(),
        serde_json::Value::String(path.to_string()),
    );
    if side == "LEFT" {
        position.insert("old_line".to_string(), serde_json::json!(input.line));
    } else {
        position.insert("new_line".to_string(), serde_json::json!(input.line));
    }

    Ok(serde_json::json!({
        "body": body,
        "position": serde_json::Value::Object(position),
    }))
}

pub fn parse_gitlab_discussions(bytes: &[u8]) -> Result<Vec<ForgeReviewThread>, CommandError> {
    let raw: Vec<GitLabDiscussionRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab discussions JSON: {e}")))?;

    let mut threads = Vec::new();
    for disc in raw {
        let user_notes: Vec<&GitLabDiscussionNoteRaw> =
            disc.notes.iter().filter(|n| !n.system).collect();
        let Some(anchor_pos) = user_notes.iter().find_map(|n| n.position.as_ref()) else {
            continue;
        };
        let path = anchor_pos
            .new_path
            .as_deref()
            .filter(|s| !s.is_empty())
            .or(anchor_pos.old_path.as_deref())
            .unwrap_or_default()
            .to_string();
        if path.is_empty() {
            continue;
        }
        let side = if anchor_pos.old_line.is_some() && anchor_pos.new_line.is_none() {
            "LEFT".to_string()
        } else {
            "RIGHT".to_string()
        };
        let line = if side == "LEFT" {
            anchor_pos.old_line
        } else {
            anchor_pos.new_line.or(anchor_pos.old_line)
        };
        let original_line = anchor_pos.old_line.or(anchor_pos.new_line);
        let is_resolved = user_notes.iter().any(|n| n.resolvable && n.resolved);

        let root_id = user_notes.first().map(|n| n.id.to_string());
        let comments: Vec<ForgeReviewComment> = user_notes
            .into_iter()
            .enumerate()
            .map(|(idx, n)| ForgeReviewComment {
                id: n.id.to_string(),
                author: n
                    .author
                    .as_ref()
                    .map(|u| u.username.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "ghost".to_string()),
                body: n.body.clone(),
                created_at: n.created_at.clone(),
                html_url: String::new(),
                in_reply_to_id: if idx == 0 { None } else { root_id.clone() },
            })
            .collect();

        if comments.is_empty() {
            continue;
        }
        threads.push(ForgeReviewThread {
            id: disc.id,
            path,
            line,
            original_line,
            side,
            is_resolved,
            is_outdated: line.is_none(),
            comments,
        });
    }
    Ok(threads)
}

pub fn parse_gitlab_discussion_note_response(
    bytes: &[u8],
    in_reply_to_id: Option<&str>,
) -> Result<ForgeReviewComment, CommandError> {
    let raw: GitLabDiscussionNoteRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab note JSON: {e}")))?;
    Ok(ForgeReviewComment {
        id: raw.id.to_string(),
        author: raw
            .author
            .map(|u| u.username)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "you".to_string()),
        body: raw.body,
        created_at: raw.created_at,
        html_url: String::new(),
        in_reply_to_id: in_reply_to_id.map(ToString::to_string),
    })
}

pub fn parse_gitlab_created_discussion_comment(
    bytes: &[u8],
) -> Result<ForgeReviewComment, CommandError> {
    let raw: GitLabDiscussionRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab discussion JSON: {e}")))?;
    let first = raw
        .notes
        .into_iter()
        .next()
        .ok_or_else(|| CommandError::plain("GitLab returned empty discussion notes"))?;
    Ok(ForgeReviewComment {
        id: first.id.to_string(),
        author: first
            .author
            .map(|u| u.username)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "you".to_string()),
        body: first.body,
        created_at: first.created_at,
        html_url: String::new(),
        in_reply_to_id: None,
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
    fn parses_gitlab_discussions_and_builds_anchored_position_payload() {
        let discs_json = br#"[
          {
            "id": "disc-abc123",
            "notes": [
              {
                "id": 901,
                "body": "Check null case",
                "created_at": "2026-03-01T10:00:00Z",
                "author": {"username": "ada"},
                "system": false,
                "resolvable": true,
                "resolved": true,
                "position": {
                  "new_path": "src/auth.rs",
                  "old_path": "src/auth.rs",
                  "new_line": 24,
                  "old_line": null
                }
              },
              {
                "id": 902,
                "body": "Handled in follow-up commit",
                "created_at": "2026-03-01T10:15:00Z",
                "author": {"username": "grace"},
                "system": false,
                "resolvable": true,
                "resolved": true,
                "position": {
                  "new_path": "src/auth.rs",
                  "old_path": "src/auth.rs",
                  "new_line": 24,
                  "old_line": null
                }
              }
            ]
          },
          {
            "id": "disc-top-level",
            "notes": [
              {
                "id": 903,
                "body": "General MR comment without position",
                "created_at": "2026-03-01T10:20:00Z",
                "author": {"username": "linus"},
                "system": false
              }
            ]
          }
        ]"#;
        let threads = parse_gitlab_discussions(discs_json).unwrap();
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].id, "disc-abc123");
        assert_eq!(threads[0].path, "src/auth.rs");
        assert_eq!(threads[0].line, Some(24));
        assert_eq!(threads[0].side, "RIGHT");
        assert!(threads[0].is_resolved);
        assert_eq!(threads[0].comments.len(), 2);
        assert_eq!(
            threads[0].comments[1].in_reply_to_id.as_deref(),
            Some("901")
        );

        let refs = parse_gitlab_mr_diff_refs(
            br#"{"diff_refs":{"base_sha":"aaaa111","start_sha":"bbbb222","head_sha":"cccc333"}}"#,
        )
        .unwrap();
        let payload = build_gitlab_inline_discussion_payload(
            &ForgeInlineCommentInput {
                pr_number: 42,
                path: "src/auth.rs".to_string(),
                line: 24,
                side: "LEFT".to_string(),
                body: "Restore guard".to_string(),
                commit_id: None,
                in_reply_to_id: None,
                thread_id: None,
            },
            &refs,
        )
        .unwrap();
        assert_eq!(payload["body"], "Restore guard");
        assert_eq!(payload["position"]["base_sha"], "aaaa111");
        assert_eq!(payload["position"]["start_sha"], "bbbb222");
        assert_eq!(payload["position"]["head_sha"], "cccc333");
        assert_eq!(payload["position"]["old_line"], 24);
        assert!(payload["position"].get("new_line").is_none());

        let caps = GitLabProvider::new().review_capabilities();
        assert!(caps.supports_inline_comments);
        assert!(caps.supports_replies);
        assert!(caps.supports_resolve);
        assert!(!caps.supports_batched_review);
    }
}
