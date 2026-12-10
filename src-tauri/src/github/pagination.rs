//! Cursor-paginated GitHub loaders and server-side GraphQL search.
//!
//! - Pull requests, issues, and releases use `gh api graphql` via [`super::gh_graphql_args`]
//!   so each page returns exact `totalCount` and `pageInfo { hasNextPage endCursor }`.
//! - Workflow runs use `gh api` REST pagination (`total_count` + `page=N`).
//! - Security alert endpoints parse RFC 8288 `Link` headers via `gh api -i`.
//! - Server-side search uses GraphQL `search(query: $searchQuery, type: ISSUE, ...)` with
//!   sanitized qualifiers from [`super::search`].

use super::actions::{list_workflows_page, WorkflowInfo};
use super::forge::parse_link_next;
use super::search::{build_github_search_query, parse_search_query, SearchTarget};
use super::{
    api_host_flags, capture_gh_args, discover_github_remote, earliest_review, gh_api_error_message,
    gh_graphql_args, gh_unavailable_reason, outcome, percent_encode_tag, probe_gh_cli,
    sanitize_gh_title, GhOwner, GhReview, GitHubPage, GitHubRepoRef, GitHubSectionPage, IssueInfo,
    PullRequestInfo, ReleaseInfo, WorkflowRunInfo, ALERT_DISPLAY_LIMIT, PR_DISPLAY_LIMIT,
    RELEASE_DISPLAY_LIMIT, RUN_DISPLAY_LIMIT,
};
use crate::engine::process::CapturedOutput;
use crate::ipc_error::CommandError;
use serde::Deserialize;
use serde_json::Value;
use std::time::Duration;

const GRAPHQL_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_CURSOR_LEN: usize = 256;

/// Validates an opaque GraphQL cursor before passing it via `-f after=<cursor>`.
pub fn validate_graphql_cursor(cursor: Option<&str>) -> Result<Option<String>, CommandError> {
    let Some(raw) = cursor.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if raw.len() > MAX_CURSOR_LEN {
        return Err(CommandError::plain(
            "Pagination cursor exceeds length limit",
        ));
    }
    if raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(CommandError::plain(
            "Pagination cursor contains disallowed characters",
        ));
    }
    Ok(Some(raw.to_string()))
}

/// Validates a 1-based REST page cursor (`"1"`, `"2"`, …).
pub fn validate_page_cursor(cursor: Option<&str>) -> Result<Option<u32>, CommandError> {
    let Some(raw) = cursor.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let page = raw
        .parse::<u32>()
        .ok()
        .filter(|&p| p >= 1)
        .ok_or_else(|| CommandError::plain("Invalid REST page cursor"))?;
    Ok(Some(page))
}

/// Builds argv for `gh api graphql` with trusted integer `first`, optional raw string `after`,
/// and additional raw string `-f` variables (never `-F` for user input).
pub(crate) fn gh_graphql_args_with_vars(
    remote: &GitHubRepoRef,
    query: &str,
    first: usize,
    after: Option<&str>,
    extra_string_vars: &[(&str, &str)],
) -> Vec<String> {
    let mut args = gh_graphql_args(remote, query);
    args.push("-F".to_string());
    args.push(format!("first={first}"));
    if let Some(cursor) = after {
        args.push("-f".to_string());
        args.push(format!("after={cursor}"));
    }
    for (key, value) in extra_string_vars {
        args.push("-f".to_string());
        args.push(format!("{key}={value}"));
    }
    args
}

fn capture_gh_graphql_with_vars(
    remote: &GitHubRepoRef,
    query: &str,
    first: usize,
    after: Option<&str>,
    extra_string_vars: &[(&str, &str)],
) -> Result<CapturedOutput, CommandError> {
    let args = gh_graphql_args_with_vars(remote, query, first, after, extra_string_vars);
    let out = capture_gh_args(&args, GRAPHQL_TIMEOUT)?;
    if !out.success {
        return Err(gh_api_error_message(&out).into());
    }
    Ok(out)
}

/// Splits `gh api -i` output (HTTP status + headers + blank line + JSON body) into
/// `(raw_headers, body_str)` and extracts `Link` `rel="next"` when present.
pub fn parse_gh_api_headers_and_body(raw: &str) -> (Option<String>, &str) {
    let split = raw
        .find("\r\n\r\n")
        .map(|idx| (idx, 4))
        .or_else(|| raw.find("\n\n").map(|idx| (idx, 2)));
    let Some((idx, sep_len)) = split else {
        return (None, raw.trim());
    };
    let head = &raw[..idx];
    let body = raw[idx + sep_len..].trim();
    let mut next_link = None;
    for line in head.lines() {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("link") {
                next_link = parse_link_next(value.trim());
                if next_link.is_some() {
                    break;
                }
            }
        }
    }
    (next_link, body)
}

