//! Direct HTTPS GitHub provider (GraphQL + REST v3) implementing [`ForgeProvider`].
//!
//! Uses SSRF-validated HTTPS endpoints (`https://api.github.com` for `github.com`,
//! `https://<host>/api/graphql` and `https://<host>/api/v3` for GitHub Enterprise Server)
//! over the shared `reqwest` + relay `rustls` client (`forge_http_request`).
//!
//! Token resolution order:
//! 1. OS Keychain (`com.gitpulse.desktop.forge.github`, account = host)
//! 2. Environment variables (`GITHUB_TOKEN`, `GH_TOKEN`)
//! 3. Cached `gh auth token --hostname <host>` lookup (no per-page `gh` subprocesses).

use super::{
    clamp_page_size, forge_http_request, forge_http_request_with_cap, lookup_forge_token,
    validate_forge_token, validate_https_api_base, BatchedReviewRequest, ForgeBranch, ForgeIssue,
    ForgeKind, ForgeNoteReceipt, ForgePage, ForgePipelineRun, ForgeProvider, ForgePullRequest,
    ForgeRepoRef, ForgeReviewReceipt, ForgeReviewSide, ForgeReviewThread, ForgeReviewThreadComment,
    MAX_FORGE_DIFF_RESPONSE_BYTES,
};
use crate::engine::process::capture_command;
use crate::github::PrReviewVerdict;
use crate::ipc_error::CommandError;
use http::Method;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use url::Url;
use zeroize::Zeroizing;

pub const GITHUB_KEYCHAIN_SERVICE: &str = "com.gitpulse.desktop.forge.github";
const GITHUB_TOKEN_ENVS: &[&str] = &["GITHUB_TOKEN", "GH_TOKEN"];
const GH_TOKEN_CACHE_TTL: Duration = Duration::from_secs(300);
const GH_AUTH_TOKEN_TIMEOUT: Duration = Duration::from_secs(5);

struct CachedToken {
    token: Zeroizing<String>,
    fetched_at: Instant,
}

fn gh_token_cache() -> &'static Mutex<HashMap<String, CachedToken>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CachedToken>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Direct HTTPS GitHub [`ForgeProvider`] implementation (GraphQL + REST v3).
#[derive(Debug, Default, Clone)]
pub struct GitHubHttpsProvider;

impl GitHubHttpsProvider {
    pub fn new() -> Self {
        Self
    }

    /// Builds an SSRF-validated GraphQL endpoint for `github.com` or GitHub Enterprise Server.
    pub fn graphql_endpoint(host: &str) -> Result<Url, CommandError> {
        let lower = host.trim().to_ascii_lowercase();
        let raw = if lower == "github.com" {
            "https://api.github.com/graphql".to_string()
        } else {
            format!("https://{lower}/api/graphql")
        };
        validate_https_api_base(&raw)
    }

    /// Builds an SSRF-validated REST v3 endpoint for a GitHub repository.
    pub fn rest_repo_endpoint(repo: &ForgeRepoRef, suffix: &str) -> Result<Url, CommandError> {
        let lower = repo.host.trim().to_ascii_lowercase();
        let suffix = suffix.trim_start_matches('/');
        let raw = if lower == "github.com" {
            format!(
                "https://api.github.com/repos/{}/{}/{suffix}",
                repo.owner, repo.name
            )
        } else {
            format!(
                "https://{lower}/api/v3/repos/{}/{}/{suffix}",
                repo.owner, repo.name
            )
        };
        validate_https_api_base(&raw)
    }

    /// Resolves a GitHub token from OS Keychain, `GITHUB_TOKEN`/`GH_TOKEN`, or a cached
    /// `gh auth token --hostname <host>` lookup.
    pub fn resolve_token(host: &str) -> Option<Zeroizing<String>> {
        let normalized_host = host.trim().to_ascii_lowercase();
        if let Some(tok) =
            lookup_forge_token(GITHUB_KEYCHAIN_SERVICE, &normalized_host, GITHUB_TOKEN_ENVS)
        {
            return Some(tok);
        }

        if let Ok(guard) = gh_token_cache().lock() {
            if let Some(entry) = guard.get(&normalized_host) {
                if entry.fetched_at.elapsed() < GH_TOKEN_CACHE_TTL {
                    return Some(entry.token.clone());
                }
            }
        }

        let gh_path = crate::engine::process::find_external_tool("gh")?;
        let args = ["auth", "token", "--hostname", normalized_host.as_str()];
        let out = capture_command(&gh_path, &args, None, GH_AUTH_TOKEN_TIMEOUT, &[]).ok()?;
        if !out.success {
            return None;
        }
        let raw = String::from_utf8(out.stdout).ok()?;
        let clean = validate_forge_token(&raw).ok()?.to_string();
        let secret = Zeroizing::new(clean);
        if let Ok(mut guard) = gh_token_cache().lock() {
            guard.insert(
                normalized_host,
                CachedToken {
                    token: secret.clone(),
                    fetched_at: Instant::now(),
                },
            );
        }
        Some(secret)
    }

