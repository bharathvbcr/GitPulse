//! Bitbucket 2.0 REST provider (Pull Requests, Diffstat, Comments, Issues, Pipelines).
//!
//! Uses SSRF-validated `https://api.bitbucket.org/2.0` endpoints and OS Keychain
//! (`com.gitpulse.desktop.forge.bitbucket`) with `BITBUCKET_TOKEN` / `BITBUCKET_APP_PASSWORD` fallback.

use super::{
    forge_http_request, lookup_forge_token, validate_https_api_base, ForgeIssue, ForgeKind,
    ForgeNoteReceipt, ForgePipelineRun, ForgeProvider, ForgePullRequest, ForgeRepoRef,
};
use crate::ipc_error::CommandError;
use base64::Engine;
use http::Method;
use serde::{Deserialize, Serialize};
use url::Url;

pub const BITBUCKET_KEYCHAIN_SERVICE: &str = "com.gitpulse.desktop.forge.bitbucket";
const BITBUCKET_TOKEN_ENVS: &[&str] = &["BITBUCKET_TOKEN", "BITBUCKET_APP_PASSWORD"];

/// One file entry from Bitbucket's `GET /pullrequests/{id}/diffstat` endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BitbucketDiffStatEntry {
    pub path: String,
    pub status: String,
    pub lines_added: u64,
    pub lines_removed: u64,
}

/// Receipt returned by Bitbucket's `POST /pullrequests/{id}/approve` endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BitbucketApprovalReceipt {
    pub approved: bool,
    pub user: String,
    pub role: String,
    pub state: String,
}

/// Receipt returned by Bitbucket's `POST /pullrequests/{id}/merge` endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BitbucketMergeReceipt {
    pub id: u64,
    pub state: String,
    pub title: String,
    pub merge_commit_hash: String,
    pub url: Option<String>,
}

/// Bitbucket 2.0 REST [`ForgeProvider`] implementation.
#[derive(Debug, Default, Clone)]
pub struct BitbucketProvider;

impl BitbucketProvider {
    pub fn new() -> Self {
        Self
    }

    pub fn repo_endpoint(repo: &ForgeRepoRef, suffix: &str) -> Result<Url, CommandError> {
        let raw = format!(
            "https://api.bitbucket.org/2.0/repositories/{}/{}/{suffix}",
            repo.owner, repo.name
        );
        validate_https_api_base(&raw)
    }

    /// Formats either `Bearer <token>` or `Basic <base64(user:app_password)>` when the stored
    /// credential is in `username:app_password` form.
    fn auth_header_value(host: &str) -> Option<String> {
        let raw = lookup_forge_token(BITBUCKET_KEYCHAIN_SERVICE, host, BITBUCKET_TOKEN_ENVS)?;
        if raw.contains(':') {
            let encoded = base64::engine::general_purpose::STANDARD.encode(raw.as_bytes());
            Some(format!("Basic {encoded}"))
        } else {
            Some(format!("Bearer {}", raw.as_str()))
        }
    }