/// Runs `gh api -i <endpoint>` pinned to `remote`'s host so response headers (including `Link`)
/// are returned alongside the JSON payload.
pub(crate) fn capture_gh_api_with_headers(
    remote: &GitHubRepoRef,
    endpoint: &str,
    timeout: Duration,
) -> Result<CapturedOutput, CommandError> {
    let mut args: Vec<String> = vec!["api".to_string(), "-i".to_string(), endpoint.to_string()];
    args.extend(api_host_flags(remote));
    capture_gh_args(&args, timeout)
}

/// Extracts `page=N` from a GitHub REST `Link: <...>; rel="next"` URL.
pub fn extract_next_page_from_link(link_url: &str) -> Option<String> {
    url::Url::parse(link_url).ok().and_then(|u| {
        u.query_pairs()
            .find(|(k, _)| k == "page")
            .map(|(_, v)| v.into_owned())
            .filter(|v| v.parse::<u32>().is_ok_and(|p| p >= 1))
    })
}

#[derive(Debug, Deserialize)]
struct GqlPageInfo {
    #[serde(rename = "hasNextPage", default)]
    has_next_page: bool,
    #[serde(rename = "endCursor", default)]
    end_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GqlStatusCheckRollup {
    #[serde(default)]
    state: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GqlCommitInner {
    #[serde(rename = "statusCheckRollup", default)]
    status_check_rollup: Option<GqlStatusCheckRollup>,
}

#[derive(Debug, Deserialize)]
struct GqlCommitNode {
    #[serde(default)]
    commit: Option<GqlCommitInner>,
}

#[derive(Debug, Deserialize)]
struct GqlCommitsConnection {
    #[serde(default)]
    nodes: Vec<Option<GqlCommitNode>>,
}

#[derive(Debug, Deserialize)]
struct GqlReviewsConnection {
    #[serde(default)]
    nodes: Vec<Option<GhReview>>,
}

#[derive(Debug, Deserialize)]
struct GqlPullRequestNode {
    #[serde(default)]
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
    #[serde(rename = "isCrossRepository", default)]
    is_cross_repository: bool,
    #[serde(rename = "headRepositoryOwner", default)]
    head_repository_owner: Option<GhOwner>,
    #[serde(rename = "createdAt", default)]
    created_at: Option<String>,
    #[serde(rename = "updatedAt", default)]
    updated_at: Option<String>,
    #[serde(rename = "reviewDecision", default)]
    review_decision: Option<String>,
    #[serde(default)]
    reviews: Option<GqlReviewsConnection>,
    #[serde(default)]
    commits: Option<GqlCommitsConnection>,
}

impl GqlPullRequestNode {
    fn into_info(self) -> PullRequestInfo {
        let ci_status = self
            .commits
            .and_then(|c| c.nodes.into_iter().flatten().next())
            .and_then(|n| n.commit)
            .and_then(|c| c.status_check_rollup)
            .and_then(|r| r.state)
            .map(|s| normalize_rollup_state(&s))
            .unwrap_or_else(|| "none".to_string());
        let review_list: Option<Vec<GhReview>> = self
            .reviews
            .map(|r| r.nodes.into_iter().flatten().collect());
        PullRequestInfo {
            number: self.number,
            title: sanitize_gh_title(&self.title),
            state: self.state,
            head_ref: self.head_ref_name,
            base_ref: self.base_ref_name,
            url: self.url,
            is_draft: self.is_draft,
            ci_status,
            created_at: self.created_at.unwrap_or_default(),
            updated_at: self.updated_at.unwrap_or_default(),
            review_decision: self.review_decision.unwrap_or_default(),
            first_review_at: earliest_review(&review_list),
            is_cross_repository: self.is_cross_repository,
            head_owner: self
                .head_repository_owner
                .map(|o| o.login)
                .unwrap_or_default(),
        }
    }
}

fn normalize_rollup_state(raw: &str) -> String {
    match raw.trim().to_ascii_uppercase().as_str() {
        "SUCCESS" => "success".to_string(),
        "FAILURE" | "ERROR" => "failure".to_string(),
        "PENDING" | "EXPECTED" => "pending".to_string(),
        "" => "none".to_string(),
        other => other.to_ascii_lowercase(),
    }
}

#[derive(Debug, Deserialize)]
struct GqlLabelNode {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct GqlLabelsConnection {
    #[serde(default)]
    nodes: Vec<Option<GqlLabelNode>>,
}

#[derive(Debug, Deserialize)]
struct GqlIssueNode {
    #[serde(default)]
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    url: String,
    #[serde(rename = "updatedAt", default)]
    updated_at: String,
    #[serde(default)]
    author: Option<GhOwner>,
    #[serde(default)]
    labels: Option<GqlLabelsConnection>,
}

impl GqlIssueNode {
    fn into_info(self) -> IssueInfo {
        let labels = self
            .labels
            .map(|l| {
                l.nodes
                    .into_iter()
                    .flatten()
                    .map(|n| n.name)
                    .filter(|n| !n.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        IssueInfo {
            number: self.number,
            title: sanitize_gh_title(&self.title),
            state: self.state,
            url: self.url,
            labels,
            updated_at: self.updated_at,
            author: self.author.map(|a| a.login).unwrap_or_default(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct GqlReleaseNode {
    #[serde(rename = "tagName", default)]
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(rename = "isDraft", default)]
    is_draft: bool,
    #[serde(rename = "isPrerelease", default)]
    is_prerelease: bool,
    #[serde(rename = "isLatest", default)]
    is_latest: bool,
    #[serde(rename = "publishedAt", default)]
    published_at: Option<String>,
    #[serde(rename = "createdAt", default)]
    created_at: Option<String>,
    #[serde(default)]
    url: Option<String>,
}

impl GqlReleaseNode {
    fn into_info(self, base_html_url: &str) -> ReleaseInfo {
        let url = if let Some(u) = self.url.filter(|s| !s.trim().is_empty()) {
            u
        } else if !self.tag_name.trim().is_empty() {
            format!(
                "{base_html_url}/releases/tag/{}",
                percent_encode_tag(self.tag_name.trim())
            )
        } else {
            format!("{base_html_url}/releases")
        };
        ReleaseInfo {
            tag_name: self.tag_name,
            name: self.name.unwrap_or_default(),
            is_draft: self.is_draft,
            is_prerelease: self.is_prerelease,
            is_latest: self.is_latest,
            published_at: self.published_at.unwrap_or_default(),
            created_at: self.created_at.unwrap_or_default(),
            url,
        }
    }
}

const PR_PAGE_QUERY: &str = r#"query($owner: String!, $name: String!, $first: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    pullRequests(states: [OPEN], first: $first, after: $after, orderBy: {field: CREATED_AT, direction: DESC}) {
      totalCount
      pageInfo { hasNextPage endCursor }
      nodes {
        number title state headRefName baseRefName url isDraft
        createdAt updatedAt reviewDecision isCrossRepository
        headRepositoryOwner { login }
        reviews(first: 20) { nodes { submittedAt state } }
        commits(last: 1) { nodes { commit { statusCheckRollup { state } } } }
      }
    }
  }
}"#;

const ISSUE_PAGE_QUERY: &str = r#"query($owner: String!, $name: String!, $first: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    issues(states: [OPEN], first: $first, after: $after, orderBy: {field: CREATED_AT, direction: DESC}) {
      totalCount
      pageInfo { hasNextPage endCursor }
      nodes {
        number title state url updatedAt
        author { login }
        labels(first: 20) { nodes { name } }
      }
    }
  }
}"#;

const RELEASE_PAGE_QUERY: &str = r#"query($owner: String!, $name: String!, $first: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    releases(first: $first, after: $after, orderBy: {field: CREATED_AT, direction: DESC}) {
      totalCount
      pageInfo { hasNextPage endCursor }
      nodes {
        tagName name isDraft isPrerelease isLatest publishedAt createdAt url
      }
    }
  }
}"#;

