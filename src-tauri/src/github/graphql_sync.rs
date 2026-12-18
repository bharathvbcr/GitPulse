//! Cursor-paginated GraphQL PR sync, paginated REST workflow-run sync, and
//! aliased multi-PR detail/file/review-thread batching.
//!
//! Replaces fixed-limit `gh pr list --limit 51` and `gh run list --limit 21`
//! caps so repositories with 100+ parallel agent branches surface every open
//! PR and every in-flight or failed CI run without silent truncation.

use super::http_client::{self, EtagCache, GitHubHttpTransport};
use super::outcome::{self, RunOutcome};
use super::rate_limit::RateLimitCoordinator;
use super::{
    bounded_error, earliest_review, sanitize_gh_body, sanitize_gh_title, summarize_checks,
    GhReview, GitHubRepoRef, PullRequestDetail, PullRequestInfo, WorkflowRunInfo,
    PR_BODY_DISPLAY_BYTES,
};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;

/// Open PRs requested per GraphQL cursor page (GitHub's maximum page size).
pub const PR_GRAPHQL_PAGE_SIZE: usize = 100;
/// Safety ceiling on cursor pages fetched for one open-PR sync (2,000 PRs).
pub const MAX_PR_PAGES: usize = 20;

/// Workflow runs requested per REST page (GitHub's maximum `per_page`).
pub const WORKFLOW_RUN_PAGE_SIZE: usize = 100;
/// Safety ceiling on REST pages fetched for workflow runs (1,000 runs).
pub const MAX_WORKFLOW_RUN_PAGES: usize = 10;

/// Maximum PR aliases packed into a single GraphQL detail/file/thread query,
/// modeled on `MAX_ALIASES_PER_QUERY = 100` in `src-tauri/src/github/avatars.rs`.
pub const MAX_PR_ALIASES_PER_QUERY: usize = 100;

/// One changed file returned inside a batched PR detail lookup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestChangedFile {
    pub path: String,
    pub additions: u64,
    pub deletions: u64,
}

/// One comment inside a batched PR review thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestThreadComment {
    pub id: u64,
    pub author: String,
    pub body: String,
    pub created_at: String,
}

/// One review thread returned inside a batched PR detail lookup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestReviewThread {
    pub id: String,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub path: String,
    pub line: Option<u64>,
    pub comments: Vec<PullRequestThreadComment>,
}

/// Combined PR detail, changed files, and review threads fetched in one
/// aliased GraphQL batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchedPullRequestDetail {
    pub detail: PullRequestDetail,
    pub files: Vec<PullRequestChangedFile>,
    pub files_truncated: bool,
    pub review_threads: Vec<PullRequestReviewThread>,
    pub review_threads_truncated: bool,
}

const OPEN_PRS_GRAPHQL_QUERY: &str = r#"
query OpenPullRequests($owner: String!, $name: String!, $cursor: String) {
  rateLimit {
    cost
    remaining
    limit
    resetAt
  }
  repository(owner: $owner, name: $name) {
    pullRequests(
      states: [OPEN]
      first: 100
      after: $cursor
      orderBy: { field: UPDATED_AT, direction: DESC }
    ) {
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
        isCrossRepository
        headRepositoryOwner {
          login
        }
        createdAt
        updatedAt
        reviewDecision
        reviews(first: 20) {
          nodes {
            submittedAt
            state
          }
        }
        commits(last: 1) {
          nodes {
            commit {
              statusCheckRollup {
                contexts(first: 100) {
                  nodes {
                    __typename
                    ... on CheckRun {
                      status
                      conclusion
                    }
                    ... on StatusContext {
                      state
                    }
                  }
                }
              }
            }
          }
        }
      }
    }
  }
}
"#;

#[derive(Debug, Deserialize)]
struct GqlEnvelope<T> {
    data: Option<T>,
    #[serde(default)]
    errors: Vec<GqlErrorItem>,
}

#[derive(Debug, Deserialize)]
struct GqlErrorItem {
    #[serde(default)]
    message: String,
}

#[derive(Debug, Deserialize)]
struct OpenPrsData {
    repository: Option<OpenPrsRepo>,
}

#[derive(Debug, Deserialize)]
struct OpenPrsRepo {
    #[serde(rename = "pullRequests")]
    pull_requests: OpenPrsConnection,
}

#[derive(Debug, Deserialize)]
struct OpenPrsConnection {
    #[serde(rename = "pageInfo")]
    page_info: GqlPageInfo,
    #[serde(default)]
    nodes: Vec<Option<GqlPrNode>>,
}

