//! GitLab REST v4 provider (Merge Requests, Pipelines, Issues, Note posting).
//!
//! Uses allowlist-checked, SSRF-validated HTTPS endpoints and OS Keychain
//! (`com.gitpulse.desktop.forge.gitlab`) with `GITLAB_TOKEN` / `GL_TOKEN` environment
//! fallback restricted to `gitlab.com`, `*.gitlab.com`, and `WAYLODE_GITLAB_HOSTS`.
//! Zero proxy/relay coupling.

use super::{
    configured_self_hosted_gitlab_hosts, forge_http_request, is_allowed_gitlab_host,
    lookup_forge_token, validate_https_api_base, ForgeIssue, ForgeKind, ForgeNoteReceipt,
    ForgePipelineRun, ForgeProvider, ForgePullRequest, ForgeRepoRef,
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

    /// Builds an allowlist-checked, SSRF-validated GitLab REST v4 URL for a project endpoint.
    ///
    /// Rejects hosts outside `gitlab.com`, `*.gitlab.com`, and `WAYLODE_GITLAB_HOSTS` so direct
    /// IPC calls cannot target arbitrary hosts.
    pub fn project_endpoint(repo: &ForgeRepoRef, suffix: &str) -> Result<Url, CommandError> {
        let allowed_hosts = configured_self_hosted_gitlab_hosts();
        if !is_allowed_gitlab_host(&repo.host, &allowed_hosts) {
            return Err(CommandError::from(format!(
                "GitLab host '{}' is not allowed. Add it to WAYLODE_GITLAB_HOSTS (comma-separated) to allow self-hosted GitLab instances.",
                repo.host
            )));
        }
        let host = repo.host.trim().to_ascii_lowercase();
        let encoded = Self::encode_project_path(&repo.full_path);
        let raw = format!("https://{host}/api/v4/projects/{encoded}/{suffix}");
        validate_https_api_base(&raw)
    }

    fn auth_token(host: &str) -> Option<zeroize::Zeroizing<String>> {
        let allowed_hosts = configured_self_hosted_gitlab_hosts();
        let env_vars: &[&str] = if is_allowed_gitlab_host(host, &allowed_hosts) {
            GITLAB_TOKEN_ENVS
        } else {
            &[]
        };
        lookup_forge_token(GITLAB_KEYCHAIN_SERVICE, host, env_vars)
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

    struct EnvGuard {
        key: &'static str,
        prev: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: Option<&str>) -> Self {
            let prev = std::env::var_os(key);
            match value {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
            Self { key, prev }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }

    #[test]
    fn builds_ssrf_safe_project_endpoint() {
        let _lock = super::super::FORGE_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _hosts = EnvGuard::set("WAYLODE_GITLAB_HOSTS", None);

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
            ..repo.clone()
        };
        assert!(GitLabProvider::project_endpoint(&ssrf_repo, "merge_requests").is_err());

        let unconfigured_repo = ForgeRepoRef {
            host: "gitlab.attacker.example".to_string(),
            ..repo
        };
        let err = GitLabProvider::project_endpoint(&unconfigured_repo, "merge_requests")
            .unwrap_err()
            .into_message();
        assert!(
            err.contains("WAYLODE_GITLAB_HOSTS"),
            "rejection error should explain how to configure WAYLODE_GITLAB_HOSTS, got: {err}"
        );
    }

    #[test]
    fn project_endpoint_allows_configured_self_hosted_gitlab_host() {
        let _lock = super::super::FORGE_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _hosts = EnvGuard::set("WAYLODE_GITLAB_HOSTS", Some("git.corp.example"));

        let repo = ForgeRepoRef {
            kind: ForgeKind::GitLab,
            host: "git.corp.example".to_string(),
            owner: "eng".to_string(),
            name: "app".to_string(),
            full_path: "eng/app".to_string(),
        };
        let url = GitLabProvider::project_endpoint(&repo, "merge_requests").unwrap();
        assert_eq!(
            url.as_str(),
            "https://git.corp.example/api/v4/projects/eng%2Fapp/merge_requests"
        );
    }

    #[test]
    fn env_token_fallback_is_blocked_for_unconfigured_gitlab_hosts() {
        let _lock = super::super::FORGE_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _hosts = EnvGuard::set("WAYLODE_GITLAB_HOSTS", None);
        let _token = EnvGuard::set("GITLAB_TOKEN", Some("glpat-canary-test-token"));
        let _gl_token = EnvGuard::set("GL_TOKEN", Some("glpat-canary-gl-token"));

        let probe_repo = ForgeRepoRef {
            kind: ForgeKind::GitLab,
            host: "gitlab.attacker.example".to_string(),
            owner: "acme".to_string(),
            name: "app".to_string(),
            full_path: "acme/app".to_string(),
        };

        assert!(
            GitLabProvider::auth_token(&probe_repo.host).is_none(),
            "unconfigured host must not fall back to GITLAB_TOKEN or GL_TOKEN"
        );

        let err = GitLabProvider::new()
            .post_note(&probe_repo, 1, "inert-check")
            .unwrap_err();
        assert!(
            err.into_message().contains("requires a token"),
            "post_note must fail without loading env token for unconfigured host"
        );

        // gitlab.com continues to use the env token fallback.
        let allowed_tok = GitLabProvider::auth_token("gitlab.com")
            .expect("gitlab.com should allow GITLAB_TOKEN fallback");
        assert_eq!(allowed_tok.as_str(), "glpat-canary-test-token");
    }

    #[test]
    fn env_token_fallback_works_for_configured_self_hosted_gitlab_host() {
        let _lock = super::super::FORGE_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _hosts = EnvGuard::set("WAYLODE_GITLAB_HOSTS", Some("git.corp.example"));
        let _token = EnvGuard::set("GITLAB_TOKEN", Some("glpat-corp-test-token"));
        let _gl_token = EnvGuard::set("GL_TOKEN", None);

        let tok = GitLabProvider::auth_token("git.corp.example")
            .expect("configured WAYLODE_GITLAB_HOSTS host should allow GITLAB_TOKEN fallback");
        assert_eq!(tok.as_str(), "glpat-corp-test-token");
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
}