    /// Clears the in-memory `gh auth token` cache (used by tests or after auth changes).
    #[cfg(test)]
    pub fn clear_token_cache() {
        if let Ok(mut guard) = gh_token_cache().lock() {
            guard.clear();
        }
    }

    fn graphql_request(
        &self,
        repo: &ForgeRepoRef,
        query: &str,
        variables: serde_json::Value,
    ) -> Result<Vec<u8>, CommandError> {
        let token = Self::resolve_token(&repo.host).ok_or_else(|| {
            CommandError::from(format!(
                "GitHub authentication required for {}. Store a token in Keychain, set GITHUB_TOKEN, or sign in with `gh auth login`.",
                repo.host
            ))
        })?;
        let url = Self::graphql_endpoint(&repo.host)?;
        let auth = format!("Bearer {}", token.as_str());
        let headers = [
            ("Authorization", auth.as_str(), true),
            ("X-GitHub-Api-Version", "2022-11-28", false),
        ];
        let payload = serde_json::json!({
            "query": query,
            "variables": variables,
        });
        let resp = forge_http_request(Method::POST, url, &headers, Some(&payload))?;
        if resp.status == 401 || resp.status == 403 {
            return Err(CommandError::from(format!(
                "GitHub authentication failed for {} (HTTP {})",
                repo.host, resp.status
            )));
        }
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "GitHub GraphQL API returned HTTP {} for {}",
                resp.status, repo.full_path
            )));
        }
        Ok(resp.body)
    }

    fn rest_get(
        &self,
        repo: &ForgeRepoRef,
        suffix: &str,
        accept: &str,
        max_bytes: usize,
    ) -> Result<super::ForgeHttpResponse, CommandError> {
        let url = Self::rest_repo_endpoint(repo, suffix)?;
        let token = Self::resolve_token(&repo.host);
        let auth = token.as_ref().map(|t| format!("Bearer {}", t.as_str()));
        let mut headers = vec![
            ("Accept", accept, false),
            ("X-GitHub-Api-Version", "2022-11-28", false),
        ];
        if let Some(ref auth_val) = auth {
            headers.push(("Authorization", auth_val.as_str(), true));
        }
        let resp = forge_http_request_with_cap(Method::GET, url, &headers, None, max_bytes)?;
        if resp.status == 401 || resp.status == 403 {
            return Err(CommandError::from(format!(
                "GitHub authentication required for {} (HTTP {})",
                repo.host, resp.status
            )));
        }
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "GitHub REST API returned HTTP {} for {}",
                resp.status, repo.full_path
            )));
        }
        Ok(resp)
    }

    /// Fetches a pull request unified diff directly over HTTPS using an explicit diff response cap.
    pub fn fetch_pr_diff_https(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        max_bytes: Option<usize>,
    ) -> Result<String, CommandError> {
        if pr_number == 0 {
            return Err(CommandError::from("Invalid pull request number"));
        }
        let cap = max_bytes.unwrap_or(MAX_FORGE_DIFF_RESPONSE_BYTES);
        let resp = self.rest_get(
            repo,
            &format!("pulls/{pr_number}"),
            "application/vnd.github.v3.diff",
            cap,
        )?;
        Ok(String::from_utf8_lossy(&resp.body).into_owned())
    }

    fn fetch_pr_node_id(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
    ) -> Result<String, CommandError> {
        const QUERY: &str = r#"
query($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      id
    }
  }
}
"#;
        let body = self.graphql_request(
            repo,
            QUERY,
            serde_json::json!({
                "owner": repo.owner,
                "name": repo.name,
                "number": pr_number,
            }),
        )?;
        parse_github_pr_node_id(&body)
    }
}