const PR_SEARCH_QUERY: &str = r#"query($owner: String!, $name: String!, $searchQuery: String!, $first: Int!, $after: String) {
  repository(owner: $owner, name: $name) { id }
  search(query: $searchQuery, type: ISSUE, first: $first, after: $after) {
    issueCount
    pageInfo { hasNextPage endCursor }
    nodes {
      ... on PullRequest {
        number title state headRefName baseRefName url isDraft
        createdAt updatedAt reviewDecision isCrossRepository
        headRepositoryOwner { login }
        reviews(first: 20) { nodes { submittedAt state } }
        commits(last: 1) { nodes { commit { statusCheckRollup { state } } } }
      }
    }
  }
}"#;

const ISSUE_SEARCH_QUERY: &str = r#"query($owner: String!, $name: String!, $searchQuery: String!, $first: Int!, $after: String) {
  repository(owner: $owner, name: $name) { id }
  search(query: $searchQuery, type: ISSUE, first: $first, after: $after) {
    issueCount
    pageInfo { hasNextPage endCursor }
    nodes {
      ... on Issue {
        number title state url updatedAt
        author { login }
        labels(first: 20) { nodes { name } }
      }
    }
  }
}"#;

fn check_graphql_errors(root: &Value) -> Result<(), String> {
    if let Some(errors) = root.get("errors").and_then(Value::as_array) {
        if let Some(first) = errors.first() {
            let msg = first
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("GitHub GraphQL error");
            return Err(msg.to_string());
        }
    }
    Ok(())
}

