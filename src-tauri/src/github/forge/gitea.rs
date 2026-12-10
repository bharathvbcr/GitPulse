//! Gitea & Forgejo (including Codeberg) REST v1 provider.
//!
//! Uses SSRF-validated HTTPS endpoints (`https://<host>/api/v1/...`), OS Keychain
//! (`com.gitpulse.desktop.forge.gitea` / `com.gitpulse.desktop.forge.forgejo`)
//! with `GITEA_TOKEN` / `FORGEJO_TOKEN` / `CODEBERG_TOKEN` environment fallback,
//! and bounded HTTP responses (`MAX_FORGE_RESPONSE_BYTES`, `FORGE_REQUEST_TIMEOUT`).

use super::{
    accounts, forge_http_request, forge_http_request_with_accept, lookup_forge_token,
    normalize_forge_host, validate_https_api_base, ForgeCapabilities, ForgeIssue, ForgeKind,
    ForgeNoteReceipt, ForgePipelineRun, ForgeProvider, ForgePullRequest, ForgeRepoRef,
};
use crate::github::{
    parse_pr_diff, PrMergeMethod, PrReviewVerdict, PullRequestDetail, PullRequestDiff,
    PR_BODY_DISPLAY_BYTES,
};
use crate::ipc_error::CommandError;
use http::Method;
use serde::Deserialize;
use url::Url;

pub const GITEA_KEYCHAIN_SERVICE: &str = "com.gitpulse.desktop.forge.gitea";
pub const FORGEJO_KEYCHAIN_SERVICE: &str = "com.gitpulse.desktop.forge.forgejo";
const GITEA_TOKEN_ENVS: &[&str] = &["GITEA_TOKEN"];
const FORGEJO_TOKEN_ENVS: &[&str] = &["FORGEJO_TOKEN", "CODEBERG_TOKEN", "GITEA_TOKEN"];

/// Unified Gitea / Forgejo REST v1 [`ForgeProvider`] implementation.
#[derive(Debug, Clone)]
pub struct GiteaForgejoProvider {
    kind: ForgeKind,
}

impl GiteaForgejoProvider {
    pub fn gitea() -> Self {
        Self {
            kind: ForgeKind::Gitea,
        }
    }

    pub fn forgejo() -> Self {
        Self {
            kind: ForgeKind::Forgejo,
        }
    }

    pub fn repo_endpoint(repo: &ForgeRepoRef, suffix: &str) -> Result<Url, CommandError> {
        let raw = format!(
            "https://{}/api/v1/repos/{}/{}/{suffix}",
            repo.host, repo.owner, repo.name
        );
        validate_https_api_base(&raw)
    }

    pub fn user_endpoint(host: &str) -> Result<Url, CommandError> {
        let raw = format!("https://{host}/api/v1/user");
        validate_https_api_base(&raw)
    }

    /// Ambient `*_TOKEN` environment variables are only sent to the canonical public
    /// instance for this kind or to a host the person registered in Accounts & Forges,
    /// never to an arbitrary `gitea.*` / `forgejo.*` host inferred from a remote URL.
    fn is_trusted_ambient_host(&self, normalized_host: &str) -> bool {
        let canonical = match self.kind {
            ForgeKind::Forgejo => normalized_host == "codeberg.org",
            _ => normalized_host == "gitea.com" || normalized_host.ends_with(".gitea.com"),
        };
        canonical
            || accounts::configured_custom_forge_hosts().iter().any(|cfg| {
                cfg.kind == self.kind && normalize_forge_host(&cfg.host) == normalized_host
            })
    }

    fn auth_header_value(&self, host: &str) -> Option<zeroize::Zeroizing<String>> {
        let (service, envs) = match self.kind {
            ForgeKind::Forgejo => (FORGEJO_KEYCHAIN_SERVICE, FORGEJO_TOKEN_ENVS),
            _ => (GITEA_KEYCHAIN_SERVICE, GITEA_TOKEN_ENVS),
        };
        let normalized = normalize_forge_host(host);
        let allow_env_fallback = self.is_trusted_ambient_host(&normalized);
        lookup_forge_token(service, &normalized, envs, allow_env_fallback)
            .map(|tok| zeroize::Zeroizing::new(format!("token {}", tok.as_str())))
    }