impl ForgeProvider for GitHubHttpsProvider {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitHub
    }

    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
        cursor: Option<&str>,
        per_page: usize,
    ) -> Result<ForgePage<ForgePullRequest>, CommandError> {
        const QUERY: &str = r#"
query($owner: String!, $name: String!, $first: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    pullRequests(states: [OPEN], first: $first, after: $after, orderBy: {field: UPDATED_AT, direction: DESC}) {
      totalCount
      pageInfo {
        hasNextPage
        endCursor
      }
      nodes {
        number
        title
        state
        headRefName
        baseRefName
        url
        isDraft
        createdAt
        updatedAt
        author { login }
        commits(last: 1) {
          nodes {
            commit {
              statusCheckRollup { state }
            }
          }
        }
      }
    }
  }
}
"#;
        let first = clamp_page_size(per_page);
        let body = self.graphql_request(
            repo,
            QUERY,
            serde_json::json!({
                "owner": repo.owner,
                "name": repo.name,
                "first": first,
                "after": cursor,
            }),
        )?;
        parse_github_graphql_prs(&body)
    }

    fn list_pipelines(
        &self,
        repo: &ForgeRepoRef,
        cursor: Option<&str>,
        per_page: usize,
    ) -> Result<ForgePage<ForgePipelineRun>, CommandError> {
        let per_page = clamp_page_size(per_page);
        let page: u64 = cursor
            .and_then(|c| c.trim().parse::<u64>().ok())
            .filter(|p| *p >= 1)
            .unwrap_or(1);
        let resp = self.rest_get(
            repo,
            &format!("actions/runs?per_page={per_page}&page={page}"),
            "application/vnd.github+json",
            super::MAX_FORGE_RESPONSE_BYTES,
        )?;
        parse_github_rest_runs(&resp.body, page, per_page)
    }

    fn list_issues(
        &self,
        repo: &ForgeRepoRef,
        cursor: Option<&str>,
        per_page: usize,
    ) -> Result<ForgePage<ForgeIssue>, CommandError> {
        const QUERY: &str = r#"
query($owner: String!, $name: String!, $first: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    issues(states: [OPEN], first: $first, after: $after, orderBy: {field: UPDATED_AT, direction: DESC}) {
      totalCount
      pageInfo {
        hasNextPage
        endCursor
      }
      nodes {
        number
        title
        state
        url
        updatedAt
        author { login }
        labels(first: 20) {
          nodes { name }
        }
      }
    }
  }
}
"#;
        let first = clamp_page_size(per_page);
        let body = self.graphql_request(
            repo,
            QUERY,
            serde_json::json!({
                "owner": repo.owner,
                "name": repo.name,
                "first": first,
                "after": cursor,
            }),
        )?;
        parse_github_graphql_issues(&body)
    }

    fn list_branches(
        &self,
        repo: &ForgeRepoRef,
        cursor: Option<&str>,
        per_page: usize,
    ) -> Result<ForgePage<ForgeBranch>, CommandError> {
        const QUERY: &str = r#"
query($owner: String!, $name: String!, $first: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    defaultBranchRef { name }
    refs(refPrefix: "refs/heads/", first: $first, after: $after) {
      totalCount
      pageInfo {
        hasNextPage
        endCursor
      }
      nodes {
        name
        target {
          oid
          ... on Commit {
            committedDate
          }
        }
      }
    }
  }
}
"#;
        let first = clamp_page_size(per_page);
        let body = self.graphql_request(
            repo,
            QUERY,
            serde_json::json!({
                "owner": repo.owner,
                "name": repo.name,
                "first": first,
                "after": cursor,
            }),
        )?;
        parse_github_graphql_branches(&body)
    }

    fn post_note(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        body: &str,
    ) -> Result<ForgeNoteReceipt, CommandError> {
        let trimmed = body.trim();
        if trimmed.is_empty() {
            return Err(CommandError::from("GitHub comment body cannot be empty"));
        }
        let token = Self::resolve_token(&repo.host).ok_or_else(|| {
            CommandError::from(format!(
                "Posting a GitHub comment on {} requires a token in Keychain or GITHUB_TOKEN",
                repo.host
            ))
        })?;
        let url = Self::rest_repo_endpoint(repo, &format!("issues/{pr_number}/comments"))?;
        let auth = format!("Bearer {}", token.as_str());
        let headers = [
            ("Authorization", auth.as_str(), true),
            ("Accept", "application/vnd.github+json", false),
            ("X-GitHub-Api-Version", "2022-11-28", false),
        ];
        let payload = serde_json::json!({ "body": trimmed });
        let resp = forge_http_request(Method::POST, url, &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "GitHub comment post failed with HTTP {}",
                resp.status
            )));
        }
        parse_github_rest_comment(&resp.body)
    }

    fn list_review_threads(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
    ) -> Result<Vec<ForgeReviewThread>, CommandError> {
        const QUERY: &str = r#"
query($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      reviewThreads(first: 100) {
        nodes {
          id
          isResolved
          isOutdated
          path
          line
          originalLine
          diffSide
          comments(first: 50) {
            nodes {
              id
              body
              createdAt
              url
              author { login }
            }
          }
        }
      }
    }
  }
}
"#;
        let body = self.graphql_request(
            repo,
            QUERY,
            serde_json::json!({
                "owner": repo.owner,
                "name": repo.name,
                "number": pr_number,
            }),
        )?;
        parse_github_review_threads(&body)
    }

    fn submit_batched_review(
        &self,
        repo: &ForgeRepoRef,
        review: &BatchedReviewRequest,
    ) -> Result<ForgeReviewReceipt, CommandError> {
        if review.pr_number == 0 {
            return Err(CommandError::from("Invalid pull request number"));
        }
        let pr_node_id = self.fetch_pr_node_id(repo, review.pr_number)?;
        let input = build_github_add_review_input(&pr_node_id, review);
        const MUTATION: &str = r#"
mutation($input: AddPullRequestReviewInput!) {
  addPullRequestReview(input: $input) {
    pullRequestReview {
      id
      url
      state
    }
  }
}
"#;
        let body = self.graphql_request(repo, MUTATION, serde_json::json!({ "input": input }))?;
        parse_github_add_review_receipt(&body, review.comments.len())
    }
}