pub fn parse_graphql_pr_page(stdout: &[u8]) -> Result<GitHubPage<PullRequestInfo>, String> {
    let root: Value = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse GitHub PR GraphQL output: {e}"))?;
    check_graphql_errors(&root)?;
    let conn = root
        .pointer("/data/repository/pullRequests")
        .ok_or("missing repository.pullRequests in GraphQL response")?;
    parse_pr_connection(conn, "totalCount")
}

pub fn parse_graphql_pr_search_page(stdout: &[u8]) -> Result<GitHubPage<PullRequestInfo>, String> {
    let root: Value = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse GitHub PR search output: {e}"))?;
    check_graphql_errors(&root)?;
    let conn = root
        .pointer("/data/search")
        .ok_or("missing search in GraphQL response")?;
    parse_pr_connection(conn, "issueCount")
}

fn parse_pr_connection(
    conn: &Value,
    count_field: &str,
) -> Result<GitHubPage<PullRequestInfo>, String> {
    let total_count = conn.get(count_field).and_then(Value::as_u64);
    let page_info: GqlPageInfo = conn
        .get("pageInfo")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| format!("invalid PR pageInfo: {e}"))?
        .unwrap_or(GqlPageInfo {
            has_next_page: false,
            end_cursor: None,
        });
    let raw_nodes = conn
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or("missing nodes array in PR connection")?;
    let mut items = Vec::with_capacity(raw_nodes.len());
    for node in raw_nodes {
        if node.is_null() || node.get("number").is_none() {
            continue;
        }
        let parsed: GqlPullRequestNode = serde_json::from_value(node.clone())
            .map_err(|e| format!("invalid PR GraphQL node: {e}"))?;
        items.push(parsed.into_info());
    }
    let next_cursor = if page_info.has_next_page {
        page_info.end_cursor.filter(|c| !c.trim().is_empty())
    } else {
        None
    };
    Ok(GitHubPage {
        items,
        total_count,
        has_more: page_info.has_next_page && next_cursor.is_some(),
        next_cursor,
    })
}

pub fn parse_graphql_issue_page(stdout: &[u8]) -> Result<GitHubPage<IssueInfo>, String> {
    let root: Value = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse GitHub issue GraphQL output: {e}"))?;
    check_graphql_errors(&root)?;
    let conn = root
        .pointer("/data/repository/issues")
        .ok_or("missing repository.issues in GraphQL response")?;
    parse_issue_connection(conn, "totalCount")
}

pub fn parse_graphql_issue_search_page(stdout: &[u8]) -> Result<GitHubPage<IssueInfo>, String> {
    let root: Value = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse GitHub issue search output: {e}"))?;
    check_graphql_errors(&root)?;
    let conn = root
        .pointer("/data/search")
        .ok_or("missing search in GraphQL response")?;
    parse_issue_connection(conn, "issueCount")
}

fn parse_issue_connection(
    conn: &Value,
    count_field: &str,
) -> Result<GitHubPage<IssueInfo>, String> {
    let total_count = conn.get(count_field).and_then(Value::as_u64);
    let page_info: GqlPageInfo = conn
        .get("pageInfo")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| format!("invalid issue pageInfo: {e}"))?
        .unwrap_or(GqlPageInfo {
            has_next_page: false,
            end_cursor: None,
        });
    let raw_nodes = conn
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or("missing nodes array in issue connection")?;
    let mut items = Vec::with_capacity(raw_nodes.len());
    for node in raw_nodes {
        if node.is_null() || node.get("number").is_none() {
            continue;
        }
        let parsed: GqlIssueNode = serde_json::from_value(node.clone())
            .map_err(|e| format!("invalid issue GraphQL node: {e}"))?;
        items.push(parsed.into_info());
    }
    let next_cursor = if page_info.has_next_page {
        page_info.end_cursor.filter(|c| !c.trim().is_empty())
    } else {
        None
    };
    Ok(GitHubPage {
        items,
        total_count,
        has_more: page_info.has_next_page && next_cursor.is_some(),
        next_cursor,
    })
}