    fn get_json(&self, repo: &ForgeRepoRef, suffix: &str) -> Result<Vec<u8>, CommandError> {
        let url = Self::repo_endpoint(repo, suffix)?;
        let auth = self.auth_header_value(&repo.host);
        let mut headers = Vec::new();
        if let Some(ref val) = auth {
            headers.push(("Authorization", val.as_str(), true));
        }
        let resp = forge_http_request(Method::GET, url, &headers, None)?;
        if resp.status == 401 || resp.status == 403 {
            return Err(CommandError::from(format!(
                "{} authentication required for {} (HTTP {}). Save a token in Accounts & Forges.",
                self.kind.label(),
                repo.host,
                resp.status
            )));
        }
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "{} API returned HTTP {} for {}",
                self.kind.label(),
                resp.status,
                repo.full_path
            )));
        }
        Ok(resp.body)
    }

    fn require_auth(
        &self,
        host: &str,
        action: &str,
    ) -> Result<zeroize::Zeroizing<String>, CommandError> {
        self.auth_header_value(host).ok_or_else(|| {
            CommandError::from(format!(
                "{action} on {} ({}) requires a token in Accounts & Forges.",
                host,
                self.kind.label()
            ))
        })
    }
}

impl ForgeProvider for GiteaForgejoProvider {
    fn kind(&self) -> ForgeKind {
        self.kind
    }

    fn capabilities(&self) -> ForgeCapabilities {
        ForgeCapabilities {
            diffs: true,
            approvals: true,
            merges: true,
            pipelines: true,
            releases: false,
            comments: true,
            checkout: true,
        }
    }

    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<Vec<ForgePullRequest>, CommandError> {
        let body = self.get_json(repo, "pulls?state=open&limit=30")?;
        parse_gitea_prs(&body)
    }

    fn get_pull_request_detail(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDetail, CommandError> {
        let body = self.get_json(repo, &format!("pulls/{number}"))?;
        parse_gitea_pr_detail(&body)
    }

    fn get_pull_request_diff(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDiff, CommandError> {
        let url = Self::repo_endpoint(repo, &format!("pulls/{number}.diff"))?;
        let auth = self.auth_header_value(&repo.host);
        let mut headers = Vec::new();
        if let Some(ref val) = auth {
            headers.push(("Authorization", val.as_str(), true));
        }
        let resp = forge_http_request_with_accept(Method::GET, url, "text/plain", &headers, None)?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "{} diff request returned HTTP {} for #{}",
                self.kind.label(),
                resp.status,
                number
            )));
        }
        let patch = String::from_utf8_lossy(&resp.body);
        Ok(parse_pr_diff(number, &patch))
    }

    fn list_pipelines(&self, repo: &ForgeRepoRef) -> Result<Vec<ForgePipelineRun>, CommandError> {
        let url = Self::repo_endpoint(repo, "actions/runs?limit=20")?;
        let auth = self.auth_header_value(&repo.host);
        let mut headers = Vec::new();
        if let Some(ref val) = auth {
            headers.push(("Authorization", val.as_str(), true));
        }
        let resp = forge_http_request(Method::GET, url, &headers, None)?;
        if resp.status == 404 {
            // Actions may be disabled on the instance; treat as no pipelines rather than fatal error.
            return Ok(Vec::new());
        }
        if resp.status == 401 || resp.status == 403 {
            return Err(CommandError::from(format!(
                "{} authentication required for {} (HTTP {}).",
                self.kind.label(),
                repo.host,
                resp.status
            )));
        }
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "{} actions API returned HTTP {} for {}",
                self.kind.label(),
                resp.status,
                repo.full_path
            )));
        }
        parse_gitea_action_runs(&resp.body)
    }

    fn list_issues(&self, repo: &ForgeRepoRef) -> Result<Vec<ForgeIssue>, CommandError> {
        let body = self.get_json(repo, "issues?state=open&type=issues&limit=30")?;
        parse_gitea_issues(&body)
    }

    fn post_note(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        body: &str,
    ) -> Result<ForgeNoteReceipt, CommandError> {
        let trimmed = body.trim();
        if trimmed.is_empty() {
            return Err(CommandError::from("Comment body cannot be empty"));
        }
        let auth = self.require_auth(&repo.host, "Posting a comment")?;
        let url = Self::repo_endpoint(repo, &format!("issues/{pr_number}/comments"))?;
        let payload = serde_json::json!({ "body": trimmed });
        let headers = [("Authorization", auth.as_str(), true)];
        let resp = forge_http_request(Method::POST, url, &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "{} comment post failed with HTTP {}",
                self.kind.label(),
                resp.status
            )));
        }
        parse_gitea_comment(&resp.body)
    }

    fn submit_review(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        verdict: PrReviewVerdict,
        body: &str,
    ) -> Result<String, CommandError> {
        let auth = self.require_auth(&repo.host, "Submitting a review")?;
        let event = match verdict {
            PrReviewVerdict::Approve => "APPROVED",
            PrReviewVerdict::RequestChanges => "REQUEST_CHANGES",
            PrReviewVerdict::Comment => "COMMENT",
        };
        let trimmed = body.trim();
        if matches!(
            verdict,
            PrReviewVerdict::Comment | PrReviewVerdict::RequestChanges
        ) && trimmed.is_empty()
        {
            return Err(CommandError::from("Review comment body cannot be empty"));
        }
        let url = Self::repo_endpoint(repo, &format!("pulls/{pr_number}/reviews"))?;
        let payload = serde_json::json!({
            "body": trimmed,
            "event": event,
        });
        let headers = [("Authorization", auth.as_str(), true)];
        let resp = forge_http_request(Method::POST, url, &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "{} review submission failed with HTTP {}",
                self.kind.label(),
                resp.status
            )));
        }
        Ok(format!(
            "Submitted {} review on #{} ({})",
            event.to_ascii_lowercase(),
            pr_number,
            self.kind.label()
        ))
    }

    fn merge_pull_request(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        method: PrMergeMethod,
        delete_branch: bool,
        head_oid: &str,
    ) -> Result<String, CommandError> {
        let auth = self.require_auth(&repo.host, "Merging a pull request")?;
        let do_method = match method {
            PrMergeMethod::Merge => "merge",
            PrMergeMethod::Squash => "squash",
            PrMergeMethod::Rebase => "rebase",
        };
        let url = Self::repo_endpoint(repo, &format!("pulls/{pr_number}/merge"))?;
        let mut payload = serde_json::json!({
            "Do": do_method,
            "delete_branch_after_merge": delete_branch,
        });
        if !head_oid.trim().is_empty() {
            payload["head_commit_id"] = serde_json::Value::String(head_oid.trim().to_string());
        }
        let headers = [("Authorization", auth.as_str(), true)];
        let resp = forge_http_request(Method::POST, url, &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "{} merge failed with HTTP {}",
                self.kind.label(),
                resp.status
            )));
        }
        Ok(format!(
            "Merged #{} via {} on {}",
            pr_number,
            do_method,
            self.kind.label()
        ))
    }

    fn verify_auth(&self, host: &str) -> Result<Option<String>, CommandError> {
        let auth = self.require_auth(host, "Testing authentication")?;
        let url = Self::user_endpoint(host)?;
        let headers = [("Authorization", auth.as_str(), true)];
        let resp = forge_http_request(Method::GET, url, &headers, None)?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "{} authentication failed on {} (HTTP {})",
                self.kind.label(),
                host,
                resp.status
            )));
        }
        let user: GiteaUser = serde_json::from_slice(&resp.body)
            .map_err(|e| CommandError::from(format!("Invalid user response: {e}")))?;
        Ok(if user.login.is_empty() {
            None
        } else {
            Some(user.login)
        })
    }
}