/// Builds the GraphQL `AddPullRequestReviewInput` payload for atomic batched review submission.
pub fn build_github_add_review_input(
    pull_request_id: &str,
    review: &BatchedReviewRequest,
) -> serde_json::Value {
    let event = match review.verdict {
        PrReviewVerdict::Approve => "APPROVE",
        PrReviewVerdict::RequestChanges => "REQUEST_CHANGES",
        PrReviewVerdict::Comment => "COMMENT",
    };
    let threads: Vec<serde_json::Value> = review
        .comments
        .iter()
        .map(|c| {
            let side = match c.side {
                ForgeReviewSide::Left => "LEFT",
                ForgeReviewSide::Right => "RIGHT",
            };
            let mut obj = serde_json::json!({
                "path": c.file_path,
                "line": c.end_line,
                "side": side,
                "body": c.body,
            });
            if let Some(start) = c.start_line.filter(|s| *s > 0 && *s < c.end_line) {
                if let Some(map) = obj.as_object_mut() {
                    map.insert("startLine".to_string(), serde_json::json!(start));
                    map.insert("startSide".to_string(), serde_json::json!(side));
                }
            }
            obj
        })
        .collect();

    let mut input = serde_json::json!({
        "pullRequestId": pull_request_id,
        "event": event,
        "body": review.body,
        "threads": threads,
    });
    if !review.head_oid.trim().is_empty() {
        if let Some(map) = input.as_object_mut() {
            map.insert("commitOID".to_string(), serde_json::json!(review.head_oid));
        }
    }
    input
}

#[derive(Debug, Deserialize)]
struct GqlEnvelope<T> {
    data: Option<T>,
    #[serde(default)]
    errors: Vec<GqlError>,
}

#[derive(Debug, Deserialize)]
struct GqlError {
    #[serde(default)]
    message: String,
}

#[derive(Debug, Deserialize)]
struct GqlPageInfo {
    #[serde(rename = "hasNextPage", default)]
    has_next_page: bool,
    #[serde(rename = "endCursor", default)]
    end_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GqlConnection<T> {
    #[serde(rename = "totalCount", default)]
    total_count: u64,
    #[serde(rename = "pageInfo")]
    page_info: GqlPageInfo,
    #[serde(default = "Vec::new")]
    nodes: Vec<Option<T>>,
}

#[derive(Debug, Deserialize)]
struct GqlAuthor {
    #[serde(default)]
    login: String,
}

#[derive(Debug, Deserialize)]
struct GqlStatusRollup {
    #[serde(default)]
    state: String,
}

#[derive(Debug, Deserialize)]
struct GqlCommitInner {
    #[serde(rename = "statusCheckRollup")]
    status_check_rollup: Option<GqlStatusRollup>,
}

#[derive(Debug, Deserialize)]
struct GqlCommitNode {
    commit: Option<GqlCommitInner>,
}

#[derive(Debug, Deserialize)]
struct GqlCommitsConn {
    #[serde(default)]
    nodes: Vec<Option<GqlCommitNode>>,
}

#[derive(Debug, Deserialize)]
struct GqlPrNode {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(rename = "headRefName", default)]
    head_ref_name: String,
    #[serde(rename = "baseRefName", default)]
    base_ref_name: String,
    #[serde(default)]
    url: String,
    #[serde(rename = "isDraft", default)]
    is_draft: bool,
    #[serde(rename = "createdAt", default)]
    created_at: String,
    #[serde(rename = "updatedAt", default)]
    updated_at: String,
    author: Option<GqlAuthor>,
    commits: Option<GqlCommitsConn>,
}