pub fn parse_graphql_release_page(
    stdout: &[u8],
    base_html_url: &str,
) -> Result<GitHubPage<ReleaseInfo>, String> {
    let root: Value = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse GitHub release GraphQL output: {e}"))?;
    check_graphql_errors(&root)?;
    let conn = root
        .pointer("/data/repository/releases")
        .ok_or("missing repository.releases in GraphQL response")?;
    let total_count = conn.get("totalCount").and_then(Value::as_u64);
    let page_info: GqlPageInfo = conn
        .get("pageInfo")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| format!("invalid release pageInfo: {e}"))?
        .unwrap_or(GqlPageInfo {
            has_next_page: false,
            end_cursor: None,
        });
    let raw_nodes = conn
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or("missing nodes array in release connection")?;
    let mut items = Vec::with_capacity(raw_nodes.len());
    for node in raw_nodes {
        if node.is_null() {
            continue;
        }
        let parsed: GqlReleaseNode = serde_json::from_value(node.clone())
            .map_err(|e| format!("invalid release GraphQL node: {e}"))?;
        items.push(parsed.into_info(base_html_url));
    }
    let next_cursor = if page_info.has_next_page {
        page_info.end_cursor.filter(|c| !c.trim().is_empty())
    } else {
        None
    };
    Ok(GitHubPage {
        items,
        total_count,
        has_more: page_info.has_next_page && next_cursor.is_some(),
        next_cursor,
    })
}