#[derive(Debug, Deserialize)]
struct GqlPageInfo {
    #[serde(rename = "hasNextPage", default)]
    has_next_page: bool,
    #[serde(rename = "endCursor")]
    end_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GqlLogin {
    #[serde(default)]
    login: String,
}

#[derive(Debug, Deserialize)]
struct GqlReviewConn {
    #[serde(default)]
    nodes: Vec<Option<GhReview>>,
}

#[derive(Debug, Deserialize)]
struct GqlCommitConn {
    #[serde(default)]
    nodes: Vec<Option<GqlCommitNode>>,
}

#[derive(Debug, Deserialize)]
struct GqlCommitNode {
    commit: Option<GqlCommitInner>,
}

#[derive(Debug, Deserialize)]
struct GqlCommitInner {
    #[serde(rename = "statusCheckRollup")]
    status_check_rollup: Option<GqlRollup>,
}

#[derive(Debug, Deserialize)]
struct GqlRollup {
    contexts: Option<GqlContexts>,
}

#[derive(Debug, Deserialize)]
struct GqlContexts {
    #[serde(default)]
    nodes: Vec<Value>,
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
    #[serde(rename = "isCrossRepository", default)]
    is_cross_repository: bool,
    #[serde(rename = "headRepositoryOwner")]
    head_repository_owner: Option<GqlLogin>,
    #[serde(rename = "createdAt")]
    created_at: Option<String>,
    #[serde(rename = "updatedAt")]
    updated_at: Option<String>,
    #[serde(rename = "reviewDecision")]
    review_decision: Option<String>,
    reviews: Option<GqlReviewConn>,
    commits: Option<GqlCommitConn>,
}

fn extract_rollup_value(commits: &Option<GqlCommitConn>) -> Option<Value> {
    let nodes = commits.as_ref()?.nodes.first()?.as_ref()?;
    let rollup = nodes.commit.as_ref()?.status_check_rollup.as_ref()?;
    let contexts = rollup.contexts.as_ref()?;
    Some(Value::Array(contexts.nodes.clone()))
}

fn map_gql_pr_node(node: GqlPrNode) -> PullRequestInfo {
    let reviews: Option<Vec<GhReview>> = node
        .reviews
        .map(|conn| conn.nodes.into_iter().flatten().collect());
    let rollup = extract_rollup_value(&node.commits);
    PullRequestInfo {
        number: node.number,
        title: sanitize_gh_title(&node.title),
        state: node.state,
        head_ref: node.head_ref_name,
        base_ref: node.base_ref_name,
        url: node.url,
        is_draft: node.is_draft,
        ci_status: summarize_checks(&rollup),
        first_review_at: earliest_review(&reviews),
        created_at: node.created_at.unwrap_or_default(),
        updated_at: node.updated_at.unwrap_or_default(),
        review_decision: node.review_decision.unwrap_or_default(),
        is_cross_repository: node.is_cross_repository,
        head_owner: node
            .head_repository_owner
            .map(|o| o.login)
            .unwrap_or_default(),
    }
}

/// Fetches all open pull requests using cursor-paginated GraphQL in pages of
/// [`PR_GRAPHQL_PAGE_SIZE`] (100), up to [`MAX_PR_PAGES`].
pub fn fetch_open_pull_requests_with_transport(
    transport: &dyn GitHubHttpTransport,
    coordinator: &RateLimitCoordinator,
    remote: &GitHubRepoRef,
    token: &str,
) -> Result<(Vec<PullRequestInfo>, bool), CommandError> {
    let mut all_prs = Vec::new();
    let mut seen_numbers = HashSet::new();
    let mut cursor: Option<String> = None;
    let mut truncated = false;

    for page_idx in 0..MAX_PR_PAGES {
        let variables = json!({
            "owner": remote.owner,
            "name": remote.name,
            "cursor": cursor,
        });
        let resp = http_client::graphql_post_with_transport(
            transport,
            coordinator,
            &remote.host,
            OPEN_PRS_GRAPHQL_QUERY,
            &variables,
            token,
        )?;
        if resp.status == 401 {
            http_client::invalidate_cached_token(&remote.host);
            return Err(CommandError::from(
                "GitHub API authentication failed (HTTP 401)",
            ));
        }
        if resp.status != 200 {
            let msg = String::from_utf8_lossy(&resp.body);
            return Err(CommandError::from(bounded_error(format!(
                "GitHub GraphQL PR sync failed (HTTP {}): {}",
                resp.status,
                msg.trim()
            ))));
        }

        let envelope: GqlEnvelope<OpenPrsData> = serde_json::from_slice(&resp.body)
            .map_err(|e| CommandError::from(format!("could not parse GraphQL PR response: {e}")))?;

        if !envelope.errors.is_empty() && envelope.data.is_none() {
            let first_msg = envelope
                .errors
                .first()
                .map(|e| e.message.as_str())
                .unwrap_or("unknown GraphQL error");
            return Err(CommandError::from(bounded_error(format!(
                "GitHub GraphQL PR sync error: {first_msg}"
            ))));
        }

        let conn = envelope
            .data
            .and_then(|d| d.repository)
            .map(|r| r.pull_requests)
            .ok_or_else(|| {
                CommandError::from("GitHub GraphQL response omitted repository.pullRequests")
            })?;

        for node in conn.nodes.into_iter().flatten() {
            if seen_numbers.insert(node.number) {
                all_prs.push(map_gql_pr_node(node));
            }
        }

        if !conn.page_info.has_next_page {
            truncated = false;
            break;
        }
        let Some(next_cursor) = conn.page_info.end_cursor.filter(|c| !c.is_empty()) else {
            truncated = true;
            break;
        };
        if page_idx + 1 >= MAX_PR_PAGES {
            truncated = true;
            break;
        }
        cursor = Some(next_cursor);
    }

    Ok((all_prs, truncated))
}

/// Attempts cursor-paginated open-PR sync via the in-process `reqwest` client.
/// Returns `Ok(None)` when token resolution is unavailable so the caller can
/// fall back to `gh` CLI.
pub fn try_fetch_open_pull_requests_graphql(
    remote: &GitHubRepoRef,
) -> Result<Option<(Vec<PullRequestInfo>, bool)>, CommandError> {
    let Some(token) = http_client::resolve_github_token(&remote.host) else {
        return Ok(None);
    };
    let transport = http_client::ReqwestGitHubTransport::build()?;
    let res = fetch_open_pull_requests_with_transport(
        &transport,
        super::rate_limit::coordinator(),
        remote,
        token.as_str(),
    )?;
    Ok(Some(res))
}

// ---------------------------------------------------------------------------
// Paginated REST workflow-run sync with ETag caching
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct RestWorkflowRunsPage {
    #[serde(default)]
    total_count: usize,
    #[serde(default)]
    workflow_runs: Vec<RestWorkflowRun>,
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

fn map_rest_workflow_run(run: RestWorkflowRun) -> WorkflowRunInfo {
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
}

/// Fetches active and recent workflow runs using paginated REST
/// `GET /repos/{owner}/{repo}/actions/runs?per_page=100&page=N` with `ETag`
/// conditional caching.
///
/// Always fetches page 1 (100 runs) and continues paginating while a full page
/// is returned and any run on that page is still in flight or failed within the
/// active supervision window, up to [`MAX_WORKFLOW_RUN_PAGES`] (1,000 runs).
pub fn fetch_workflow_runs_with_transport(
    transport: &dyn GitHubHttpTransport,
    etag_cache: &EtagCache,
    coordinator: &RateLimitCoordinator,
    remote: &GitHubRepoRef,
    token: &str,
) -> Result<(Vec<WorkflowRunInfo>, bool), CommandError> {
    let mut all_runs = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut truncated = false;

    for page in 1..=MAX_WORKFLOW_RUN_PAGES {
        let endpoint = format!(
            "repos/{}/{}/actions/runs?per_page={}&page={}",
            remote.owner, remote.name, WORKFLOW_RUN_PAGE_SIZE, page
        );
        let resp = http_client::rest_get_with_cache(
            transport,
            etag_cache,
            coordinator,
            &remote.host,
            &endpoint,
            token,
        )?;
        if resp.status == 401 {
            http_client::invalidate_cached_token(&remote.host);
            return Err(CommandError::from(
                "GitHub API authentication failed (HTTP 401)",
            ));
        }
        if resp.status != 200 && resp.status != 304 {
            let msg = String::from_utf8_lossy(&resp.body);
            return Err(CommandError::from(bounded_error(format!(
                "GitHub workflow-runs request failed (HTTP {}): {}",
                resp.status,
                msg.trim()
            ))));
        }

        let parsed: RestWorkflowRunsPage = serde_json::from_slice(&resp.body).map_err(|e| {
            CommandError::from(format!("could not parse GitHub workflow-runs output: {e}"))
        })?;
        let page_len = parsed.workflow_runs.len();
        let mut page_has_in_flight = false;

        for raw in parsed.workflow_runs {
            let mapped = map_rest_workflow_run(raw);
            if mapped.outcome == RunOutcome::InFlight {
                page_has_in_flight = true;
            }
            if seen_ids.insert(mapped.id) {
                all_runs.push(mapped);
            }
        }

        let more_on_server =
            page_len >= WORKFLOW_RUN_PAGE_SIZE && all_runs.len() < parsed.total_count;
        if !more_on_server {
            truncated = false;
            break;
        }
        // Keep paginating whenever the current page still contains in-flight
        // runs (so 100+ parallel branches never lose active/settled runs).
        // Once a full page has zero in-flight runs, we have covered all active
        // runs plus a full page of recent settled history.
        if !page_has_in_flight {
            truncated = true;
            break;
        }
        if page >= MAX_WORKFLOW_RUN_PAGES {
            truncated = true;
            break;
        }
    }

    Ok((all_runs, truncated))
}

/// Attempts paginated REST workflow-run sync via the in-process `reqwest`
/// client with `ETag` caching. Returns `Ok(None)` when token resolution is
/// unavailable so `list_workflow_runs` falls back to `gh run list`.
pub fn try_fetch_workflow_runs_rest(
    remote: &GitHubRepoRef,
) -> Result<Option<(Vec<WorkflowRunInfo>, bool)>, CommandError> {
    let Some(token) = http_client::resolve_github_token(&remote.host) else {
        return Ok(None);
    };
    let transport = http_client::ReqwestGitHubTransport::build()?;
    let res = fetch_workflow_runs_with_transport(
        &transport,
        http_client::shared_etag_cache(),
        super::rate_limit::coordinator(),
        remote,
        token.as_str(),
    )?;
    Ok(Some(res))
}

// ---------------------------------------------------------------------------
// Aliased multi-PR detail, changed-file, and review-thread batching
// ---------------------------------------------------------------------------

/// Builds one aliased GraphQL query fetching detail, changed files, and review
/// threads for up to [`MAX_PR_ALIASES_PER_QUERY`] (100) pull requests.
pub fn build_batched_pr_details_query(pr_numbers: &[u64]) -> String {
    assert!(
        pr_numbers.len() <= MAX_PR_ALIASES_PER_QUERY,
        "chunk size must not exceed MAX_PR_ALIASES_PER_QUERY"
    );
    let mut query = String::from(
        "query BatchedPullRequestDetails($owner: String!, $name: String!) {\n\
         \x20 rateLimit { cost remaining limit resetAt }\n\
         \x20 repository(owner: $owner, name: $name) {\n",
    );
    for (idx, number) in pr_numbers.iter().enumerate() {
        query.push_str(&format!(
            "    pr_{idx}: pullRequest(number: {number}) {{\n\
             \x20     number title state url isDraft\n\
             \x20     author {{ login }}\n\
             \x20     headRefName baseRefName headRefOid\n\
             \x20     body additions deletions changedFiles\n\
             \x20     mergeable mergeStateStatus reviewDecision\n\
             \x20     commits(last: 1) {{\n\
             \x20       nodes {{ commit {{ statusCheckRollup {{ contexts(first: 100) {{\n\
             \x20         nodes {{ __typename ... on CheckRun {{ status conclusion }} ... on StatusContext {{ state }} }}\n\
             \x20       }} }} }} }}\n\
             \x20     }}\n\
             \x20     files(first: 100) {{\n\
             \x20       pageInfo {{ hasNextPage }}\n\
             \x20       nodes {{ path additions deletions }}\n\
             \x20     }}\n\
             \x20     reviewThreads(first: 100) {{\n\
             \x20       pageInfo {{ hasNextPage }}\n\
             \x20       nodes {{\n\
             \x20         id isResolved isOutdated path line\n\
             \x20         comments(first: 20) {{\n\
             \x20           nodes {{ databaseId author {{ login }} body createdAt }}\n\
             \x20         }}\n\
             \x20       }}\n\
             \x20     }}\n\
             \x20   }}\n"
        ));
    }
    query.push_str("  }\n}\n");
    query
}

#[derive(Debug, Deserialize)]
struct GqlBatchedPrNode {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    url: String,
    #[serde(rename = "isDraft", default)]
    is_draft: bool,
    author: Option<GqlLogin>,
    #[serde(rename = "headRefName", default)]
    head_ref_name: String,
    #[serde(rename = "baseRefName", default)]
    base_ref_name: String,
    #[serde(rename = "headRefOid", default)]
    head_ref_oid: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    additions: u64,
    #[serde(default)]
    deletions: u64,
    #[serde(rename = "changedFiles", default)]
    changed_files: u64,
    #[serde(default)]
    mergeable: String,
    #[serde(rename = "mergeStateStatus", default)]
    merge_state_status: String,
    #[serde(rename = "reviewDecision")]
    review_decision: Option<String>,
    commits: Option<GqlCommitConn>,
    files: Option<GqlFilesConn>,
    #[serde(rename = "reviewThreads")]
    review_threads: Option<GqlReviewThreadsConn>,
}

#[derive(Debug, Deserialize)]
struct GqlFilesConn {
    #[serde(rename = "pageInfo")]
    page_info: Option<GqlHasNextPage>,
    #[serde(default)]
    nodes: Vec<Option<GqlFileNode>>,
}

#[derive(Debug, Deserialize)]
struct GqlHasNextPage {
    #[serde(rename = "hasNextPage", default)]
    has_next_page: bool,
}

#[derive(Debug, Deserialize)]
struct GqlFileNode {
    #[serde(default)]
    path: String,
    #[serde(default)]
    additions: u64,
    #[serde(default)]
    deletions: u64,
}

#[derive(Debug, Deserialize)]
struct GqlReviewThreadsConn {
    #[serde(rename = "pageInfo")]
    page_info: Option<GqlHasNextPage>,
    #[serde(default)]
    nodes: Vec<Option<GqlReviewThreadNode>>,
}

#[derive(Debug, Deserialize)]
struct GqlReviewThreadNode {
    #[serde(default)]
    id: String,
    #[serde(rename = "isResolved", default)]
    is_resolved: bool,
    #[serde(rename = "isOutdated", default)]
    is_outdated: bool,
    #[serde(default)]
    path: String,
    line: Option<u64>,
    comments: Option<GqlThreadCommentsConn>,
}

#[derive(Debug, Deserialize)]
struct GqlThreadCommentsConn {
    #[serde(default)]
    nodes: Vec<Option<GqlThreadCommentNode>>,
}

#[derive(Debug, Deserialize)]
struct GqlThreadCommentNode {
    #[serde(rename = "databaseId", default)]
    database_id: u64,
    author: Option<GqlLogin>,
    #[serde(default)]
    body: String,
    #[serde(rename = "createdAt", default)]
    created_at: String,
}

fn map_batched_pr_node(pr: GqlBatchedPrNode) -> BatchedPullRequestDetail {
    let clean_body = sanitize_gh_body(&pr.body);
    let body_truncated = clean_body.len() > PR_BODY_DISPLAY_BYTES;
    let body = if body_truncated {
        let mut cut = PR_BODY_DISPLAY_BYTES;
        while !clean_body.is_char_boundary(cut) {
            cut -= 1;
        }
        clean_body[..cut].to_string()
    } else {
        clean_body
    };
    let rollup = extract_rollup_value(&pr.commits);
    let detail = PullRequestDetail {
        number: pr.number,
        title: sanitize_gh_title(&pr.title),
        state: pr.state,
        url: pr.url,
        is_draft: pr.is_draft,
        author: pr.author.map(|a| a.login).unwrap_or_default(),
        head_ref: pr.head_ref_name,
        base_ref: pr.base_ref_name,
        head_oid: pr.head_ref_oid,
        body,
        body_truncated,
        additions: pr.additions,
        deletions: pr.deletions,
        changed_files: pr.changed_files,
        mergeable: pr.mergeable,
        merge_state: pr.merge_state_status,
        review_decision: pr.review_decision.unwrap_or_default(),
        ci_status: summarize_checks(&rollup),
    };

    let (files, files_truncated) = match pr.files {
        Some(conn) => {
            let truncated = conn.page_info.is_some_and(|p| p.has_next_page);
            let files = conn
                .nodes
                .into_iter()
                .flatten()
                .map(|f| PullRequestChangedFile {
                    path: f.path,
                    additions: f.additions,
                    deletions: f.deletions,
                })
                .collect();
            (files, truncated)
        }
        None => (Vec::new(), false),
    };

    let (review_threads, review_threads_truncated) = match pr.review_threads {
        Some(conn) => {
            let truncated = conn.page_info.is_some_and(|p| p.has_next_page);
            let threads = conn
                .nodes
                .into_iter()
                .flatten()
                .map(|t| PullRequestReviewThread {
                    id: t.id,
                    is_resolved: t.is_resolved,
                    is_outdated: t.is_outdated,
                    path: t.path,
                    line: t.line,
                    comments: t
                        .comments
                        .map(|c| {
                            c.nodes
                                .into_iter()
                                .flatten()
                                .map(|cm| PullRequestThreadComment {
                                    id: cm.database_id,
                                    author: cm.author.map(|a| a.login).unwrap_or_default(),
                                    body: sanitize_gh_body(&cm.body),
                                    created_at: cm.created_at,
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                })
                .collect();
            (threads, truncated)
        }
        None => (Vec::new(), false),
    };

    BatchedPullRequestDetail {
        detail,
        files,
        files_truncated,
        review_threads,
        review_threads_truncated,
    }
}

/// Parses one aliased GraphQL response chunk into [`BatchedPullRequestDetail`]s.
pub fn parse_batched_pr_details_response(
    body: &[u8],
    chunk_len: usize,
) -> Result<Vec<BatchedPullRequestDetail>, String> {
    let val: Value = serde_json::from_slice(body)
        .map_err(|e| format!("could not parse batched PR GraphQL response: {e}"))?;
    let Some(repo_obj) = val
        .get("data")
        .and_then(|d| d.get("repository"))
        .and_then(Value::as_object)
    else {
        let msg = val
            .get("errors")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("GraphQL response omitted data.repository");
        return Err(msg.to_string());
    };

    let mut out = Vec::with_capacity(chunk_len);
    for idx in 0..chunk_len {
        let alias = format!("pr_{idx}");
        let Some(node_val) = repo_obj.get(&alias) else {
            continue;
        };
        if node_val.is_null() {
            continue;
        }
        let node: GqlBatchedPrNode = serde_json::from_value(node_val.clone())
            .map_err(|e| format!("could not decode aliased PR {alias}: {e}"))?;
        out.push(map_batched_pr_node(node));
    }
    Ok(out)
}

/// Fetches details, changed files, and review threads for any number of PRs
/// using aliased GraphQL queries capped at [`MAX_PR_ALIASES_PER_QUERY`] (100)
/// per query. Deduplicates and skips zero PR numbers.
pub fn batch_load_pull_request_details_with_transport(
    transport: &dyn GitHubHttpTransport,
    coordinator: &RateLimitCoordinator,
    remote: &GitHubRepoRef,
    pr_numbers: &[u64],
    token: &str,
) -> Result<Vec<BatchedPullRequestDetail>, CommandError> {
    let mut unique = Vec::new();
    let mut seen = HashSet::new();
    for &n in pr_numbers {
        if n > 0 && seen.insert(n) {
            unique.push(n);
        }
    }
    if unique.is_empty() {
        return Ok(Vec::new());
    }

    let mut results = Vec::with_capacity(unique.len());
    let variables = json!({
        "owner": remote.owner,
        "name": remote.name,
    });

    for chunk in unique.chunks(MAX_PR_ALIASES_PER_QUERY) {
        let query = build_batched_pr_details_query(chunk);
        let resp = http_client::graphql_post_with_transport(
            transport,
            coordinator,
            &remote.host,
            &query,
            &variables,
            token,
        )?;
        if resp.status == 401 {
            http_client::invalidate_cached_token(&remote.host);
            return Err(CommandError::from(
                "GitHub API authentication failed (HTTP 401)",
            ));
        }
        if resp.status != 200 {
            let msg = String::from_utf8_lossy(&resp.body);
            return Err(CommandError::from(bounded_error(format!(
                "GitHub batched PR detail query failed (HTTP {}): {}",
                resp.status,
                msg.trim()
            ))));
        }
        let parsed = parse_batched_pr_details_response(&resp.body, chunk.len())
            .map_err(CommandError::from)?;
        results.extend(parsed);
    }

    Ok(results)
}

/// Attempts batched PR detail/file/thread lookup via the in-process `reqwest`
/// client. Returns `Ok(None)` when token resolution is unavailable.
pub fn try_batch_load_pull_request_details(
    remote: &GitHubRepoRef,
    pr_numbers: &[u64],
) -> Result<Option<Vec<BatchedPullRequestDetail>>, CommandError> {
    let Some(token) = http_client::resolve_github_token(&remote.host) else {
        return Ok(None);
    };
    let transport = http_client::ReqwestGitHubTransport::build()?;
    let details = batch_load_pull_request_details_with_transport(
        &transport,
        super::rate_limit::coordinator(),
        remote,
        pr_numbers,
        token.as_str(),
    )?;
    Ok(Some(details))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::ci_watch_playbook::{
        CiAutoFixPlaybook, CiFailureEvent, CiPlaybookEngine, PlaybookEvaluation,
    };
    use crate::github::http_client::GitHubHttpResponse;
    use crate::github::GitHubRunsReport;
    use http::Method;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    fn sample_remote() -> GitHubRepoRef {
        GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            name: "fleet".into(),
        }
    }

    struct PaginatedPrTransport {
        total_prs: usize,
        requests: AtomicUsize,
    }

    impl GitHubHttpTransport for PaginatedPrTransport {
        fn send(
            &self,
            _method: Method,
            _url: &str,
            _bearer_token: &str,
            _if_none_match: Option<&str>,
            json_body: Option<&Value>,
        ) -> Result<GitHubHttpResponse, CommandError> {
            self.requests.fetch_add(1, Ordering::SeqCst);
            let cursor = json_body
                .and_then(|b| b.get("variables"))
                .and_then(|v| v.get("cursor"))
                .and_then(Value::as_str);
            let start: usize = cursor.and_then(|c| c.parse().ok()).unwrap_or(0);
            let end = (start + PR_GRAPHQL_PAGE_SIZE).min(self.total_prs);
            let has_next = end < self.total_prs;

            let nodes: Vec<Value> = (start..end)
                .map(|i| {
                    let num = (i + 1) as u64;
                    json!({
                        "number": num,
                        "title": format!("Agent PR #{num}"),
                        "state": "OPEN",
                        "headRefName": format!("agent/branch-{num}"),
                        "baseRefName": "main",
                        "url": format!("https://github.com/acme/fleet/pull/{num}"),
                        "isDraft": false,
                        "isCrossRepository": false,
                        "headRepositoryOwner": { "login": "acme" },
                        "createdAt": "2026-12-17T00:00:00Z",
                        "updatedAt": "2026-12-17T01:00:00Z",
                        "reviewDecision": "REVIEW_REQUIRED",
                        "reviews": { "nodes": [] },
                        "commits": {
                            "nodes": [{
                                "commit": {
                                    "statusCheckRollup": {
                                        "contexts": {
                                            "nodes": [{ "__typename": "CheckRun", "status": "COMPLETED", "conclusion": "SUCCESS" }]
                                        }
                                    }
                                }
                            }]
                        }
                    })
                })
                .collect();

            let payload = json!({
                "data": {
                    "rateLimit": {
                        "cost": 1,
                        "remaining": 4950,
                        "limit": 5000,
                        "resetAt": "2026-12-17T19:00:00Z"
                    },
                    "repository": {
                        "pullRequests": {
                            "pageInfo": {
                                "hasNextPage": has_next,
                                "endCursor": if has_next { json!(end.to_string()) } else { Value::Null }
                            },
                            "nodes": nodes
                        }
                    }
                }
            });

            Ok(GitHubHttpResponse {
                status: 200,
                body: serde_json::to_vec(&payload).unwrap(),
                etag: None,
                rate_limit_remaining: Some(4950),
                rate_limit_limit: Some(5000),
                rate_limit_reset: Some(1_797_534_000),
                from_cache_304: false,
            })
        }
    }

    #[test]
    fn cursor_paginated_graphql_fetches_all_150_open_prs_without_truncation() {
        let transport = PaginatedPrTransport {
            total_prs: 150,
            requests: AtomicUsize::new(0),
        };
        let coord = RateLimitCoordinator::default();
        let (prs, truncated) = fetch_open_pull_requests_with_transport(
            &transport,
            &coord,
            &sample_remote(),
            "ghp_test_token_1234567890",
        )
        .unwrap();

        assert_eq!(prs.len(), 150, "all 150 open PRs must be returned");
        assert!(!truncated, "150 PRs must not be marked truncated");
        assert_eq!(
            transport.requests.load(Ordering::SeqCst),
            2,
            "150 PRs must be fetched in 2 pages of 100"
        );
        assert_eq!(prs[0].number, 1);
        assert_eq!(prs[149].number, 150);
        assert_eq!(prs[149].ci_status, "success");

        let status = coord.status("github.com").expect("rate limit recorded");
        assert_eq!(status.graphql_remaining, Some(4950));
        assert_eq!(status.last_graphql_cost, Some(1));
    }

    struct PaginatedRunsTransport {
        runs: Vec<Value>,
    }

    impl GitHubHttpTransport for PaginatedRunsTransport {
        fn send(
            &self,
            _method: Method,
            url: &str,
            _bearer_token: &str,
            _if_none_match: Option<&str>,
            _json_body: Option<&Value>,
        ) -> Result<GitHubHttpResponse, CommandError> {
            let page: usize = url
                .split('?')
                .nth(1)
                .and_then(|q| {
                    q.split('&').find_map(|pair| {
                        let (k, v) = pair.split_once('=')?;
                        (k == "page").then(|| v.parse().ok()).flatten()
                    })
                })
                .unwrap_or(1);
            let start = (page - 1) * WORKFLOW_RUN_PAGE_SIZE;
            let end = (start + WORKFLOW_RUN_PAGE_SIZE).min(self.runs.len());
            let slice = if start < self.runs.len() {
                &self.runs[start..end]
            } else {
                &[]
            };
            let payload = json!({
                "total_count": self.runs.len(),
                "workflow_runs": slice,
            });
            Ok(GitHubHttpResponse {
                status: 200,
                body: serde_json::to_vec(&payload).unwrap(),
                etag: Some(format!(r#"W/"page-{page}""#)),
                rate_limit_remaining: Some(4900),
                rate_limit_limit: Some(5000),
                rate_limit_reset: Some(1_797_534_000),
                from_cache_304: false,
            })
        }
    }

    #[test]
    fn paginated_workflow_runs_deliver_all_100_concurrent_failures_to_observer_and_playbook() {
        // Tick 1: 100 concurrent runs in flight.
        let in_flight_runs: Vec<Value> = (1..=100)
            .map(|id| {
                json!({
                    "id": id,
                    "name": "CI",
                    "display_title": format!("Run #{id}"),
                    "status": "in_progress",
                    "conclusion": null,
                    "head_branch": format!("agent/task-{id}"),
                    "html_url": format!("https://github.com/acme/fleet/actions/runs/{id}"),
                    "created_at": "2026-12-17T00:00:00Z",
                    "run_started_at": "2026-12-17T00:00:05Z",
                    "updated_at": "2026-12-17T00:00:10Z",
                    "head_sha": format!("{id:040x}"),
                    "event": "push"
                })
            })
            .collect();

        // Tick 2: all 100 runs finish failed.
        let failed_runs: Vec<Value> = (1..=100)
            .map(|id| {
                json!({
                    "id": id,
                    "name": "CI",
                    "display_title": format!("Run #{id}"),
                    "status": "completed",
                    "conclusion": "failure",
                    "head_branch": format!("agent/task-{id}"),
                    "html_url": format!("https://github.com/acme/fleet/actions/runs/{id}"),
                    "created_at": "2026-12-17T00:00:00Z",
                    "run_started_at": "2026-12-17T00:00:05Z",
                    "updated_at": "2026-12-17T00:01:00Z",
                    "head_sha": format!("{id:040x}"),
                    "event": "push"
                })
            })
            .collect();

        let cache = EtagCache::default();
        let coord = RateLimitCoordinator::default();
        let remote = sample_remote();

        let t1 = PaginatedRunsTransport {
            runs: in_flight_runs,
        };
        let (runs_1, trunc_1) = fetch_workflow_runs_with_transport(
            &t1,
            &cache,
            &coord,
            &remote,
            "ghp_test_token_1234567890",
        )
        .unwrap();
        assert_eq!(runs_1.len(), 100);
        assert!(!trunc_1);

        let t2 = PaginatedRunsTransport { runs: failed_runs };
        let (runs_2, trunc_2) = fetch_workflow_runs_with_transport(
            &t2,
            &EtagCache::default(),
            &coord,
            &remote,
            "ghp_test_token_1234567890",
        )
        .unwrap();
        assert_eq!(runs_2.len(), 100);
        assert!(!trunc_2);

        // Observe both ticks through outcome::Observer and deliver every failed
        // run to ci_watch_playbook::evaluate_failure_event.
        let mut observer = outcome::Observer::default();
        let t0 = Instant::now();
        let report_1 = GitHubRunsReport {
            available: true,
            checked: true,
            cli_present: true,
            owner: remote.owner.clone(),
            repo: remote.name.clone(),
            runs: runs_1,
            truncated: trunc_1,
            error: None,
            went_red: Vec::new(),
            rate_limit: None,
        };
        let report_2 = GitHubRunsReport {
            available: true,
            checked: true,
            cli_present: true,
            owner: remote.owner.clone(),
            repo: remote.name.clone(),
            runs: runs_2,
            truncated: trunc_2,
            error: None,
            went_red: Vec::new(),
            rate_limit: None,
        };
        observer.observe("acme/fleet", &report_1.runs, report_1.truncated, t0);
        observer.observe(
            "acme/fleet",
            &report_2.runs,
            report_2.truncated,
            t0 + std::time::Duration::from_secs(10),
        );

        let finished = observer.take_pending(200);
        assert_eq!(
            finished.len(),
            100,
            "all 100 concurrent failed runs must be observed without dropping past 20"
        );

        let playbooks = vec![CiAutoFixPlaybook {
            id: "pb-ci".into(),
            name: "Auto-fix CI".into(),
            enabled: true,
            workflow_pattern: "CI".into(),
            check_pattern: "*".into(),
            branch_prefix: "agent/".into(),
            launcher: "claude".into(),
            instruction_template: "Fix the failing CI run.".into(),
            max_retries: 3,
            cooldown_secs: 60,
            labels: vec!["ci-auto-fix".into()],
        }];
        let mut engine = CiPlaybookEngine::new(playbooks);
        let mut triggered = 0usize;
        for item in finished {
            let event = CiFailureEvent {
                repo_path: "/repo".into(),
                run_id: item.run.id,
                workflow_name: item.run.name,
                check_name: item.run.title,
                branch: item.run.head_branch,
                head_sha: item.run.head_sha,
                conclusion: item.run.conclusion,
                outcome: item.run.outcome,
                run_url: item.run.url,
                raw_log: "test failed".into(),
                observed_at_secs: 1_700_000_100,
            };
            if matches!(engine.evaluate(&event), PlaybookEvaluation::Trigger(_)) {
                triggered += 1;
            }
        }
        assert_eq!(
            triggered, 100,
            "all 100 failed runs must trigger the auto-fix playbook"
        );
    }

    struct BatchedPrDetailTransport {
        queries: AtomicUsize,
    }

    impl GitHubHttpTransport for BatchedPrDetailTransport {
        fn send(
            &self,
            _method: Method,
            _url: &str,
            _bearer_token: &str,
            _if_none_match: Option<&str>,
            json_body: Option<&Value>,
        ) -> Result<GitHubHttpResponse, CommandError> {
            self.queries.fetch_add(1, Ordering::SeqCst);
            let query_str = json_body
                .and_then(|b| b.get("query"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let mut repo_map = serde_json::Map::new();
            for line in query_str.lines() {
                let trimmed = line.trim();
                if let Some((alias, rest)) = trimmed.split_once(": pullRequest(number: ") {
                    if let Some((num_str, _)) = rest.split_once(')') {
                        if let Ok(num) = num_str.parse::<u64>() {
                            repo_map.insert(
                                alias.to_string(),
                                json!({
                                    "number": num,
                                    "title": format!("PR #{num}"),
                                    "state": "OPEN",
                                    "url": format!("https://github.com/acme/fleet/pull/{num}"),
                                    "isDraft": false,
                                    "author": { "login": "bot" },
                                    "headRefName": format!("agent/{num}"),
                                    "baseRefName": "main",
                                    "headRefOid": format!("{num:040x}"),
                                    "body": "Automated change",
                                    "additions": 10,
                                    "deletions": 2,
                                    "changedFiles": 1,
                                    "mergeable": "MERGEABLE",
                                    "mergeStateStatus": "CLEAN",
                                    "reviewDecision": "APPROVED",
                                    "commits": { "nodes": [] },
                                    "files": {
                                        "pageInfo": { "hasNextPage": false },
                                        "nodes": [{ "path": "src/lib.rs", "additions": 10, "deletions": 2 }]
                                    },
                                    "reviewThreads": {
                                        "pageInfo": { "hasNextPage": false },
                                        "nodes": [{
                                            "id": format!("thread-{num}"),
                                            "isResolved": false,
                                            "isOutdated": false,
                                            "path": "src/lib.rs",
                                            "line": 12,
                                            "comments": {
                                                "nodes": [{
                                                    "databaseId": num * 10,
                                                    "author": { "login": "reviewer" },
                                                    "body": "Looks good",
                                                    "createdAt": "2026-12-17T00:00:00Z"
                                                }]
                                            }
                                        }]
                                    }
                                }),
                            );
                        }
                    }
                }
            }

            let payload = json!({
                "data": {
                    "rateLimit": {
                        "cost": 2,
                        "remaining": 4990,
                        "limit": 5000,
                        "resetAt": "2026-12-17T19:00:00Z"
                    },
                    "repository": repo_map
                }
            });
            Ok(GitHubHttpResponse {
                status: 200,
                body: serde_json::to_vec(&payload).unwrap(),
                etag: None,
                rate_limit_remaining: Some(4990),
                rate_limit_limit: Some(5000),
                rate_limit_reset: Some(1_797_534_000),
                from_cache_304: false,
            })
        }
    }

    #[test]
    fn batched_pr_details_issues_at_most_one_graphql_query_per_100_prs() {
        let transport = BatchedPrDetailTransport {
            queries: AtomicUsize::new(0),
        };
        let coord = RateLimitCoordinator::default();
        let numbers_100: Vec<u64> = (1..=100).collect();

        let details = batch_load_pull_request_details_with_transport(
            &transport,
            &coord,
            &sample_remote(),
            &numbers_100,
            "ghp_test_token_1234567890",
        )
        .unwrap();
        assert_eq!(details.len(), 100);
        assert_eq!(
            transport.queries.load(Ordering::SeqCst),
            1,
            "100 PRs must issue exactly 1 GraphQL query"
        );
        assert_eq!(details[0].files.len(), 1);
        assert_eq!(details[0].review_threads.len(), 1);
        assert_eq!(details[0].review_threads[0].comments[0].body, "Looks good");

        // 150 PRs -> 2 queries (100 + 50).
        transport.queries.store(0, Ordering::SeqCst);
        let numbers_150: Vec<u64> = (1..=150).collect();
        let details_150 = batch_load_pull_request_details_with_transport(
            &transport,
            &coord,
            &sample_remote(),
            &numbers_150,
            "ghp_test_token_1234567890",
        )
        .unwrap();
        assert_eq!(details_150.len(), 150);
        assert_eq!(
            transport.queries.load(Ordering::SeqCst),
            2,
            "150 PRs must issue exactly 2 GraphQL queries"
        );
    }
}