#[derive(Debug, Deserialize)]
struct GqlPrRepo {
    #[serde(rename = "pullRequests")]
    pull_requests: GqlConnection<GqlPrNode>,
}

#[derive(Debug, Deserialize)]
struct GqlRepoWrapper<T> {
    repository: Option<T>,
}

#[derive(Debug, Deserialize)]
struct GqlLabelNode {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct GqlLabelsConn {
    #[serde(default)]
    nodes: Vec<Option<GqlLabelNode>>,
}

#[derive(Debug, Deserialize)]
struct GqlIssueNode {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    url: String,
    #[serde(rename = "updatedAt", default)]
    updated_at: String,
    author: Option<GqlAuthor>,
    labels: Option<GqlLabelsConn>,
}

#[derive(Debug, Deserialize)]
struct GqlIssuesRepo {
    issues: GqlConnection<GqlIssueNode>,
}

#[derive(Debug, Deserialize)]
struct GqlDefaultBranch {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct GqlRefTarget {
    #[serde(default)]
    oid: String,
    #[serde(rename = "committedDate", default)]
    committed_date: String,
}

#[derive(Debug, Deserialize)]
struct GqlRefNode {
    #[serde(default)]
    name: String,
    target: Option<GqlRefTarget>,
}

#[derive(Debug, Deserialize)]
struct GqlBranchesRepo {
    #[serde(rename = "defaultBranchRef")]
    default_branch_ref: Option<GqlDefaultBranch>,
    refs: GqlConnection<GqlRefNode>,
}

#[derive(Debug, Deserialize)]
struct GqlPrIdNode {
    id: String,
}

#[derive(Debug, Deserialize)]
struct GqlPrIdRepo {
    #[serde(rename = "pullRequest")]
    pull_request: Option<GqlPrIdNode>,
}

#[derive(Debug, Deserialize)]
struct GqlReviewCommentNode {
    id: String,
    #[serde(default)]
    body: String,
    #[serde(rename = "createdAt", default)]
    created_at: String,
    url: Option<String>,
    author: Option<GqlAuthor>,
}

#[derive(Debug, Deserialize)]
struct GqlReviewCommentsConn {
    #[serde(default)]
    nodes: Vec<Option<GqlReviewCommentNode>>,
}

#[derive(Debug, Deserialize)]
struct GqlReviewThreadNode {
    id: String,
    #[serde(rename = "isResolved", default)]
    is_resolved: bool,
    #[serde(rename = "isOutdated", default)]
    is_outdated: bool,
    #[serde(default)]
    path: String,
    line: Option<u32>,
    #[serde(rename = "originalLine")]
    original_line: Option<u32>,
    #[serde(rename = "diffSide", default)]
    diff_side: String,
    comments: Option<GqlReviewCommentsConn>,
}

#[derive(Debug, Deserialize)]
struct GqlReviewThreadsConn {
    #[serde(default)]
    nodes: Vec<Option<GqlReviewThreadNode>>,
}

#[derive(Debug, Deserialize)]
struct GqlPrThreadsNode {
    #[serde(rename = "reviewThreads")]
    review_threads: GqlReviewThreadsConn,
}

#[derive(Debug, Deserialize)]
struct GqlPrThreadsRepo {
    #[serde(rename = "pullRequest")]
    pull_request: Option<GqlPrThreadsNode>,
}

#[derive(Debug, Deserialize)]
struct GqlAddReviewNode {
    id: String,
    url: Option<String>,
    #[serde(default)]
    state: String,
}

#[derive(Debug, Deserialize)]
struct GqlAddReviewPayload {
    #[serde(rename = "pullRequestReview")]
    pull_request_review: Option<GqlAddReviewNode>,
}

#[derive(Debug, Deserialize)]
struct GqlAddReviewData {
    #[serde(rename = "addPullRequestReview")]
    add_pull_request_review: Option<GqlAddReviewPayload>,
}

#[derive(Debug, Deserialize)]
struct GhRestRunsPage {
    #[serde(default)]
    total_count: u64,
    #[serde(default)]
    workflow_runs: Vec<GhRestRunRaw>,
}

#[derive(Debug, Deserialize)]
struct GhRestRunRaw {
    id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    head_branch: Option<String>,
    #[serde(default)]
    head_sha: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
}

#[derive(Debug, Deserialize)]
struct GhRestCommentRaw {
    id: u64,
    html_url: Option<String>,
    #[serde(default)]
    body: String,
}

fn unwrap_gql<T: for<'de> Deserialize<'de>>(
    bytes: &[u8],
    context: &str,
) -> Result<T, CommandError> {
    let env: GqlEnvelope<T> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitHub GraphQL {context} JSON: {e}")))?;
    if !env.errors.is_empty() {
        let joined = env
            .errors
            .iter()
            .map(|e| e.message.as_str())
            .filter(|m| !m.is_empty())
            .collect::<Vec<_>>()
            .join("; ");
        return Err(CommandError::from(format!(
            "GitHub GraphQL {context} error: {joined}"
        )));
    }
    env.data
        .ok_or_else(|| CommandError::from(format!("Missing data in GitHub GraphQL {context}")))
}

pub fn parse_github_graphql_prs(bytes: &[u8]) -> Result<ForgePage<ForgePullRequest>, CommandError> {
    let data: GqlRepoWrapper<GqlPrRepo> = unwrap_gql(bytes, "pull requests")?;
    let conn = data
        .repository
        .ok_or_else(|| CommandError::from("GitHub repository not found"))?
        .pull_requests;
    let items = conn
        .nodes
        .into_iter()
        .flatten()
        .map(|pr| {
            let ci_status = pr
                .commits
                .and_then(|c| c.nodes.into_iter().flatten().next())
                .and_then(|n| n.commit)
                .and_then(|c| c.status_check_rollup)
                .map(|r| r.state.to_ascii_lowercase())
                .unwrap_or_default();
            ForgePullRequest {
                number: pr.number,
                title: pr.title,
                state: pr.state,
                head_ref: pr.head_ref_name,
                base_ref: pr.base_ref_name,
                url: pr.url,
                is_draft: pr.is_draft,
                ci_status,
                created_at: pr.created_at,
                updated_at: pr.updated_at,
                author: pr.author.map(|a| a.login).unwrap_or_default(),
            }
        })
        .collect();
    let has_more = conn.page_info.has_next_page;
    Ok(ForgePage {
        items,
        total_count: Some(conn.total_count),
        next_cursor: if has_more {
            conn.page_info.end_cursor
        } else {
            None
        },
        has_more,
    })
}

pub fn parse_github_graphql_issues(bytes: &[u8]) -> Result<ForgePage<ForgeIssue>, CommandError> {
    let data: GqlRepoWrapper<GqlIssuesRepo> = unwrap_gql(bytes, "issues")?;
    let conn = data
        .repository
        .ok_or_else(|| CommandError::from("GitHub repository not found"))?
        .issues;
    let items = conn
        .nodes
        .into_iter()
        .flatten()
        .map(|issue| ForgeIssue {
            number: issue.number,
            title: issue.title,
            state: issue.state,
            url: issue.url,
            labels: issue
                .labels
                .map(|l| l.nodes.into_iter().flatten().map(|n| n.name).collect())
                .unwrap_or_default(),
            updated_at: issue.updated_at,
            author: issue.author.map(|a| a.login).unwrap_or_default(),
        })
        .collect();
    let has_more = conn.page_info.has_next_page;
    Ok(ForgePage {
        items,
        total_count: Some(conn.total_count),
        next_cursor: if has_more {
            conn.page_info.end_cursor
        } else {
            None
        },
        has_more,
    })
}

pub fn parse_github_graphql_branches(bytes: &[u8]) -> Result<ForgePage<ForgeBranch>, CommandError> {
    let data: GqlRepoWrapper<GqlBranchesRepo> = unwrap_gql(bytes, "branches")?;
    let repo = data
        .repository
        .ok_or_else(|| CommandError::from("GitHub repository not found"))?;
    let default_name = repo.default_branch_ref.map(|d| d.name).unwrap_or_default();
    let conn = repo.refs;
    let items = conn
        .nodes
        .into_iter()
        .flatten()
        .map(|r| {
            let is_default = !default_name.is_empty() && r.name == default_name;
            let (head_oid, updated_at) = match r.target {
                Some(t) => (t.oid, t.committed_date),
                None => (String::new(), String::new()),
            };
            ForgeBranch {
                name: r.name,
                head_oid,
                is_default,
                updated_at,
            }
        })
        .collect();
    let has_more = conn.page_info.has_next_page;
    Ok(ForgePage {
        items,
        total_count: Some(conn.total_count),
        next_cursor: if has_more {
            conn.page_info.end_cursor
        } else {
            None
        },
        has_more,
    })
}

pub fn parse_github_rest_runs(
    bytes: &[u8],
    page: u64,
    per_page: usize,
) -> Result<ForgePage<ForgePipelineRun>, CommandError> {
    let raw: GhRestRunsPage = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitHub Actions runs JSON: {e}")))?;
    let items: Vec<ForgePipelineRun> = raw
        .workflow_runs
        .into_iter()
        .map(|r| ForgePipelineRun {
            id: r.id,
            name: r.name,
            status: r.status,
            conclusion: r.conclusion.unwrap_or_default(),
            branch: r.head_branch.unwrap_or_default(),
            sha: r.head_sha,
            url: r.html_url,
            created_at: r.created_at,
            updated_at: r.updated_at,
        })
        .collect();
    let fetched_so_far = page
        .saturating_sub(1)
        .saturating_mul(per_page as u64)
        .saturating_add(items.len() as u64);
    let has_more = fetched_so_far < raw.total_count && !items.is_empty();
    Ok(ForgePage {
        items,
        total_count: Some(raw.total_count),
        next_cursor: has_more.then(|| page.saturating_add(1).to_string()),
        has_more,
    })
}

pub fn parse_github_rest_comment(bytes: &[u8]) -> Result<ForgeNoteReceipt, CommandError> {
    let raw: GhRestCommentRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitHub comment JSON: {e}")))?;
    Ok(ForgeNoteReceipt {
        id: raw.id.to_string(),
        url: raw.html_url,
        body: raw.body,
    })
}

pub fn parse_github_pr_node_id(bytes: &[u8]) -> Result<String, CommandError> {
    let data: GqlRepoWrapper<GqlPrIdRepo> = unwrap_gql(bytes, "pull request id")?;
    data.repository
        .and_then(|r| r.pull_request)
        .map(|pr| pr.id)
        .ok_or_else(|| CommandError::from("Pull request not found on GitHub"))
}

pub fn parse_github_review_threads(bytes: &[u8]) -> Result<Vec<ForgeReviewThread>, CommandError> {
    let data: GqlRepoWrapper<GqlPrThreadsRepo> = unwrap_gql(bytes, "review threads")?;
    let threads = data
        .repository
        .and_then(|r| r.pull_request)
        .map(|pr| pr.review_threads.nodes)
        .unwrap_or_default();

    Ok(threads
        .into_iter()
        .flatten()
        .map(|t| {
            let side = if t.diff_side.eq_ignore_ascii_case("LEFT") {
                ForgeReviewSide::Left
            } else {
                ForgeReviewSide::Right
            };
            let comments = t
                .comments
                .map(|c| {
                    c.nodes
                        .into_iter()
                        .flatten()
                        .map(|n| ForgeReviewThreadComment {
                            id: n.id,
                            author: n.author.map(|a| a.login).unwrap_or_default(),
                            body: n.body,
                            created_at: n.created_at,
                            url: n.url,
                        })
                        .collect()
                })
                .unwrap_or_default();
            ForgeReviewThread {
                id: t.id,
                file_path: t.path,
                line: t.line,
                original_line: t.original_line,
                side,
                is_resolved: t.is_resolved,
                is_outdated: t.is_outdated,
                comments,
            }
        })
        .collect())
}

pub fn parse_github_add_review_receipt(
    bytes: &[u8],
    submitted_comments: usize,
) -> Result<ForgeReviewReceipt, CommandError> {
    let data: GqlAddReviewData = unwrap_gql(bytes, "addPullRequestReview")?;
    let review = data
        .add_pull_request_review
        .and_then(|p| p.pull_request_review)
        .ok_or_else(|| CommandError::from("GitHub review submission returned no review record"))?;
    Ok(ForgeReviewReceipt {
        review_id: review.id,
        url: review.url,
        submitted_comments,
        state: review.state,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::forge::BatchedReviewComment;

    #[test]
    fn builds_ssrf_safe_github_and_enterprise_endpoints() {
        let gql = GitHubHttpsProvider::graphql_endpoint("github.com").unwrap();
        assert_eq!(gql.as_str(), "https://api.github.com/graphql");

        let ghe = GitHubHttpsProvider::graphql_endpoint("git.corp.example").unwrap();
        assert_eq!(ghe.as_str(), "https://git.corp.example/api/graphql");

        assert!(GitHubHttpsProvider::graphql_endpoint("127.0.0.1").is_err());

        let repo = ForgeRepoRef {
            kind: ForgeKind::GitHub,
            host: "github.com".to_string(),
            owner: "acme".to_string(),
            name: "waylode".to_string(),
            full_path: "acme/waylode".to_string(),
        };
        let rest = GitHubHttpsProvider::rest_repo_endpoint(&repo, "pulls/42").unwrap();
        assert_eq!(
            rest.as_str(),
            "https://api.github.com/repos/acme/waylode/pulls/42"
        );
    }

    #[test]
    fn parses_github_graphql_prs_and_533_branch_total_count_with_cursor() {
        let prs_json = br#"{
            "data": {
                "repository": {
                    "pullRequests": {
                        "totalCount": 142,
                        "pageInfo": { "hasNextPage": true, "endCursor": "Y3Vyc29yOjUw" },
                        "nodes": [{
                            "number": 88,
                            "title": "Unified HTTPS forge engine",
                            "state": "OPEN",
                            "headRefName": "feat/forge",
                            "baseRefName": "main",
                            "url": "https://github.com/acme/waylode/pull/88",
                            "isDraft": false,
                            "createdAt": "2026-12-01T00:00:00Z",
                            "updatedAt": "2026-12-09T00:00:00Z",
                            "author": { "login": "ada" },
                            "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "SUCCESS" } } }] }
                        }]
                    }
                }
            }
        }"#;
        let pr_page = parse_github_graphql_prs(prs_json).unwrap();
        assert_eq!(pr_page.total_count, Some(142));
        assert!(pr_page.has_more);
        assert_eq!(pr_page.next_cursor.as_deref(), Some("Y3Vyc29yOjUw"));
        assert_eq!(pr_page.items.len(), 1);
        assert_eq!(pr_page.items[0].ci_status, "success");

        // Regression test for gp-remote-branch-50-cap: 533 remote branches report total_count=533
        let mut nodes = Vec::new();
        for i in 0..50 {
            nodes.push(serde_json::json!({
                "name": if i == 0 { "main".to_string() } else { format!("feature/branch-{i}") },
                "target": { "oid": format!("{i:040x}"), "committedDate": "2026-12-09T00:00:00Z" }
            }));
        }
        let branches_json = serde_json::to_vec(&serde_json::json!({
            "data": {
                "repository": {
                    "defaultBranchRef": { "name": "main" },
                    "refs": {
                        "totalCount": 533,
                        "pageInfo": { "hasNextPage": true, "endCursor": "cursor-page-2" },
                        "nodes": nodes
                    }
                }
            }
        }))
        .unwrap();
        let branch_page = parse_github_graphql_branches(&branches_json).unwrap();
        assert_eq!(branch_page.total_count, Some(533));
        assert_eq!(branch_page.items.len(), 50);
        assert!(branch_page.items[0].is_default);
        assert!(branch_page.has_more);
        assert_eq!(branch_page.next_cursor.as_deref(), Some("cursor-page-2"));
    }

    #[test]
    fn parses_github_review_threads_and_builds_batched_review_mutation() {
        let threads_json = br#"{
            "data": {
                "repository": {
                    "pullRequest": {
                        "reviewThreads": {
                            "nodes": [{
                                "id": "PRRT_1",
                                "isResolved": false,
                                "isOutdated": false,
                                "path": "src/main.rs",
                                "line": 42,
                                "originalLine": 42,
                                "diffSide": "RIGHT",
                                "comments": {
                                    "nodes": [{
                                        "id": "PRRC_1",
                                        "body": "Consider borrowing here.",
                                        "createdAt": "2026-12-09T10:00:00Z",
                                        "url": "https://github.com/acme/waylode/pull/88#discussion_r1",
                                        "author": { "login": "grace" }
                                    }]
                                }
                            }]
                        }
                    }
                }
            }
        }"#;
        let threads = parse_github_review_threads(threads_json).unwrap();
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].file_path, "src/main.rs");
        assert_eq!(threads[0].line, Some(42));
        assert_eq!(threads[0].side, ForgeReviewSide::Right);
        assert_eq!(threads[0].comments[0].author, "grace");