#[derive(Debug, Deserialize)]
struct RestWorkflowRun {
    id: u64,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    display_title: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    head_branch: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    run_started_at: Option<String>,
    #[serde(default)]
    updated_at: Option<String>,
    #[serde(default)]
    head_sha: Option<String>,
    #[serde(default)]
    event: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RestWorkflowRunsResponse {
    #[serde(default)]
    total_count: Option<u64>,
    #[serde(default)]
    workflow_runs: Vec<RestWorkflowRun>,
}

/// Parses one REST page from `GET /repos/{owner}/{repo}/actions/runs`.
pub fn parse_workflow_runs_rest_page(
    stdout: &[u8],
    page: u32,
    per_page: usize,
) -> Result<GitHubPage<WorkflowRunInfo>, String> {
    let parsed: RestWorkflowRunsResponse = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse gh workflow-runs REST output: {e}"))?;
    let items: Vec<WorkflowRunInfo> = parsed
        .workflow_runs
        .into_iter()
        .map(|run| {
            let status = run.status.unwrap_or_default();
            let conclusion = run.conclusion.unwrap_or_default();
            WorkflowRunInfo {
                id: run.id,
                name: run.name.unwrap_or_default(),
                title: run.display_title.unwrap_or_default(),
                outcome: outcome::classify(&status, &conclusion),
                status,
                conclusion,
                head_branch: run.head_branch.unwrap_or_default(),
                url: run.html_url.unwrap_or_default(),
                created_at: run.created_at.unwrap_or_default(),
                started_at: run.run_started_at.unwrap_or_default(),
                updated_at: run.updated_at.unwrap_or_default(),
                head_sha: run.head_sha.unwrap_or_default(),
                event: run.event.unwrap_or_default(),
            }
        })
        .collect();
    let seen = u64::from(page.saturating_sub(1))
        .saturating_mul(per_page as u64)
        .saturating_add(items.len() as u64);
    let has_more = match parsed.total_count {
        Some(total) => !items.is_empty() && seen < total,
        None => items.len() >= per_page,
    };
    let next_cursor = has_more.then(|| page.saturating_add(1).to_string());
    Ok(GitHubPage {
        items,
        total_count: parsed.total_count,
        has_more,
        next_cursor,
    })
}

pub(crate) fn list_pull_requests_page(
    remote: &GitHubRepoRef,
    cursor: Option<&str>,
) -> Result<GitHubPage<PullRequestInfo>, CommandError> {
    let after = validate_graphql_cursor(cursor)?;
    let out = capture_gh_graphql_with_vars(
        remote,
        PR_PAGE_QUERY,
        PR_DISPLAY_LIMIT,
        after.as_deref(),
        &[],
    )?;
    parse_graphql_pr_page(&out.stdout).map_err(CommandError::from)
}

pub(crate) fn list_issues_page(
    remote: &GitHubRepoRef,
    cursor: Option<&str>,
) -> Result<GitHubPage<IssueInfo>, CommandError> {
    let after = validate_graphql_cursor(cursor)?;
    let out = capture_gh_graphql_with_vars(
        remote,
        ISSUE_PAGE_QUERY,
        ALERT_DISPLAY_LIMIT,
        after.as_deref(),
        &[],
    )?;
    parse_graphql_issue_page(&out.stdout).map_err(CommandError::from)
}

pub(crate) fn list_releases_page(
    remote: &GitHubRepoRef,
    cursor: Option<&str>,
) -> Result<GitHubPage<ReleaseInfo>, CommandError> {
    let after = validate_graphql_cursor(cursor)?;
    let out = capture_gh_graphql_with_vars(
        remote,
        RELEASE_PAGE_QUERY,
        RELEASE_DISPLAY_LIMIT,
        after.as_deref(),
        &[],
    )?;
    parse_graphql_release_page(&out.stdout, &remote.html_url()).map_err(CommandError::from)
}

pub(crate) fn list_workflow_runs_page(
    remote: &GitHubRepoRef,
    cursor: Option<&str>,
) -> Result<GitHubPage<WorkflowRunInfo>, CommandError> {
    let page = validate_page_cursor(cursor)?.unwrap_or(1);
    let endpoint = format!(
        "repos/{}/{}/actions/runs?per_page={RUN_DISPLAY_LIMIT}&page={page}",
        remote.owner, remote.name
    );
    let mut args: Vec<String> = vec!["api".to_string(), endpoint];
    args.extend(api_host_flags(remote));
    let out = capture_gh_args(&args, GRAPHQL_TIMEOUT)?;
    if !out.success {
        return Err(gh_api_error_message(&out).into());
    }
    parse_workflow_runs_rest_page(&out.stdout, page, RUN_DISPLAY_LIMIT).map_err(CommandError::from)
}

fn require_github_remote(repo_path: &str) -> Result<GitHubRepoRef, CommandError> {
    let gh = probe_gh_cli();
    if let Some(reason) = gh_unavailable_reason(&gh) {
        return Err(reason.into());
    }
    discover_github_remote(repo_path)?
        .ok_or_else(|| CommandError::plain("No GitHub remote configured"))
}

/// Fetches the next cursor page for a GitHub section (`pull_requests`, `issues`,
/// `workflow_runs`, `releases`, `workflows`).
pub fn load_github_section_page(
    repo_path: &str,
    section: &str,
    cursor: &str,
) -> Result<GitHubSectionPage, CommandError> {
    let remote = require_github_remote(repo_path)?;
    let trimmed = cursor.trim();
    if trimmed.is_empty() {
        return Err(CommandError::plain("Pagination cursor cannot be empty"));
    }
    match section {
        "pull_requests" => {
            let page = list_pull_requests_page(&remote, Some(trimmed))?;
            Ok(GitHubSectionPage {
                section: section.to_string(),
                pull_requests: page.items,
                issues: Vec::new(),
                workflow_runs: Vec::new(),
                releases: Vec::new(),
                workflows: Vec::new(),
                total_count: page.total_count,
                has_more: page.has_more,
                next_cursor: page.next_cursor,
            })
        }
        "issues" => {
            let page = list_issues_page(&remote, Some(trimmed))?;
            Ok(GitHubSectionPage {
                section: section.to_string(),
                pull_requests: Vec::new(),
                issues: page.items,
                workflow_runs: Vec::new(),
                releases: Vec::new(),
                workflows: Vec::new(),
                total_count: page.total_count,
                has_more: page.has_more,
                next_cursor: page.next_cursor,
            })
        }
        "workflow_runs" => {
            let page = list_workflow_runs_page(&remote, Some(trimmed))?;
            Ok(GitHubSectionPage {
                section: section.to_string(),
                pull_requests: Vec::new(),
                issues: Vec::new(),
                workflow_runs: page.items,
                releases: Vec::new(),
                workflows: Vec::new(),
                total_count: page.total_count,
                has_more: page.has_more,
                next_cursor: page.next_cursor,
            })
        }
        "releases" => {
            let page = list_releases_page(&remote, Some(trimmed))?;
            Ok(GitHubSectionPage {
                section: section.to_string(),
                pull_requests: Vec::new(),
                issues: Vec::new(),
                workflow_runs: Vec::new(),
                releases: page.items,
                workflows: Vec::new(),
                total_count: page.total_count,
                has_more: page.has_more,
                next_cursor: page.next_cursor,
            })
        }
        "workflows" => {
            let page: GitHubPage<WorkflowInfo> = list_workflows_page(&remote, Some(trimmed))?;
            Ok(GitHubSectionPage {
                section: section.to_string(),
                pull_requests: Vec::new(),
                issues: Vec::new(),
                workflow_runs: Vec::new(),
                releases: Vec::new(),
                workflows: page.items,
                total_count: page.total_count,
                has_more: page.has_more,
                next_cursor: page.next_cursor,
            })
        }
        other => Err(CommandError::plain(format!(
            "Unsupported GitHub pagination section '{other}'"
        ))),
    }
}

/// Runs a server-side GitHub GraphQL `search` query for pull requests or issues.
pub fn search_github_section(
    repo_path: &str,
    section: &str,
    query: &str,
    cursor: Option<&str>,
) -> Result<GitHubSectionPage, CommandError> {
    let remote = require_github_remote(repo_path)?;
    let after = validate_graphql_cursor(cursor)?;
    let parsed = parse_search_query(query);
    match section {
        "pull_requests" => {
            let search_q = build_github_search_query(&remote, SearchTarget::PullRequests, &parsed);
            let out = capture_gh_graphql_with_vars(
                &remote,
                PR_SEARCH_QUERY,
                PR_DISPLAY_LIMIT,
                after.as_deref(),
                &[("searchQuery", search_q.as_str())],
            )?;
            let page = parse_graphql_pr_search_page(&out.stdout).map_err(CommandError::from)?;
            Ok(GitHubSectionPage {
                section: section.to_string(),
                pull_requests: page.items,
                issues: Vec::new(),
                workflow_runs: Vec::new(),
                releases: Vec::new(),
                workflows: Vec::new(),
                total_count: page.total_count,
                has_more: page.has_more,
                next_cursor: page.next_cursor,
            })
        }
        "issues" => {
            let search_q = build_github_search_query(&remote, SearchTarget::Issues, &parsed);
            let out = capture_gh_graphql_with_vars(
                &remote,
                ISSUE_SEARCH_QUERY,
                ALERT_DISPLAY_LIMIT,
                after.as_deref(),
                &[("searchQuery", search_q.as_str())],
            )?;
            let page = parse_graphql_issue_search_page(&out.stdout).map_err(CommandError::from)?;
            Ok(GitHubSectionPage {
                section: section.to_string(),
                pull_requests: Vec::new(),
                issues: page.items,
                workflow_runs: Vec::new(),
                releases: Vec::new(),
                workflows: Vec::new(),
                total_count: page.total_count,
                has_more: page.has_more,
                next_cursor: page.next_cursor,
            })
        }
        other => Err(CommandError::plain(format!(
            "Unsupported GitHub search section '{other}'"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_graphql_pr_page_with_total_and_cursor() {
        let payload = br#"{
          "data": {
            "repository": {
              "pullRequests": {
                "totalCount": 180,
                "pageInfo": { "hasNextPage": true, "endCursor": "Y3Vyc29yOjUw" },
                "nodes": [{
                  "number": 101,
                  "title": "Add cursor pagination",
                  "state": "OPEN",
                  "headRefName": "feat/cursor",
                  "baseRefName": "main",
                  "url": "https://github.com/acme/app/pull/101",
                  "isDraft": false,
                  "isCrossRepository": false,
                  "headRepositoryOwner": { "login": "alice" },
                  "createdAt": "2026-12-01T00:00:00Z",
                  "updatedAt": "2026-12-02T00:00:00Z",
                  "reviewDecision": "APPROVED",
                  "reviews": { "nodes": [{ "submittedAt": "2026-12-01T02:00:00Z", "state": "APPROVED" }] },
                  "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "SUCCESS" } } }] }
                }]
              }
            }
          }
        }"#;
        let page = parse_graphql_pr_page(payload).unwrap();
        assert_eq!(page.total_count, Some(180));
        assert!(page.has_more);
        assert_eq!(page.next_cursor.as_deref(), Some("Y3Vyc29yOjUw"));
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].number, 101);
        assert_eq!(page.items[0].ci_status, "success");
        assert_eq!(page.items[0].first_review_at, "2026-12-01T02:00:00Z");
        assert_eq!(page.items[0].head_owner, "alice");
    }

    #[test]
    fn parses_graphql_issue_and_release_pages() {
        let issues_json = br#"{
          "data": {
            "repository": {
              "issues": {
                "totalCount": 75,
                "pageInfo": { "hasNextPage": true, "endCursor": "CUR_2" },
                "nodes": [{
                  "number": 44,
                  "title": "Fix cap",
                  "state": "OPEN",
                  "url": "https://github.com/acme/app/issues/44",
                  "updatedAt": "2026-12-01T00:00:00Z",
                  "author": { "login": "bob" },
                  "labels": { "nodes": [{ "name": "bug" }] }
                }]
              }
            }
          }
        }"#;
        let ip = parse_graphql_issue_page(issues_json).unwrap();
        assert_eq!(ip.total_count, Some(75));
        assert!(ip.has_more);
        assert_eq!(ip.next_cursor.as_deref(), Some("CUR_2"));
        assert_eq!(ip.items[0].labels, vec!["bug"]);

        let rel_json = br#"{
          "data": {
            "repository": {
              "releases": {
                "totalCount": 60,
                "pageInfo": { "hasNextPage": false, "endCursor": null },
                "nodes": [{
                  "tagName": "v2.0.0",
                  "name": "v2.0.0",
                  "isDraft": false,
                  "isPrerelease": false,
                  "isLatest": true,
                  "publishedAt": "2026-12-01T00:00:00Z",
                  "createdAt": "2026-12-01T00:00:00Z",
                  "url": "https://github.com/acme/app/releases/tag/v2.0.0"
                }]
              }
            }
          }
        }"#;
        let rp = parse_graphql_release_page(rel_json, "https://github.com/acme/app").unwrap();
        assert_eq!(rp.total_count, Some(60));
        assert!(!rp.has_more);
        assert_eq!(rp.next_cursor, None);
        assert_eq!(rp.items[0].tag_name, "v2.0.0");
    }