    fn get_json(&self, repo: &ForgeRepoRef, suffix: &str) -> Result<Vec<u8>, CommandError> {
        let url = Self::repo_endpoint(repo, suffix)?;
        let auth = Self::auth_header_value(&repo.host);
        let mut headers = Vec::new();
        if let Some(ref value) = auth {
            headers.push(("Authorization", value.as_str(), true));
        }
        let resp = forge_http_request(Method::GET, url, &headers, None)?;
        if resp.status == 401 || resp.status == 403 {
            return Err(CommandError::from(format!(
                "Bitbucket authentication required for {} (HTTP {}). Store a token in Keychain or set BITBUCKET_TOKEN.",
                repo.slug(),
                resp.status
            )));
        }
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "Bitbucket API returned HTTP {} for {}",
                resp.status,
                repo.slug()
            )));
        }
        Ok(resp.body)
    }

    /// Fetches per-file diffstat for a Bitbucket pull request.
    pub fn fetch_pr_diffstat(
        &self,
        repo: &ForgeRepoRef,
        pr_id: u64,
    ) -> Result<Vec<BitbucketDiffStatEntry>, CommandError> {
        if pr_id == 0 {
            return Err(CommandError::from("Invalid Bitbucket pull request number"));
        }
        let body = self.get_json(repo, &format!("pullrequests/{pr_id}/diffstat?pagelen=100"))?;
        parse_bitbucket_diffstat(&body)
    }

    /// Fetches the unified diff patch for a Bitbucket pull request (`GET /pullrequests/{id}/diff`).
    pub fn fetch_pr_diff(
        &self,
        repo: &ForgeRepoRef,
        pr_id: u64,
    ) -> Result<crate::github::PullRequestDiff, CommandError> {
        if pr_id == 0 {
            return Err(CommandError::from("Invalid Bitbucket pull request number"));
        }
        let url = Self::repo_endpoint(repo, &format!("pullrequests/{pr_id}/diff"))?;
        let auth = Self::auth_header_value(&repo.host);
        let mut headers = vec![("Accept", "text/plain", false)];
        if let Some(ref value) = auth {
            headers.push(("Authorization", value.as_str(), true));
        }
        let resp = forge_http_request(Method::GET, url, &headers, None)?;
        if resp.status == 401 || resp.status == 403 {
            return Err(CommandError::from(format!(
                "Bitbucket authentication required for {} (HTTP {}). Store a token in Keychain or set BITBUCKET_TOKEN.",
                repo.slug(),
                resp.status
            )));
        }
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "Bitbucket diff request failed with HTTP {} for {}",
                resp.status,
                repo.slug()
            )));
        }
        let raw = String::from_utf8_lossy(&resp.body);
        Ok(crate::github::parse_pr_diff(pr_id, &raw))
    }

    /// Approves a Bitbucket pull request (`POST /pullrequests/{id}/approve`).
    pub fn approve_pr(
        &self,
        repo: &ForgeRepoRef,
        pr_id: u64,
    ) -> Result<BitbucketApprovalReceipt, CommandError> {
        if pr_id == 0 {
            return Err(CommandError::from("Invalid Bitbucket pull request number"));
        }
        let auth = Self::auth_header_value(&repo.host).ok_or_else(|| {
            CommandError::from(
                "Approving a Bitbucket pull request requires a token in Keychain or BITBUCKET_TOKEN",
            )
        })?;
        let url = Self::repo_endpoint(repo, &format!("pullrequests/{pr_id}/approve"))?;
        let headers = [("Authorization", auth.as_str(), true)];
        let resp = forge_http_request(Method::POST, url, &headers, None)?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "Bitbucket PR approval failed with HTTP {}",
                resp.status
            )));
        }
        parse_bitbucket_approval(&resp.body)
    }

    /// Merges a Bitbucket pull request (`POST /pullrequests/{id}/merge`).
    pub fn merge_pr(
        &self,
        repo: &ForgeRepoRef,
        pr_id: u64,
        merge_strategy: Option<&str>,
        close_source_branch: bool,
        message: Option<&str>,
    ) -> Result<BitbucketMergeReceipt, CommandError> {
        if pr_id == 0 {
            return Err(CommandError::from("Invalid Bitbucket pull request number"));
        }
        let strategy = match merge_strategy.map(str::trim).filter(|s| !s.is_empty()) {
            None => None,
            Some(s @ ("merge_commit" | "squash" | "fast_forward")) => Some(s),
            Some(other) => {
                return Err(CommandError::from(format!(
                    "Unsupported Bitbucket merge strategy '{other}'"
                )));
            }
        };
        let auth = Self::auth_header_value(&repo.host).ok_or_else(|| {
            CommandError::from(
                "Merging a Bitbucket pull request requires a token in Keychain or BITBUCKET_TOKEN",
            )
        })?;
        let url = Self::repo_endpoint(repo, &format!("pullrequests/{pr_id}/merge"))?;
        let mut payload = serde_json::Map::new();
        payload.insert(
            "type".to_string(),
            serde_json::Value::String("pullrequest".to_string()),
        );
        payload.insert(
            "close_source_branch".to_string(),
            serde_json::Value::Bool(close_source_branch),
        );
        if let Some(s) = strategy {
            payload.insert(
                "merge_strategy".to_string(),
                serde_json::Value::String(s.to_string()),
            );
        }
        if let Some(msg) = message.map(str::trim).filter(|m| !m.is_empty()) {
            payload.insert(
                "message".to_string(),
                serde_json::Value::String(msg.to_string()),
            );
        }
        let body_val = serde_json::Value::Object(payload);
        let headers = [("Authorization", auth.as_str(), true)];
        let resp = forge_http_request(Method::POST, url, &headers, Some(&body_val))?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "Bitbucket PR merge failed with HTTP {}",
                resp.status
            )));
        }
        parse_bitbucket_merge(&resp.body)
    }
}

