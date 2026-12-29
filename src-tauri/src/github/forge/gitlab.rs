// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! GitLab REST v4 provider (Merge Requests, Pipelines, Issues, Note posting).
//!
//! Uses SSRF-validated HTTPS endpoints and OS Keychain (`com.gitpulse.desktop.forge.gitlab`)
//! with `GITLAB_TOKEN` / `GL_TOKEN` environment fallback. Zero proxy/relay coupling.

use super::{
    configured_self_hosted_gitlab_hosts, forge_http_request, is_trusted_gitlab_host,
    is_valid_forge_authority, is_valid_forge_segment, lookup_forge_token, validate_forge_note_body,
    validate_https_api_base, ForgeHttpResponse, ForgeIssue, ForgeKind, ForgeListing,
    ForgeNoteReceipt, ForgePipelineRun, ForgeProvider, ForgePullRequest, ForgePullRequestPage,
    ForgeRepoRef,
};
use crate::github::{PrState, PR_PAGE_MAX_SIZE};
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
        // The host and path can be typed by hand or come from the webview, and
        // the token goes wherever this URL points.
        if !is_valid_forge_authority(&repo.host) {
            return Err(CommandError::from(format!(
                "Invalid GitLab host {:?}",
                repo.host
            )));
        }
        if !repo.full_path.split('/').all(is_valid_forge_segment) {
            return Err(CommandError::from(format!(
                "Invalid GitLab project path {:?}",
                repo.full_path
            )));
        }
        let encoded = Self::encode_project_path(&repo.full_path);
        let raw = format!("https://{}/api/v4/projects/{encoded}/{suffix}", repo.host);
        validate_https_api_base(&raw)
    }

    /// The variables whose token may be sent to `host`. A saved token is stored for
    /// one host; the environment's is not, so it goes only to a host the person
    /// vouched for.
    pub(super) fn token_envs(host: &str) -> &'static [&'static str] {
        if is_trusted_gitlab_host(host, &configured_self_hosted_gitlab_hosts()) {
            GITLAB_TOKEN_ENVS
        } else {
            &[]
        }
    }

    fn auth_token(host: &str) -> Option<zeroize::Zeroizing<String>> {
        lookup_forge_token(GITLAB_KEYCHAIN_SERVICE, host, Self::token_envs(host))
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
                "GitLab authentication required for {} (HTTP {}). Save a token in Settings → Integrations or set GITLAB_TOKEN; a self-hosted GitLab must also be listed in WAYLODE_GITLAB_HOSTS.",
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

    pub(crate) fn merge_requests_suffix(
        state: PrState,
        cursor: Option<&str>,
        page_size: usize,
    ) -> Result<String, CommandError> {
        let gl_state = match state {
            PrState::Open => "opened",
            PrState::Closed => "closed",
            PrState::Merged => "merged",
            PrState::All => "all",
        };
        let page: u32 = match cursor.map(str::trim).filter(|c| !c.is_empty()) {
            None => 1,
            Some(raw) => raw
                .parse::<u32>()
                .ok()
                .filter(|&p| p > 0)
                .ok_or_else(|| CommandError::from("Invalid GitLab page cursor"))?,
        };
        let per_page = page_size.clamp(1, PR_PAGE_MAX_SIZE);
        Ok(format!(
            "merge_requests?state={gl_state}&per_page={per_page}&page={page}"
        ))
    }
}