    #[test]
    fn parses_graphql_search_response_and_ignores_null_nodes() {
        let search_json = br#"{
          "data": {
            "search": {
              "issueCount": 3,
              "pageInfo": { "hasNextPage": false, "endCursor": null },
              "nodes": [
                null,
                {
                  "number": 155,
                  "title": "Old PR beyond row 50",
                  "state": "OPEN",
                  "headRefName": "feat/old",
                  "baseRefName": "main",
                  "url": "https://github.com/acme/app/pull/155",
                  "isDraft": true
                }
              ]
            }
          }
        }"#;
        let page = parse_graphql_pr_search_page(search_json).unwrap();
        assert_eq!(page.total_count, Some(3));
        assert!(!page.has_more);
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].number, 155);
        assert!(page.items[0].is_draft);
    }

    #[test]
    fn parses_rest_workflow_runs_and_link_headers() {
        let runs_json = br#"{
          "total_count": 45,
          "workflow_runs": [{
            "id": 9001,
            "name": "CI",
            "display_title": "feat: pagination",
            "status": "completed",
            "conclusion": "success",
            "head_branch": "main",
            "html_url": "https://github.com/acme/app/actions/runs/9001",
            "created_at": "2026-12-01T00:00:00Z",
            "run_started_at": "2026-12-01T00:00:10Z",
            "updated_at": "2026-12-01T00:02:00Z",
            "head_sha": "abc123",
            "event": "push"
          }]
        }"#;
        let page = parse_workflow_runs_rest_page(runs_json, 1, 20).unwrap();
        assert_eq!(page.total_count, Some(45));
        assert!(page.has_more);
        assert_eq!(page.next_cursor.as_deref(), Some("2"));
        assert_eq!(page.items[0].id, 9001);

        let raw_http = "HTTP/2.0 200 OK\r\nLink: <https://api.github.com/repos/a/b/dependabot/alerts?state=open&per_page=100&page=2>; rel=\"next\"\r\n\r\n[{\"number\":1}]";
        let (next, body) = parse_gh_api_headers_and_body(raw_http);
        assert_eq!(
            extract_next_page_from_link(next.as_deref().unwrap()).as_deref(),
            Some("2")
        );
        assert_eq!(body, "[{\"number\":1}]");
    }

    #[test]
    fn validates_graphql_and_rest_cursors() {
        assert_eq!(validate_graphql_cursor(None).unwrap(), None);
        assert_eq!(
            validate_graphql_cursor(Some("Y3Vyc29yOjUw"))
                .unwrap()
                .as_deref(),
            Some("Y3Vyc29yOjUw")
        );
        assert!(validate_graphql_cursor(Some("bad\ncursor")).is_err());
        assert!(validate_graphql_cursor(Some("bad cursor")).is_err());
        assert_eq!(validate_page_cursor(Some("3")).unwrap(), Some(3));
        assert!(validate_page_cursor(Some("0")).is_err());
        assert!(validate_page_cursor(Some("abc")).is_err());
    }
}