impl ForgeProvider for BitbucketProvider {
    fn kind(&self) -> ForgeKind {
        ForgeKind::Bitbucket
    }

    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<Vec<ForgePullRequest>, CommandError> {
        let body = self.get_json(repo, "pullrequests?state=OPEN&pagelen=30")?;
        parse_bitbucket_prs(&body)
    }

    fn list_pipelines(&self, repo: &ForgeRepoRef) -> Result<Vec<ForgePipelineRun>, CommandError> {
        let body = self.get_json(repo, "pipelines/?pagelen=20&sort=-created_on")?;
        parse_bitbucket_pipelines(&body)
    }

    fn list_issues(&self, repo: &ForgeRepoRef) -> Result<Vec<ForgeIssue>, CommandError> {
        let body = self.get_json(repo, "issues?pagelen=30")?;
        parse_bitbucket_issues(&body)
    }

    fn post_note(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        body: &str,
    ) -> Result<ForgeNoteReceipt, CommandError> {
        let trimmed = body.trim();
        if trimmed.is_empty() {
            return Err(CommandError::from("Bitbucket comment body cannot be empty"));
        }
        let auth = Self::auth_header_value(&repo.host).ok_or_else(|| {
            CommandError::from(
                "Posting a Bitbucket comment requires a token in Keychain or BITBUCKET_TOKEN",
            )
        })?;
        let url = Self::repo_endpoint(repo, &format!("pullrequests/{pr_number}/comments"))?;
        let payload = serde_json::json!({ "content": { "raw": trimmed } });
        let headers = [("Authorization", auth.as_str(), true)];
        let resp = forge_http_request(Method::POST, url, &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "Bitbucket comment post failed with HTTP {}",
                resp.status
            )));
        }
        parse_bitbucket_comment(&resp.body)
    }
}

#[derive(Debug, Deserialize)]
struct BbPage<T> {
    #[serde(default = "Vec::new")]
    values: Vec<T>,
}

#[derive(Debug, Deserialize)]
struct BbHref {
    #[serde(default)]
    href: String,
}

#[derive(Debug, Deserialize)]
struct BbLinks {
    #[serde(default)]
    html: Option<BbHref>,
}