impl ForgeProvider for GitLabProvider {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitLab
    }

    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
        state: PrState,
        cursor: Option<&str>,
        page_size: usize,
    ) -> Result<ForgePullRequestPage, CommandError> {
        let suffix = Self::merge_requests_suffix(state, cursor, page_size)?;
        let resp = self.get_response(repo, &suffix)?;
        parse_gitlab_mr_page(&resp.body, resp.next_page, resp.total_count)
    }

    fn list_pipelines(&self, repo: &ForgeRepoRef) -> ForgeListing<ForgePipelineRun> {
        let resp = self.get_response(repo, "pipelines?per_page=20")?;
        listing(resp, parse_gitlab_pipelines)
    }

    fn list_issues(&self, repo: &ForgeRepoRef) -> ForgeListing<ForgeIssue> {
        let resp = self.get_response(repo, "issues?state=opened&per_page=30")?;
        listing(resp, parse_gitlab_issues)
    }

    fn post_note(
        &self,
        repo: &ForgeRepoRef,
        mr_iid: u64,
        body: &str,
    ) -> Result<ForgeNoteReceipt, CommandError> {
        validate_forge_note_body(body)?;
        let trimmed = body.trim();
        let token = Self::auth_token(&repo.host).ok_or_else(|| {
            CommandError::from(format!(
                "Posting a GitLab note to {} requires a token saved in Settings → Integrations or GITLAB_TOKEN",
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

pub fn parse_gitlab_mr_page(
    bytes: &[u8],
    next_page: Option<String>,
    total_count: Option<u64>,
) -> Result<ForgePullRequestPage, CommandError> {
    let items = parse_gitlab_mrs(bytes)?;
    let next_cursor = next_page.filter(|p| !p.trim().is_empty());
    let has_next_page = next_cursor.is_some();
    Ok(ForgePullRequestPage {
        items,
        has_next_page,
        next_cursor,
        total_count,
    })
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

/// One page and whether `X-Next-Page` names another.
fn listing<T>(
    resp: ForgeHttpResponse,
    parse: fn(&[u8]) -> Result<Vec<T>, CommandError>,
) -> ForgeListing<T> {
    let more = resp.next_page.is_some_and(|page| !page.trim().is_empty());
    Ok((parse(&resp.body)?, more))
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
    fn ambient_gitlab_tokens_go_only_to_trusted_hosts() {
        let serial = crate::test_support::env::env_serial();
        let _hosts = crate::test_support::env::bind_env(&serial).set("WAYLODE_GITLAB_HOSTS", "");
        let _token =
            crate::test_support::env::bind_env(&serial).set("GITLAB_TOKEN", "canary-inert-0000");
        let _gl_token = crate::test_support::env::bind_env(&serial).set("GL_TOKEN", "");
        let sent = |host: &str| GitLabProvider::auth_token(host).map(|t| t.to_string());

        assert_eq!(sent("gitlab.untrusted.invalid"), None);
        assert_eq!(sent("gitlab.com.evil.invalid"), None);
        assert_eq!(sent("gitlab.com").as_deref(), Some("canary-inert-0000"));

        let _configured = crate::test_support::env::bind_env(&serial)
            .set("WAYLODE_GITLAB_HOSTS", "gitlab.corp.example");
        assert_eq!(
            sent("GitLab.Corp.Example").as_deref(),
            Some("canary-inert-0000")
        );
        assert_eq!(sent("gitlab.untrusted.invalid"), None);
    }

    #[test]
    fn builds_gitlab_mr_pagination_suffix_and_parses_page_headers() {
        assert_eq!(
            GitLabProvider::merge_requests_suffix(PrState::Open, None, 50).unwrap(),
            "merge_requests?state=opened&per_page=50&page=1"
        );
        assert_eq!(
            GitLabProvider::merge_requests_suffix(PrState::Merged, Some("2"), 999).unwrap(),
            "merge_requests?state=merged&per_page=50&page=2"
        );
        assert_eq!(
            GitLabProvider::merge_requests_suffix(PrState::Closed, Some("3"), 20).unwrap(),
            "merge_requests?state=closed&per_page=20&page=3"
        );
        assert!(GitLabProvider::merge_requests_suffix(PrState::Open, Some("0"), 50).is_err());
        assert!(GitLabProvider::merge_requests_suffix(PrState::Open, Some("abc"), 50).is_err());

        let page = parse_gitlab_mr_page(b"[]", Some("2".into()), Some(81)).unwrap();
        assert!(page.has_next_page);
        assert_eq!(page.next_cursor.as_deref(), Some("2"));
        assert_eq!(page.total_count, Some(81));

        let listed = |next_page: Option<&str>| {
            let resp = ForgeHttpResponse {
                status: 200,
                body: br#"[{"iid":9,"title":"t"}]"#.to_vec(),
                next_page: next_page.map(str::to_string),
                total_count: None,
            };
            let (issues, more) = listing(resp, parse_gitlab_issues).unwrap();
            assert_eq!(issues.len(), 1);
            more
        };
        assert!(listed(Some("2")));
        assert!(!listed(Some("")));
        assert!(!listed(None));

        let last = parse_gitlab_mr_page(b"[]", Some("".into()), Some(81)).unwrap();
        assert!(!last.has_next_page);
        assert_eq!(last.next_cursor, None);
    }
}