        let req = BatchedReviewRequest {
            pr_number: 88,
            head_oid: "a".repeat(40),
            verdict: PrReviewVerdict::RequestChanges,
            body: "Two inline comments.".to_string(),
            comments: vec![BatchedReviewComment {
                file_path: "src/lib.rs".to_string(),
                start_line: Some(10),
                end_line: 14,
                side: ForgeReviewSide::Right,
                body: "Avoid unwrap here.".to_string(),
            }],
        };
        let input = build_github_add_review_input("PR_kwDO123", &req);
        assert_eq!(input["event"], "REQUEST_CHANGES");
        assert_eq!(input["commitOID"], "a".repeat(40));
        assert_eq!(input["threads"][0]["startLine"], 10);
        assert_eq!(input["threads"][0]["line"], 14);
        assert_eq!(input["threads"][0]["side"], "RIGHT");

        let receipt = parse_github_add_review_receipt(
            br#"{"data":{"addPullRequestReview":{"pullRequestReview":{"id":"PRR_1","url":"https://github.com/acme/waylode/pull/88#pullrequestreview-1","state":"CHANGES_REQUESTED"}}}}"#,
            1,
        )
        .unwrap();
        assert_eq!(receipt.review_id, "PRR_1");
        assert_eq!(receipt.submitted_comments, 1);
        assert_eq!(receipt.state, "CHANGES_REQUESTED");
    }
}