#[derive(Debug, Deserialize)]
struct BbBranch {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct BbEndpoint {
    #[serde(default)]
    branch: Option<BbBranch>,
}

#[derive(Debug, Deserialize)]
struct BbAuthor {
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    nickname: String,
}

#[derive(Debug, Deserialize)]
struct BbPrRaw {
    id: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    source: Option<BbEndpoint>,
    #[serde(default)]
    destination: Option<BbEndpoint>,
    #[serde(default)]
    links: Option<BbLinks>,
    #[serde(default)]
    created_on: String,
    #[serde(default)]
    updated_on: String,
    #[serde(default)]
    author: Option<BbAuthor>,
}

#[derive(Debug, Deserialize)]
struct BbDiffPath {
    #[serde(default)]
    path: String,
}

#[derive(Debug, Deserialize)]
struct BbDiffStatRaw {
    #[serde(default)]
    status: String,
    #[serde(default)]
    lines_added: u64,
    #[serde(default)]
    lines_removed: u64,
    #[serde(default)]
    new: Option<BbDiffPath>,
    #[serde(default)]
    old: Option<BbDiffPath>,
}

#[derive(Debug, Deserialize)]
struct BbIssueRaw {
    id: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    priority: String,
    #[serde(default)]
    links: Option<BbLinks>,
    #[serde(default)]
    updated_on: String,
    #[serde(default)]
    reporter: Option<BbAuthor>,
}

#[derive(Debug, Deserialize)]
struct BbPipelineStateResult {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct BbPipelineState {
    #[serde(default)]
    name: String,
    #[serde(default)]
    result: Option<BbPipelineStateResult>,
}

#[derive(Debug, Deserialize)]
struct BbPipelineCommit {
    #[serde(default)]
    hash: String,
}

#[derive(Debug, Deserialize)]
struct BbPipelineTarget {
    #[serde(default)]
    ref_name: String,
    #[serde(default)]
    commit: Option<BbPipelineCommit>,
}

#[derive(Debug, Deserialize)]
struct BbPipelineRaw {
    #[serde(default)]
    build_number: u64,
    #[serde(default)]
    state: Option<BbPipelineState>,
    #[serde(default)]
    target: Option<BbPipelineTarget>,
    #[serde(default)]
    created_on: String,
    #[serde(default)]
    completed_on: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BbCommentContent {
    #[serde(default)]
    raw: String,
}

#[derive(Debug, Deserialize)]
struct BbCommentRaw {
    id: u64,
    #[serde(default)]
    content: Option<BbCommentContent>,
    #[serde(default)]
    links: Option<BbLinks>,
}

#[derive(Debug, Deserialize)]
struct BbApprovalRaw {
    #[serde(default)]
    approved: bool,
    #[serde(default)]
    role: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    user: Option<BbAuthor>,
}

#[derive(Debug, Deserialize)]
struct BbMergeCommit {
    #[serde(default)]
    hash: String,
}

#[derive(Debug, Deserialize)]
struct BbMergeRaw {
    id: u64,
    #[serde(default)]
    state: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    merge_commit: Option<BbMergeCommit>,
    #[serde(default)]
    links: Option<BbLinks>,
}

pub fn parse_bitbucket_prs(bytes: &[u8]) -> Result<Vec<ForgePullRequest>, CommandError> {
    let page: BbPage<BbPrRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket PR JSON: {e}")))?;
    Ok(page
        .values
        .into_iter()
        .map(|pr| {
            let author = pr
                .author
                .map(|a| {
                    if !a.nickname.is_empty() {
                        a.nickname
                    } else {
                        a.display_name
                    }
                })
                .unwrap_or_default();
            ForgePullRequest {
                number: pr.id,
                title: pr.title,
                state: pr.state.to_ascii_uppercase(),
                head_ref: pr
                    .source
                    .and_then(|s| s.branch)
                    .map(|b| b.name)
                    .unwrap_or_default(),
                base_ref: pr
                    .destination
                    .and_then(|d| d.branch)
                    .map(|b| b.name)
                    .unwrap_or_default(),
                url: pr
                    .links
                    .and_then(|l| l.html)
                    .map(|h| h.href)
                    .unwrap_or_default(),
                is_draft: false,
                ci_status: String::new(),
                created_at: pr.created_on,
                updated_at: pr.updated_on,
                author,
            }
        })
        .collect())
}

pub fn parse_bitbucket_diffstat(bytes: &[u8]) -> Result<Vec<BitbucketDiffStatEntry>, CommandError> {
    let page: BbPage<BbDiffStatRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket diffstat JSON: {e}")))?;
    Ok(page
        .values
        .into_iter()
        .map(|entry| {
            let path = entry
                .new
                .map(|p| p.path)
                .filter(|p| !p.is_empty())
                .or_else(|| entry.old.map(|p| p.path))
                .unwrap_or_default();
            BitbucketDiffStatEntry {
                path,
                status: entry.status,
                lines_added: entry.lines_added,
                lines_removed: entry.lines_removed,
            }
        })
        .collect())
}

pub fn parse_bitbucket_issues(bytes: &[u8]) -> Result<Vec<ForgeIssue>, CommandError> {
    let page: BbPage<BbIssueRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket issues JSON: {e}")))?;
    Ok(page
        .values
        .into_iter()
        .map(|issue| {
            let mut labels = Vec::new();
            if !issue.kind.is_empty() {
                labels.push(issue.kind);
            }
            if !issue.priority.is_empty() {
                labels.push(issue.priority);
            }
            let author = issue
                .reporter
                .map(|r| {
                    if !r.nickname.is_empty() {
                        r.nickname
                    } else {
                        r.display_name
                    }
                })
                .unwrap_or_default();
            ForgeIssue {
                number: issue.id,
                title: issue.title,
                state: issue.state.to_ascii_uppercase(),
                url: issue
                    .links
                    .and_then(|l| l.html)
                    .map(|h| h.href)
                    .unwrap_or_default(),
                labels,
                updated_at: issue.updated_on,
                author,
            }
        })
        .collect())
}

pub fn parse_bitbucket_pipelines(bytes: &[u8]) -> Result<Vec<ForgePipelineRun>, CommandError> {
    let page: BbPage<BbPipelineRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket pipelines JSON: {e}")))?;
    Ok(page
        .values
        .into_iter()
        .map(|p| {
            let state_name = p
                .state
                .as_ref()
                .map(|s| s.name.as_str())
                .unwrap_or("UNKNOWN");
            let result_name = p
                .state
                .as_ref()
                .and_then(|s| s.result.as_ref())
                .map(|r| r.name.as_str())
                .unwrap_or("");
            let (status, conclusion) = match (state_name, result_name) {
                ("COMPLETED", "SUCCESSFUL") => ("completed", "success"),
                ("COMPLETED", "FAILED" | "ERROR") => ("completed", "failure"),
                ("COMPLETED", "STOPPED") => ("completed", "cancelled"),
                ("IN_PROGRESS", _) => ("in_progress", ""),
                ("PENDING", _) => ("queued", ""),
                _ => ("completed", "neutral"),
            };
            ForgePipelineRun {
                id: p.build_number,
                name: format!("Build #{}", p.build_number),
                status: status.to_string(),
                conclusion: conclusion.to_string(),
                branch: p
                    .target
                    .as_ref()
                    .map(|t| t.ref_name.clone())
                    .unwrap_or_default(),
                sha: p
                    .target
                    .and_then(|t| t.commit)
                    .map(|c| c.hash)
                    .unwrap_or_default(),
                url: String::new(),
                created_at: p.created_on.clone(),
                updated_at: p.completed_on.unwrap_or(p.created_on),
            }
        })
        .collect())
}

pub fn parse_bitbucket_comment(bytes: &[u8]) -> Result<ForgeNoteReceipt, CommandError> {
    let raw: BbCommentRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket comment JSON: {e}")))?;
    Ok(ForgeNoteReceipt {
        id: raw.id.to_string(),
        url: raw.links.and_then(|l| l.html).map(|h| h.href),
        body: raw.content.map(|c| c.raw).unwrap_or_default(),
    })
}

pub fn parse_bitbucket_approval(bytes: &[u8]) -> Result<BitbucketApprovalReceipt, CommandError> {
    let raw: BbApprovalRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket approval JSON: {e}")))?;
    let user = raw
        .user
        .map(|u| {
            if !u.nickname.is_empty() {
                u.nickname
            } else {
                u.display_name
            }
        })
        .unwrap_or_default();
    Ok(BitbucketApprovalReceipt {
        approved: raw.approved,
        user,
        role: raw.role,
        state: raw.state,
    })
}

pub fn parse_bitbucket_merge(bytes: &[u8]) -> Result<BitbucketMergeReceipt, CommandError> {
    let raw: BbMergeRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket merge JSON: {e}")))?;
    Ok(BitbucketMergeReceipt {
        id: raw.id,
        state: raw.state.to_ascii_uppercase(),
        title: raw.title,
        merge_commit_hash: raw.merge_commit.map(|c| c.hash).unwrap_or_default(),
        url: raw.links.and_then(|l| l.html).map(|h| h.href),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bitbucket_prs_diffstat_issues_and_comments() {
        let prs = parse_bitbucket_prs(
            br#"{"values":[{
                "id": 12,
                "title": "Add Bitbucket provider",
                "state": "OPEN",
                "source": {"branch": {"name": "feat/bb"}},
                "destination": {"branch": {"name": "main"}},
                "links": {"html": {"href": "https://bitbucket.org/acme/app/pull-requests/12"}},
                "created_on": "2026-02-01T10:00:00Z",
                "updated_on": "2026-02-01T11:00:00Z",
                "author": {"nickname": "linus", "display_name": "Linus"}
            }]}"#,
        )
        .unwrap();
        assert_eq!(prs.len(), 1);
        assert_eq!(prs[0].number, 12);
        assert_eq!(prs[0].head_ref, "feat/bb");
        assert_eq!(prs[0].base_ref, "main");
        assert_eq!(prs[0].author, "linus");

        let diffstat = parse_bitbucket_diffstat(
            br#"{"values":[{"status":"modified","lines_added":14,"lines_removed":3,"new":{"path":"src/lib.rs"}}]}"#,
        )
        .unwrap();
        assert_eq!(diffstat.len(), 1);
        assert_eq!(diffstat[0].path, "src/lib.rs");
        assert_eq!(diffstat[0].lines_added, 14);

        let issues = parse_bitbucket_issues(
            br#"{"values":[{"id":5,"title":"Memory leak","state":"new","kind":"bug","priority":"major","updated_on":"2026-02-02T00:00:00Z","reporter":{"nickname":"ada"}}]}"#,
        )
        .unwrap();
        assert_eq!(issues[0].number, 5);
        assert_eq!(issues[0].labels, vec!["bug", "major"]);

        let comment = parse_bitbucket_comment(
            br#"{"id":77,"content":{"raw":"Looks solid"},"links":{"html":{"href":"https://bitbucket.org/acme/app/pull-requests/12#comment-77"}}}"#,
        )
        .unwrap();
        assert_eq!(comment.id, "77");
        assert_eq!(comment.body, "Looks solid");
    }