#[derive(Debug, Deserialize)]
struct GiteaUser {
    #[serde(default)]
    login: String,
}

#[derive(Debug, Deserialize)]
struct GiteaBranchRef {
    #[serde(rename = "ref", default)]
    git_ref: String,
    #[serde(default)]
    sha: String,
}

#[derive(Debug, Deserialize)]
struct GiteaLabel {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct GiteaPrRaw {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    mergeable: bool,
    #[serde(default)]
    additions: u64,
    #[serde(default)]
    deletions: u64,
    #[serde(default)]
    changed_files: u64,
    #[serde(default)]
    head: Option<GiteaBranchRef>,
    #[serde(default)]
    base: Option<GiteaBranchRef>,
    #[serde(default)]
    user: Option<GiteaUser>,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
}

#[derive(Debug, Deserialize)]
struct GiteaIssueRaw {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    labels: Vec<GiteaLabel>,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    user: Option<GiteaUser>,
}

#[derive(Debug, Deserialize)]
struct GiteaCommentRaw {
    id: u64,
    #[serde(default)]
    body: String,
    #[serde(default)]
    html_url: String,
}

#[derive(Debug, Deserialize)]
struct GiteaActionRunsEnvelope {
    #[serde(default)]
    workflow_runs: Vec<GiteaActionRunRaw>,
}

#[derive(Debug, Deserialize)]
struct GiteaActionRunRaw {
    id: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    display_title: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    conclusion: String,
    #[serde(default)]
    head_branch: String,
    #[serde(default)]
    head_sha: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
}

pub fn parse_gitea_prs(bytes: &[u8]) -> Result<Vec<ForgePullRequest>, CommandError> {
    let raw: Vec<GiteaPrRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Gitea/Forgejo PR JSON: {e}")))?;
    Ok(raw
        .into_iter()
        .map(|pr| ForgePullRequest {
            number: pr.number,
            title: pr.title,
            state: pr.state.to_ascii_uppercase(),
            head_ref: pr.head.map(|h| h.git_ref).unwrap_or_default(),
            base_ref: pr.base.map(|b| b.git_ref).unwrap_or_default(),
            url: pr.html_url,
            is_draft: pr.draft,
            ci_status: String::new(),
            created_at: pr.created_at,
            updated_at: pr.updated_at,
            author: pr.user.map(|u| u.login).unwrap_or_default(),
            review_decision: String::new(),
            first_review_at: String::new(),
        })
        .collect())
}

pub fn parse_gitea_pr_detail(bytes: &[u8]) -> Result<PullRequestDetail, CommandError> {
    let pr: GiteaPrRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Gitea/Forgejo PR detail JSON: {e}")))?;
    let body_truncated = pr.body.len() > PR_BODY_DISPLAY_BYTES;
    let body = if body_truncated {
        let mut cut = PR_BODY_DISPLAY_BYTES;
        while !pr.body.is_char_boundary(cut) {
            cut -= 1;
        }
        pr.body[..cut].to_string()
    } else {
        pr.body
    };
    let head_ref = pr
        .head
        .as_ref()
        .map(|h| h.git_ref.clone())
        .unwrap_or_default();
    let head_oid = pr.head.as_ref().map(|h| h.sha.clone()).unwrap_or_default();
    let base_ref = pr.base.map(|b| b.git_ref).unwrap_or_default();
    Ok(PullRequestDetail {
        number: pr.number,
        title: pr.title,
        state: pr.state.to_ascii_uppercase(),
        url: pr.html_url,
        is_draft: pr.draft,
        author: pr.user.map(|u| u.login).unwrap_or_default(),
        head_ref,
        base_ref,
        head_oid,
        body,
        body_truncated,
        additions: pr.additions,
        deletions: pr.deletions,
        changed_files: pr.changed_files,
        mergeable: if pr.mergeable {
            "MERGEABLE".to_string()
        } else {
            "UNKNOWN".to_string()
        },
        merge_state: if pr.mergeable {
            "CLEAN".to_string()
        } else {
            "UNKNOWN".to_string()
        },
        review_decision: String::new(),
        ci_status: String::new(),
        commits: Vec::new(),
        checks: Vec::new(),
        checks_truncated: false,
        comments: Vec::new(),
        comments_truncated: false,
        reviews: Vec::new(),
        reviews_truncated: false,
    })
}

pub fn parse_gitea_issues(bytes: &[u8]) -> Result<Vec<ForgeIssue>, CommandError> {
    let raw: Vec<GiteaIssueRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Gitea/Forgejo issue JSON: {e}")))?;
    Ok(raw
        .into_iter()
        .map(|issue| ForgeIssue {
            number: issue.number,
            title: issue.title,
            state: issue.state.to_ascii_uppercase(),
            url: issue.html_url,
            labels: issue
                .labels
                .into_iter()
                .map(|l| l.name)
                .filter(|n| !n.is_empty())
                .collect(),
            updated_at: issue.updated_at,
            author: issue.user.map(|u| u.login).unwrap_or_default(),
        })
        .collect())
}

pub fn parse_gitea_comment(bytes: &[u8]) -> Result<ForgeNoteReceipt, CommandError> {
    let raw: GiteaCommentRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Gitea/Forgejo comment JSON: {e}")))?;
    Ok(ForgeNoteReceipt {
        id: raw.id.to_string(),
        url: if raw.html_url.is_empty() {
            None
        } else {
            Some(raw.html_url)
        },
        body: raw.body,
    })
}

pub fn parse_gitea_action_runs(bytes: &[u8]) -> Result<Vec<ForgePipelineRun>, CommandError> {
    let env: GiteaActionRunsEnvelope = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Gitea/Forgejo actions JSON: {e}")))?;
    Ok(env
        .workflow_runs
        .into_iter()
        .map(|r| {
            let name = if !r.display_title.is_empty() {
                r.display_title
            } else if !r.title.is_empty() {
                r.title
            } else {
                format!("Run #{}", r.id)
            };
            let (status, conclusion) = map_gitea_run_status(&r.status, &r.conclusion);
            ForgePipelineRun {
                id: r.id,
                name,
                status: status.to_string(),
                conclusion: conclusion.to_string(),
                branch: r.head_branch,
                sha: r.head_sha,
                url: r.html_url,
                created_at: r.created_at,
                updated_at: r.updated_at,
            }
        })
        .collect())
}

fn map_gitea_run_status(status: &str, conclusion: &str) -> (&'static str, &'static str) {
    let s = status.to_ascii_lowercase();
    let c = conclusion.to_ascii_lowercase();
    match (s.as_str(), c.as_str()) {
        ("success", _) | ("completed", "success") => ("completed", "success"),
        ("failure", _) | ("completed", "failure") => ("completed", "failure"),
        ("cancelled" | "canceled", _) | ("completed", "cancelled" | "canceled") => {
            ("completed", "cancelled")
        }
        ("skipped", _) | ("completed", "skipped") => ("completed", "skipped"),
        ("running" | "in_progress", _) => ("in_progress", ""),
        ("waiting" | "queued" | "pending", _) => ("queued", ""),
        _ => ("completed", "neutral"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_ssrf_safe_gitea_and_forgejo_endpoints() {
        let repo = ForgeRepoRef {
            kind: ForgeKind::Forgejo,
            host: "codeberg.org".to_string(),
            owner: "acme".to_string(),
            name: "engine".to_string(),
            full_path: "acme/engine".to_string(),
        };
        let url = GiteaForgejoProvider::repo_endpoint(&repo, "pulls?state=open").unwrap();
        assert_eq!(
            url.as_str(),
            "https://codeberg.org/api/v1/repos/acme/engine/pulls?state=open"
        );

        let ssrf_repo = ForgeRepoRef {
            host: "127.0.0.1".to_string(),
            ..repo
        };
        assert!(GiteaForgejoProvider::repo_endpoint(&ssrf_repo, "pulls").is_err());
    }

    #[test]
    fn parses_gitea_prs_detail_issues_comments_and_action_runs() {
        let prs = parse_gitea_prs(
            br#"[{
                "number": 18,
                "title": "Add Forgejo support",
                "state": "open",
                "html_url": "https://codeberg.org/acme/engine/pulls/18",
                "draft": false,
                "head": {"ref": "feat/forgejo", "sha": "abc12345"},
                "base": {"ref": "main", "sha": "def67890"},
                "user": {"login": "ada"},
                "created_at": "2026-03-01T10:00:00Z",
                "updated_at": "2026-03-01T12:00:00Z"
            }]"#,
        )
        .unwrap();
        assert_eq!(prs.len(), 1);
        assert_eq!(prs[0].number, 18);
        assert_eq!(prs[0].state, "OPEN");
        assert_eq!(prs[0].head_ref, "feat/forgejo");
        assert_eq!(prs[0].author, "ada");

        let detail = parse_gitea_pr_detail(
            br#"{
                "number": 18,
                "title": "Add Forgejo support",
                "state": "open",
                "body": "Implements REST v1 provider.",
                "html_url": "https://codeberg.org/acme/engine/pulls/18",
                "draft": false,
                "mergeable": true,
                "additions": 120,
                "deletions": 14,
                "changed_files": 4,
                "head": {"ref": "feat/forgejo", "sha": "abc12345"},
                "base": {"ref": "main", "sha": "def67890"},
                "user": {"login": "ada"}
            }"#,
        )
        .unwrap();
        assert_eq!(detail.head_oid, "abc12345");
        assert_eq!(detail.additions, 120);
        assert_eq!(detail.mergeable, "MERGEABLE");

        let issues = parse_gitea_issues(
            br#"[{"number": 3, "title": "Webhook HMAC", "state": "open", "html_url": "https://codeberg.org/acme/engine/issues/3", "labels": [{"name": "security"}], "updated_at": "2026-03-01T11:00:00Z", "user": {"login": "grace"}}]"#,
        )
        .unwrap();
        assert_eq!(issues[0].labels, vec!["security"]);

        let runs = parse_gitea_action_runs(
            br#"{"workflow_runs": [{"id": 401, "display_title": "CI", "status": "completed", "conclusion": "success", "head_branch": "main", "head_sha": "abc12345", "html_url": "https://codeberg.org/acme/engine/actions/runs/401", "created_at": "2026-03-01T10:00:00Z", "updated_at": "2026-03-01T10:02:00Z"}]}"#,
        )
        .unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, "completed");
        assert_eq!(runs[0].conclusion, "success");

        let comment = parse_gitea_comment(
            br#"{"id": 91, "body": "Ship it", "html_url": "https://codeberg.org/acme/engine/issues/18#issuecomment-91"}"#,
        )
        .unwrap();
        assert_eq!(comment.id, "91");
        assert_eq!(comment.body, "Ship it");
    }
}