    #[test]
    fn parses_bitbucket_approve_and_merge_responses() {
        let approval = parse_bitbucket_approval(
            br#"{"approved":true,"role":"PARTICIPANT","state":"approved","user":{"nickname":"ada","display_name":"Ada Lovelace"}}"#,
        )
        .unwrap();
        assert!(approval.approved);
        assert_eq!(approval.user, "ada");
        assert_eq!(approval.role, "PARTICIPANT");
        assert_eq!(approval.state, "approved");

        let merged = parse_bitbucket_merge(
            br#"{"id":12,"state":"MERGED","title":"Add Bitbucket drawer","merge_commit":{"hash":"deadbeef1234"},"links":{"html":{"href":"https://bitbucket.org/acme/app/pull-requests/12"}}}"#,
        )
        .unwrap();
        assert_eq!(merged.id, 12);
        assert_eq!(merged.state, "MERGED");
        assert_eq!(merged.title, "Add Bitbucket drawer");
        assert_eq!(merged.merge_commit_hash, "deadbeef1234");
        assert_eq!(
            merged.url.as_deref(),
            Some("https://bitbucket.org/acme/app/pull-requests/12")
        );
    }

    #[test]
    fn bitbucket_merge_rejects_invalid_strategy_and_zero_pr_id() {
        let repo = ForgeRepoRef {
            kind: ForgeKind::Bitbucket,
            host: "bitbucket.org".to_string(),
            owner: "acme".to_string(),
            name: "app".to_string(),
            full_path: "acme/app".to_string(),
        };
        let provider = BitbucketProvider::new();
        assert!(provider.fetch_pr_diffstat(&repo, 0).is_err());
        assert!(provider.fetch_pr_diff(&repo, 0).is_err());
        assert!(provider.approve_pr(&repo, 0).is_err());
        assert!(provider
            .merge_pr(&repo, 12, Some("invalid_strategy"), false, None)
            .is_err());
    }
}
