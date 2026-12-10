//! Full-pane pull request review workspace backend:
//! - Batched, paginated GraphQL workspace fetch (`load_pr_workspace`)
//! - Paginated per-file REST diff loader (`fetch_pr_file_diff`)
//! - Guarded GraphQL mutations (`submit_pr_review`, `reply_pr_thread`, `resolve_pr_thread`)
//!
//! All `gh api` and `gh api graphql` calls use `api_host_flags(remote)` and
//! pass variables with `-f` (raw strings), never `-F`.

use crate::engine::git_cli::validate_repo;
use crate::engine::process::run_command_in;
use crate::github::{
    api_host_flags, bounded_error, capture_gh_api, capture_gh_args, capture_gh_graphql,
    discover_github_remote, gh_unavailable_reason, probe_gh_cli, sanitize_gh_body,
    sanitize_gh_title, summarize_checks, validate_gh_body, GitHubRepoRef, PrReviewVerdict,
    PR_BODY_DISPLAY_BYTES,
};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

/// Bounded pagination ceiling for GraphQL connections so huge pull requests
/// never exhaust memory or time out the workspace fetch.
pub const MAX_GRAPHQL_PAGES: usize = 10;

/// Bounded pagination ceiling for REST `/pulls/{number}/files` (10 * 100 = 1000 files).
pub const MAX_FILE_DIFF_PAGES: u32 = 10;

/// Per-file patch cap returned to the WebView (512 KiB per individual file, not per PR).
pub const MAX_SINGLE_FILE_PATCH_BYTES: usize = 512 * 1024;

/// Maximum inline review comments in a single batched `addPullRequestReview` mutation.
pub const MAX_INLINE_COMMENTS_PER_REVIEW: usize = 50;

const GRAPHQL_TIMEOUT: Duration = Duration::from_secs(45);
const REST_TIMEOUT: Duration = Duration::from_secs(45);
const MUTATION_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrCheckContext {
    pub name: String,
    pub status: String,
    pub conclusion: String,
    pub state: String,
    pub details_url: String,
    pub workflow_name: String,
    /// `"check_run"` or `"status_context"`.
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrIssueComment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub created_at: String,
    pub updated_at: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewSummary {
    pub id: String,
    pub author: String,
    pub state: String,
    pub body: String,
    pub submitted_at: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrThreadComment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub created_at: String,
    pub updated_at: String,
    pub url: String,
    pub diff_hunk: String,
    pub outdated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewThread {
    pub id: String,
    pub path: String,
    pub line: Option<u32>,
    pub original_line: Option<u32>,
    pub start_line: Option<u32>,
    /// `"RIGHT"` or `"LEFT"`.
    pub diff_side: String,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub is_collapsed: bool,
    pub comments: Vec<PrThreadComment>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrFileEntry {
    pub path: String,
    pub previous_path: Option<String>,
    pub status: String,
    pub additions: u64,
    pub deletions: u64,
    pub changes: u64,
    pub sha: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestWorkspaceData {
    pub number: u64,
    pub id: String,
    pub title: String,
    pub state: String,
    pub url: String,
    pub is_draft: bool,
    pub author: String,
    pub head_ref: String,
    pub base_ref: String,
    pub head_oid: String,
    pub body: String,
    pub body_truncated: bool,
    pub additions: u64,
    pub deletions: u64,
    pub changed_files: u64,
    pub mergeable: String,
    pub merge_state: String,
    pub review_decision: String,
    pub ci_status: String,
    pub created_at: String,
    pub updated_at: String,
    pub checks: Vec<PrCheckContext>,
    pub checks_truncated: bool,
    pub comments: Vec<PrIssueComment>,
    pub comments_truncated: bool,
    pub reviews: Vec<PrReviewSummary>,
    pub reviews_truncated: bool,
    pub threads: Vec<PrReviewThread>,
    pub threads_truncated: bool,
    pub files: Vec<PrFileEntry>,
    pub files_truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestFileDiff {
    pub number: u64,
    pub path: String,
    pub previous_path: Option<String>,
    pub status: String,
    pub additions: u64,
    pub deletions: u64,
    pub changes: u64,
    pub patch: String,
    pub binary: bool,
    pub patch_unavailable: bool,
    pub truncated: bool,
    pub total_bytes: usize,
    pub page: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrInlineReviewComment {
    pub path: String,
    pub line: u32,
    pub start_line: Option<u32>,
    /// `"RIGHT"` or `"LEFT"`.
    pub side: String,
    pub body: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SubmitPrReviewInput {
    pub number: u64,
    pub pull_request_id: String,
    pub head_oid: String,
    pub verdict: PrReviewVerdict,
    pub body: String,
    pub comments: Vec<PrInlineReviewComment>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewSubmitted {
    pub id: String,
    pub state: String,
    pub url: String,
    pub submitted_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrThreadResolution {
    pub thread_id: String,
    pub is_resolved: bool,
}

fn validate_graphql_node_id(label: &str, id: &str) -> Result<(), CommandError> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} ID must not be empty").into());
    }
    if trimmed.len() > 256
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '=' | '+' | '/'))
    {
        return Err(format!("Invalid {label} ID").into());
    }
    Ok(())
}

fn validate_commit_oid(head_oid: &str) -> Result<(), CommandError> {
    if !matches!(head_oid.len(), 40 | 64) || !head_oid.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("Review submission needs the head commit OID of the pull request".into());
    }
    Ok(())
}

fn validate_file_path(path: &str) -> Result<(), CommandError> {
    if path.trim().is_empty() {
        return Err("File path must not be empty".into());
    }
    if path.len() > 4096 || path.chars().any(|c| c.is_control()) {
        return Err("Invalid file path".into());
    }
    Ok(())
}

fn truncate_display_body(raw: &str) -> (String, bool) {
    let clean = sanitize_gh_body(raw);
    if clean.len() <= PR_BODY_DISPLAY_BYTES {
        return (clean, false);
    }
    let mut cut = PR_BODY_DISPLAY_BYTES;
    while cut > 0 && !clean.is_char_boundary(cut) {
        cut -= 1;
    }
    (clean[..cut].to_string(), true)
}

fn build_workspace_initial_query(number: u64) -> String {
    format!(
        r#"query($owner: String!, $name: String!) {{
  repository(owner: $owner, name: $name) {{
    pullRequest(number: {number}) {{
      id
      number
      title
      state
      url
      isDraft
      createdAt
      updatedAt
      author {{ login }}
      headRefName
      baseRefName
      headRefOid
      body
      additions
      deletions
      changedFiles
      mergeable
      mergeStateStatus
      reviewDecision
      commits(last: 1) {{
        nodes {{
          commit {{
            statusCheckRollup {{
              contexts(first: 100) {{
                pageInfo {{ hasNextPage endCursor }}
                nodes {{
                  __typename
                  ... on CheckRun {{
                    name
                    status
                    conclusion
                    detailsUrl
                    checkSuite {{ workflowRun {{ workflow {{ name }} }} }}
                  }}
                  ... on StatusContext {{
                    context
                    state
                    targetUrl
                  }}
                }}
              }}
            }}
          }}
        }}
      }}
      comments(first: 100) {{
        pageInfo {{ hasNextPage endCursor }}
        nodes {{
          id
          body
          createdAt
          updatedAt
          url
          author {{ login }}
        }}
      }}
      reviews(first: 100) {{
        pageInfo {{ hasNextPage endCursor }}
        nodes {{
          id
          state
          body
          submittedAt
          url
          author {{ login }}
        }}
      }}
      reviewThreads(first: 100) {{
        pageInfo {{ hasNextPage endCursor }}
        nodes {{
          id
          path
          line
          originalLine
          startLine
          diffSide
          isResolved
          isOutdated
          isCollapsed
          comments(first: 50) {{
            nodes {{
              id
              body
              createdAt
              updatedAt
              url
              diffHunk
              outdated
              author {{ login }}
            }}
          }}
        }}
      }}
      files(first: 100) {{
        pageInfo {{ hasNextPage endCursor }}
        nodes {{
          path
          changeType
          additions
          deletions
        }}
      }}
    }}
  }}
}}"#
    )
}

fn build_files_page_query(number: u64) -> String {
    format!(
        r#"query($owner: String!, $name: String!, $cursor: String!) {{
  repository(owner: $owner, name: $name) {{
    pullRequest(number: {number}) {{
      files(first: 100, after: $cursor) {{
        pageInfo {{ hasNextPage endCursor }}
        nodes {{
          path
          changeType
          additions
          deletions
        }}
      }}
    }}
  }}
}}"#
    )
}

fn build_checks_page_query(number: u64) -> String {
    format!(
        r#"query($owner: String!, $name: String!, $cursor: String!) {{
  repository(owner: $owner, name: $name) {{
    pullRequest(number: {number}) {{
      commits(last: 1) {{
        nodes {{
          commit {{
            statusCheckRollup {{
              contexts(first: 100, after: $cursor) {{
                pageInfo {{ hasNextPage endCursor }}
                nodes {{
                  __typename
                  ... on CheckRun {{
                    name
                    status
                    conclusion
                    detailsUrl
                    checkSuite {{ workflowRun {{ workflow {{ name }} }} }}
                  }}
                  ... on StatusContext {{
                    context
                    state
                    targetUrl
                  }}
                }}
              }}
            }}
          }}
        }}
      }}
    }}
  }}
}}"#
    )
}

fn build_threads_page_query(number: u64) -> String {
    format!(
        r#"query($owner: String!, $name: String!, $cursor: String!) {{
  repository(owner: $owner, name: $name) {{
    pullRequest(number: {number}) {{
      reviewThreads(first: 100, after: $cursor) {{
        pageInfo {{ hasNextPage endCursor }}
        nodes {{
          id
          path
          line
          originalLine
          startLine
          diffSide
          isResolved
          isOutdated
          isCollapsed
          comments(first: 50) {{
            nodes {{
              id
              body
              createdAt
              updatedAt
              url
              diffHunk
              outdated
              author {{ login }}
            }}
          }}
        }}
      }}
    }}
  }}
}}"#
    )
}

fn build_comments_page_query(number: u64) -> String {
    format!(
        r#"query($owner: String!, $name: String!, $cursor: String!) {{
  repository(owner: $owner, name: $name) {{
    pullRequest(number: {number}) {{
      comments(first: 100, after: $cursor) {{
        pageInfo {{ hasNextPage endCursor }}
        nodes {{
          id
          body
          createdAt
          updatedAt
          url
          author {{ login }}
        }}
      }}
    }}
  }}
}}"#
    )
}

fn build_reviews_page_query(number: u64) -> String {
    format!(
        r#"query($owner: String!, $name: String!, $cursor: String!) {{
  repository(owner: $owner, name: $name) {{
    pullRequest(number: {number}) {{
      reviews(first: 100, after: $cursor) {{
        pageInfo {{ hasNextPage endCursor }}
        nodes {{
          id
          state
          body
          submittedAt
          url
          author {{ login }}
        }}
      }}
    }}
  }}
}}"#
    )
}

/// Builds `gh api graphql` arguments with an explicit pagination cursor using
/// `-f` exclusively and `api_host_flags(remote)`.
pub(crate) fn gh_graphql_cursor_args(
    remote: &GitHubRepoRef,
    query: &str,
    cursor: &str,
) -> Vec<String> {
    let mut args = vec!["api".to_string(), "graphql".to_string()];
    for (key, value) in [
        ("owner", remote.owner.as_str()),
        ("name", remote.name.as_str()),
        ("cursor", cursor),
        ("query", query),
    ] {
        args.push("-f".to_string());
        args.push(format!("{key}={value}"));
    }
    args.extend(api_host_flags(remote));
    args
}

fn parse_graphql_envelope(stdout: &[u8]) -> Result<Value, CommandError> {
    let root: Value = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse GitHub GraphQL response: {e}"))?;
    if let Some(errors) = root.get("errors").and_then(Value::as_array) {
        if !errors.is_empty() {
            let messages: Vec<String> = errors
                .iter()
                .filter_map(|e| e.get("message").and_then(Value::as_str))
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty())
                .collect();
            let detail = if messages.is_empty() {
                "GitHub GraphQL returned an error".to_string()
            } else {
                messages.join("; ")
            };
            return Err(bounded_error(detail).into());
        }
    }
    Ok(root)
}

fn run_graphql_cursor_page(
    remote: &GitHubRepoRef,
    query: &str,
    cursor: &str,
) -> Result<Value, CommandError> {
    let args = gh_graphql_cursor_args(remote, query, cursor);
    let out = capture_gh_args(&args, GRAPHQL_TIMEOUT)?;
    if !out.success {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(bounded_error(stderr.trim().to_string()).into());
    }
    parse_graphql_envelope(&out.stdout)
}

fn page_info_next(connection: &Value) -> (bool, Option<String>) {
    let has_next = connection
        .pointer("/pageInfo/hasNextPage")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let cursor = connection
        .pointer("/pageInfo/endCursor")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from);
    (has_next, cursor)
}

fn str_field(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn author_login(v: &Value) -> String {
    v.pointer("/author/login")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn parse_check_nodes(connection: &Value) -> Vec<PrCheckContext> {
    let Some(nodes) = connection.get("nodes").and_then(Value::as_array) else {
        return Vec::new();
    };
    nodes
        .iter()
        .filter_map(|node| {
            let typename = node.get("__typename").and_then(Value::as_str).unwrap_or("");
            if typename == "StatusContext" || node.get("context").is_some() {
                let name = str_field(node, "context");
                if name.is_empty() {
                    return None;
                }
                let state = str_field(node, "state");
                Some(PrCheckContext {
                    name,
                    status: state.clone(),
                    conclusion: state.clone(),
                    state,
                    details_url: str_field(node, "targetUrl"),
                    workflow_name: String::new(),
                    kind: "status_context".to_string(),
                })
            } else {
                let name = str_field(node, "name");
                if name.is_empty() {
                    return None;
                }
                let status = str_field(node, "status");
                let conclusion = str_field(node, "conclusion");
                let state = if conclusion.is_empty() {
                    status.clone()
                } else {
                    conclusion.clone()
                };
                let workflow_name = node
                    .pointer("/checkSuite/workflowRun/workflow/name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                Some(PrCheckContext {
                    name,
                    status,
                    conclusion,
                    state,
                    details_url: str_field(node, "detailsUrl"),
                    workflow_name,
                    kind: "check_run".to_string(),
                })
            }
        })
        .collect()
}

fn parse_issue_comment_nodes(connection: &Value) -> Vec<PrIssueComment> {
    let Some(nodes) = connection.get("nodes").and_then(Value::as_array) else {
        return Vec::new();
    };
    nodes
        .iter()
        .filter_map(|node| {
            let id = str_field(node, "id");
            if id.is_empty() {
                return None;
            }
            Some(PrIssueComment {
                id,
                author: author_login(node),
                body: sanitize_gh_body(&str_field(node, "body")),
                created_at: str_field(node, "createdAt"),
                updated_at: str_field(node, "updatedAt"),
                url: str_field(node, "url"),
            })
        })
        .collect()
}

fn parse_review_nodes(connection: &Value) -> Vec<PrReviewSummary> {
    let Some(nodes) = connection.get("nodes").and_then(Value::as_array) else {
        return Vec::new();
    };
    nodes
        .iter()
        .filter_map(|node| {
            let id = str_field(node, "id");
            if id.is_empty() {
                return None;
            }
            Some(PrReviewSummary {
                id,
                author: author_login(node),
                state: str_field(node, "state"),
                body: sanitize_gh_body(&str_field(node, "body")),
                submitted_at: str_field(node, "submittedAt"),
                url: str_field(node, "url"),
            })
        })
        .collect()
}

fn parse_thread_comment_node(node: &Value) -> Option<PrThreadComment> {
    let id = str_field(node, "id");
    if id.is_empty() {
        return None;
    }
    Some(PrThreadComment {
        id,
        author: author_login(node),
        body: sanitize_gh_body(&str_field(node, "body")),
        created_at: str_field(node, "createdAt"),
        updated_at: str_field(node, "updatedAt"),
        url: str_field(node, "url"),
        diff_hunk: str_field(node, "diffHunk"),
        outdated: node
            .get("outdated")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

fn parse_thread_nodes(connection: &Value) -> Vec<PrReviewThread> {
    let Some(nodes) = connection.get("nodes").and_then(Value::as_array) else {
        return Vec::new();
    };
    nodes
        .iter()
        .filter_map(|node| {
            let id = str_field(node, "id");
            if id.is_empty() {
                return None;
            }
            let comments = node
                .pointer("/comments/nodes")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(parse_thread_comment_node).collect())
                .unwrap_or_default();
            let diff_side = match str_field(node, "diffSide").as_str() {
                "LEFT" => "LEFT".to_string(),
                _ => "RIGHT".to_string(),
            };
            Some(PrReviewThread {
                id,
                path: str_field(node, "path"),
                line: node
                    .get("line")
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok()),
                original_line: node
                    .get("originalLine")
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok()),
                start_line: node
                    .get("startLine")
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok()),
                diff_side,
                is_resolved: node
                    .get("isResolved")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                is_outdated: node
                    .get("isOutdated")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                is_collapsed: node
                    .get("isCollapsed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                comments,
            })
        })
        .collect()
}

fn normalize_file_status(raw: &str) -> String {
    match raw.to_ascii_uppercase().as_str() {
        "ADDED" => "added".to_string(),
        "DELETED" | "REMOVED" => "deleted".to_string(),
        "RENAMED" => "renamed".to_string(),
        "COPIED" => "copied".to_string(),
        "MODIFIED" | "CHANGED" => "modified".to_string(),
        other if !other.is_empty() => other.to_ascii_lowercase(),
        _ => "modified".to_string(),
    }
}

fn parse_file_nodes(connection: &Value) -> Vec<PrFileEntry> {
    let Some(nodes) = connection.get("nodes").and_then(Value::as_array) else {
        return Vec::new();
    };
    nodes
        .iter()
        .filter_map(|node| {
            let path = str_field(node, "path");
            if path.is_empty() {
                return None;
            }
            let additions = node.get("additions").and_then(Value::as_u64).unwrap_or(0);
            let deletions = node.get("deletions").and_then(Value::as_u64).unwrap_or(0);
            Some(PrFileEntry {
                path,
                previous_path: None,
                status: normalize_file_status(&str_field(node, "changeType")),
                additions,
                deletions,
                changes: additions.saturating_add(deletions),
                sha: String::new(),
            })
        })
        .collect()
}

fn summarize_check_contexts(checks: &[PrCheckContext]) -> String {
    if checks.is_empty() {
        return "none".to_string();
    }
    let as_values: Vec<Value> = checks
        .iter()
        .map(|c| {
            serde_json::json!({
                "state": c.state,
                "conclusion": c.conclusion,
                "status": c.status,
            })
        })
        .collect();
    summarize_checks(&Some(Value::Array(as_values)))
}

struct InitialWorkspacePage {
    data: PullRequestWorkspaceData,
    checks_next: (bool, Option<String>),
    comments_next: (bool, Option<String>),
    reviews_next: (bool, Option<String>),
    threads_next: (bool, Option<String>),
    files_next: (bool, Option<String>),
}

fn parse_workspace_initial_page(root: &Value) -> Result<InitialWorkspacePage, CommandError> {
    let pr = root
        .pointer("/data/repository/pullRequest")
        .filter(|v| !v.is_null())
        .ok_or_else(|| "Pull request was not found in GitHub GraphQL response".to_string())?;

    let (body, body_truncated) = truncate_display_body(&str_field(pr, "body"));

    let checks_conn = pr
        .pointer("/commits/nodes/0/commit/statusCheckRollup/contexts")
        .cloned()
        .unwrap_or(Value::Null);
    let checks = parse_check_nodes(&checks_conn);
    let checks_next = page_info_next(&checks_conn);

    let comments_conn = pr.get("comments").cloned().unwrap_or(Value::Null);
    let comments = parse_issue_comment_nodes(&comments_conn);
    let comments_next = page_info_next(&comments_conn);

    let reviews_conn = pr.get("reviews").cloned().unwrap_or(Value::Null);
    let reviews = parse_review_nodes(&reviews_conn);
    let reviews_next = page_info_next(&reviews_conn);

    let threads_conn = pr.get("reviewThreads").cloned().unwrap_or(Value::Null);
    let threads = parse_thread_nodes(&threads_conn);
    let threads_next = page_info_next(&threads_conn);

    let files_conn = pr.get("files").cloned().unwrap_or(Value::Null);
    let files = parse_file_nodes(&files_conn);
    let files_next = page_info_next(&files_conn);

    let ci_status = summarize_check_contexts(&checks);

    let data = PullRequestWorkspaceData {
        number: pr.get("number").and_then(Value::as_u64).unwrap_or(0),
        id: str_field(pr, "id"),
        title: sanitize_gh_title(&str_field(pr, "title")),
        state: str_field(pr, "state"),
        url: str_field(pr, "url"),
        is_draft: pr.get("isDraft").and_then(Value::as_bool).unwrap_or(false),
        author: author_login(pr),
        head_ref: str_field(pr, "headRefName"),
        base_ref: str_field(pr, "baseRefName"),
        head_oid: str_field(pr, "headRefOid"),
        body,
        body_truncated,
        additions: pr.get("additions").and_then(Value::as_u64).unwrap_or(0),
        deletions: pr.get("deletions").and_then(Value::as_u64).unwrap_or(0),
        changed_files: pr.get("changedFiles").and_then(Value::as_u64).unwrap_or(0),
        mergeable: str_field(pr, "mergeable"),
        merge_state: str_field(pr, "mergeStateStatus"),
        review_decision: str_field(pr, "reviewDecision"),
        ci_status,
        created_at: str_field(pr, "createdAt"),
        updated_at: str_field(pr, "updatedAt"),
        checks,
        checks_truncated: checks_next.0,
        comments,
        comments_truncated: comments_next.0,
        reviews,
        reviews_truncated: reviews_next.0,
        threads,
        threads_truncated: threads_next.0,
        files,
        files_truncated: files_next.0,
    };

    Ok(InitialWorkspacePage {
        data,
        checks_next,
        comments_next,
        reviews_next,
        threads_next,
        files_next,
    })
}

/// Fetches the complete PR review workspace payload via batched, bounded
/// GraphQL queries.
pub fn load_pr_workspace(
    repo_path: &str,
    number: u64,
) -> Result<PullRequestWorkspaceData, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let _repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;

    let initial_query = build_workspace_initial_query(number);
    let initial_out = capture_gh_graphql(&remote, &initial_query, GRAPHQL_TIMEOUT)?;
    if !initial_out.success {
        let stderr = String::from_utf8_lossy(&initial_out.stderr);
        return Err(bounded_error(stderr.trim().to_string()).into());
    }
    let root = parse_graphql_envelope(&initial_out.stdout)?;
    let mut page = parse_workspace_initial_page(&root)?;

    // Paginate files manifest (up to MAX_GRAPHQL_PAGES).
    let (mut has_next, mut cursor) = page.files_next;
    let mut pages_fetched = 1usize;
    let files_query = build_files_page_query(number);
    while has_next && pages_fetched < MAX_GRAPHQL_PAGES {
        let Some(c) = cursor.take() else { break };
        let next_root = run_graphql_cursor_page(&remote, &files_query, &c)?;
        if let Some(conn) = next_root.pointer("/data/repository/pullRequest/files") {
            page.data.files.extend(parse_file_nodes(conn));
            (has_next, cursor) = page_info_next(conn);
        } else {
            has_next = false;
        }
        pages_fetched += 1;
    }
    page.data.files_truncated = has_next;

    // Paginate CI checks.
    let (mut has_next, mut cursor) = page.checks_next;
    let mut pages_fetched = 1usize;
    let checks_query = build_checks_page_query(number);
    while has_next && pages_fetched < MAX_GRAPHQL_PAGES {
        let Some(c) = cursor.take() else { break };
        let next_root = run_graphql_cursor_page(&remote, &checks_query, &c)?;
        if let Some(conn) = next_root.pointer(
            "/data/repository/pullRequest/commits/nodes/0/commit/statusCheckRollup/contexts",
        ) {
            page.data.checks.extend(parse_check_nodes(conn));
            (has_next, cursor) = page_info_next(conn);
        } else {
            has_next = false;
        }
        pages_fetched += 1;
    }
    page.data.checks_truncated = has_next;
    page.data.ci_status = summarize_check_contexts(&page.data.checks);

    // Paginate review threads.
    let (mut has_next, mut cursor) = page.threads_next;
    let mut pages_fetched = 1usize;
    let threads_query = build_threads_page_query(number);
    while has_next && pages_fetched < MAX_GRAPHQL_PAGES {
        let Some(c) = cursor.take() else { break };
        let next_root = run_graphql_cursor_page(&remote, &threads_query, &c)?;
        if let Some(conn) = next_root.pointer("/data/repository/pullRequest/reviewThreads") {
            page.data.threads.extend(parse_thread_nodes(conn));
            (has_next, cursor) = page_info_next(conn);
        } else {
            has_next = false;
        }
        pages_fetched += 1;
    }
    page.data.threads_truncated = has_next;

    // Paginate issue comments.
    let (mut has_next, mut cursor) = page.comments_next;
    let mut pages_fetched = 1usize;
    let comments_query = build_comments_page_query(number);
    while has_next && pages_fetched < MAX_GRAPHQL_PAGES {
        let Some(c) = cursor.take() else { break };
        let next_root = run_graphql_cursor_page(&remote, &comments_query, &c)?;
        if let Some(conn) = next_root.pointer("/data/repository/pullRequest/comments") {
            page.data.comments.extend(parse_issue_comment_nodes(conn));
            (has_next, cursor) = page_info_next(conn);
        } else {
            has_next = false;
        }
        pages_fetched += 1;
    }
    page.data.comments_truncated = has_next;

    // Paginate reviews.
    let (mut has_next, mut cursor) = page.reviews_next;
    let mut pages_fetched = 1usize;
    let reviews_query = build_reviews_page_query(number);
    while has_next && pages_fetched < MAX_GRAPHQL_PAGES {
        let Some(c) = cursor.take() else { break };
        let next_root = run_graphql_cursor_page(&remote, &reviews_query, &c)?;
        if let Some(conn) = next_root.pointer("/data/repository/pullRequest/reviews") {
            page.data.reviews.extend(parse_review_nodes(conn));
            (has_next, cursor) = page_info_next(conn);
        } else {
            has_next = false;
        }
        pages_fetched += 1;
    }
    page.data.reviews_truncated = has_next;

    Ok(page.data)
}

/// REST endpoint for one page of pull request files.
pub(crate) fn pr_files_rest_endpoint(remote: &GitHubRepoRef, number: u64, page: u32) -> String {
    format!(
        "repos/{}/{}/pulls/{number}/files?per_page=100&page={page}",
        remote.owner, remote.name
    )
}

#[derive(Debug, Deserialize)]
struct RestPrFile {
    filename: String,
    #[serde(default)]
    previous_filename: Option<String>,
    #[serde(default)]
    status: String,
    #[serde(default)]
    additions: u64,
    #[serde(default)]
    deletions: u64,
    #[serde(default)]
    changes: u64,
    #[serde(default)]
    patch: Option<String>,
}

/// Wraps a GitHub REST per-file `patch` hunk string in a synthetic git unified
/// diff header so `UnifiedPatchView` / `splitUnifiedPatch` parses status,
/// paths, hunks, and line numbers identically to `gh pr diff`.
pub(crate) fn synthesize_unified_file_patch(
    path: &str,
    previous_path: Option<&str>,
    status: &str,
    raw_patch: &str,
) -> String {
    let old_name = previous_path.unwrap_or(path);
    let mut out = String::with_capacity(raw_patch.len() + path.len() * 4 + 128);
    out.push_str(&format!("diff --git a/{old_name} b/{path}\n"));
    match status {
        "added" => {
            out.push_str("new file mode 100644\n");
            out.push_str("--- /dev/null\n");
            out.push_str(&format!("+++ b/{path}\n"));
        }
        "deleted" => {
            out.push_str("deleted file mode 100644\n");
            out.push_str(&format!("--- a/{old_name}\n"));
            out.push_str("+++ /dev/null\n");
        }
        "renamed" => {
            out.push_str(&format!("rename from {old_name}\n"));
            out.push_str(&format!("rename to {path}\n"));
            out.push_str(&format!("--- a/{old_name}\n"));
            out.push_str(&format!("+++ b/{path}\n"));
        }
        _ => {
            out.push_str(&format!("--- a/{old_name}\n"));
            out.push_str(&format!("+++ b/{path}\n"));
        }
    }
    out.push_str(raw_patch);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn bound_single_file_patch(raw: &str) -> (String, bool, usize) {
    let total_bytes = raw.len();
    if total_bytes <= MAX_SINGLE_FILE_PATCH_BYTES {
        return (raw.to_string(), false, total_bytes);
    }
    let mut end = MAX_SINGLE_FILE_PATCH_BYTES;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    let line_cut = raw[..end].rfind('\n').filter(|pos| *pos > 0).unwrap_or(end);
    (raw[..line_cut].to_string(), true, total_bytes)
}

fn build_file_diff(number: u64, page: u32, item: RestPrFile) -> PullRequestFileDiff {
    let status = normalize_file_status(&item.status);
    match item.patch {
        Some(raw_hunks) if !raw_hunks.is_empty() => {
            let full = synthesize_unified_file_patch(
                &item.filename,
                item.previous_filename.as_deref(),
                &status,
                &raw_hunks,
            );
            let (patch, truncated, total_bytes) = bound_single_file_patch(&full);
            PullRequestFileDiff {
                number,
                path: item.filename,
                previous_path: item.previous_filename,
                status,
                additions: item.additions,
                deletions: item.deletions,
                changes: item.changes,
                patch,
                binary: false,
                patch_unavailable: false,
                truncated,
                total_bytes,
                page,
            }
        }
        _ => {
            let binary = item.changes == 0
                && item.additions == 0
                && item.deletions == 0
                && status != "renamed";
            PullRequestFileDiff {
                number,
                path: item.filename,
                previous_path: item.previous_filename,
                status,
                additions: item.additions,
                deletions: item.deletions,
                changes: item.changes,
                patch: String::new(),
                binary,
                patch_unavailable: !binary,
                truncated: false,
                total_bytes: 0,
                page,
            }
        }
    }
}

/// Loads one file's diff from `gh api repos/{owner}/{repo}/pulls/{number}/files`,
/// paginating cleanly past the 512 KiB monolithic diff limit.
pub fn fetch_pr_file_diff(
    repo_path: &str,
    number: u64,
    file_path: &str,
    page_hint: Option<u32>,
) -> Result<PullRequestFileDiff, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    validate_file_path(file_path)?;
    let _repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;

    let mut pages_to_check: Vec<u32> = Vec::new();
    let hinted = page_hint.unwrap_or(1).clamp(1, MAX_FILE_DIFF_PAGES);
    pages_to_check.push(hinted);
    for p in 1..=MAX_FILE_DIFF_PAGES {
        if p != hinted {
            pages_to_check.push(p);
        }
    }

    for page in pages_to_check {
        let endpoint = pr_files_rest_endpoint(&remote, number, page);
        let out = capture_gh_api(&remote, &endpoint, REST_TIMEOUT)?;
        if !out.success {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(bounded_error(stderr.trim().to_string()).into());
        }
        let items: Vec<RestPrFile> = serde_json::from_slice(&out.stdout)
            .map_err(|e| format!("could not parse GitHub pull request files page {page}: {e}"))?;
        let page_len = items.len();
        if let Some(found) = items.into_iter().find(|f| f.filename == file_path) {
            return Ok(build_file_diff(number, page, found));
        }
        // If we started from page 1 and reached a short page, no further pages exist.
        if page == 1 && page_len < 100 && hinted == 1 {
            break;
        }
        // When scanning sequentially after a hint miss, stop once a page is empty.
        if page != hinted && page_len == 0 {
            break;
        }
    }

    Err(format!("File {file_path} was not found in pull request #{number}").into())
}

/// Builds the exact argv for `addPullRequestReview` (verdict + summary + inline
/// comments pinned to `head_oid`). Uses `api_host_flags(remote)` and `-f` only.
pub fn submit_review_argv(
    remote: &GitHubRepoRef,
    input: &SubmitPrReviewInput,
) -> Result<Vec<String>, CommandError> {
    if input.number == 0 {
        return Err("Invalid pull request number".into());
    }
    validate_graphql_node_id("Pull request", &input.pull_request_id)?;
    validate_commit_oid(&input.head_oid)?;
    validate_gh_body("Review", &input.body)?;

    if input.comments.len() > MAX_INLINE_COMMENTS_PER_REVIEW {
        return Err(format!(
            "A single review can include at most {MAX_INLINE_COMMENTS_PER_REVIEW} inline comments"
        )
        .into());
    }
    if !matches!(input.verdict, PrReviewVerdict::Approve)
        && input.body.trim().is_empty()
        && input.comments.is_empty()
    {
        return Err(
            "A review that comments or requests changes needs a summary or at least one inline comment"
                .into(),
        );
    }

    let event = match input.verdict {
        PrReviewVerdict::Approve => "APPROVE",
        PrReviewVerdict::RequestChanges => "REQUEST_CHANGES",
        PrReviewVerdict::Comment => "COMMENT",
    };

    let mut var_decls = vec![
        "$prId: ID!".to_string(),
        "$commitOid: GitObjectID!".to_string(),
        "$body: String!".to_string(),
    ];
    let mut thread_entries = Vec::with_capacity(input.comments.len());
    let mut var_values: Vec<(String, String)> = vec![
        ("prId".to_string(), input.pull_request_id.trim().to_string()),
        ("commitOid".to_string(), input.head_oid.clone()),
        ("body".to_string(), input.body.clone()),
    ];

    for (idx, comment) in input.comments.iter().enumerate() {
        validate_file_path(&comment.path)?;
        if comment.line == 0 {
            return Err("Inline comment line must be positive".into());
        }
        if comment.body.trim().is_empty() {
            return Err("Inline comment body must not be empty".into());
        }
        validate_gh_body("Inline review comment", &comment.body)?;
        let side = match comment.side.to_ascii_uppercase().as_str() {
            "LEFT" => "LEFT",
            _ => "RIGHT",
        };
        let path_var = format!("path_{idx}");
        let body_var = format!("body_{idx}");
        var_decls.push(format!("${path_var}: String!"));
        var_decls.push(format!("${body_var}: String!"));
        var_values.push((path_var.clone(), comment.path.clone()));
        var_values.push((body_var.clone(), comment.body.clone()));

        let mut fields = vec![
            format!("path: ${path_var}"),
            format!("line: {}", comment.line),
            format!("side: {side}"),
            format!("body: ${body_var}"),
        ];
        if let Some(start) = comment.start_line {
            if start > 0 && start < comment.line {
                fields.push(format!("startLine: {start}"));
                fields.push(format!("startSide: {side}"));
            }
        }
        thread_entries.push(format!("{{ {} }}", fields.join(", ")));
    }

    let threads_clause = if thread_entries.is_empty() {
        String::new()
    } else {
        format!(", threads: [{}]", thread_entries.join(", "))
    };

    let mutation = format!(
        "mutation({}) {{ addPullRequestReview(input: {{ pullRequestId: $prId, commitOID: $commitOid, event: {event}, body: $body{threads_clause} }}) {{ pullRequestReview {{ id state url submittedAt }} }} }}",
        var_decls.join(", ")
    );

    let mut args = vec!["gh".to_string(), "api".to_string(), "graphql".to_string()];
    args.push("-f".to_string());
    args.push(format!("query={mutation}"));
    for (k, v) in var_values {
        args.push("-f".to_string());
        args.push(format!("{k}={v}"));
    }
    args.extend(api_host_flags(remote));
    Ok(args)
}

/// Builds the exact argv for `addPullRequestReviewThreadReply`.
/// Uses `api_host_flags(remote)` and `-f` only.
pub fn reply_thread_argv(
    remote: &GitHubRepoRef,
    thread_id: &str,
    body: &str,
) -> Result<Vec<String>, CommandError> {
    validate_graphql_node_id("Review thread", thread_id)?;
    if body.trim().is_empty() {
        return Err("Reply body must not be empty".into());
    }
    validate_gh_body("Thread reply", body)?;

    let mutation = "mutation($threadId: ID!, $body: String!) { addPullRequestReviewThreadReply(input: { pullRequestReviewThreadId: $threadId, body: $body }) { comment { id body createdAt updatedAt url diffHunk outdated author { login } } } }";

    let mut args = vec!["gh".to_string(), "api".to_string(), "graphql".to_string()];
    for (k, v) in [
        ("query", mutation),
        ("threadId", thread_id.trim()),
        ("body", body),
    ] {
        args.push("-f".to_string());
        args.push(format!("{k}={v}"));
    }
    args.extend(api_host_flags(remote));
    Ok(args)
}

/// Builds the exact argv for `resolveReviewThread` or `unresolveReviewThread`.
/// Uses `api_host_flags(remote)` and `-f` only.
pub fn resolve_thread_argv(
    remote: &GitHubRepoRef,
    thread_id: &str,
    resolve: bool,
) -> Result<Vec<String>, CommandError> {
    validate_graphql_node_id("Review thread", thread_id)?;
    let op = if resolve {
        "resolveReviewThread"
    } else {
        "unresolveReviewThread"
    };
    let mutation = format!(
        "mutation($threadId: ID!) {{ {op}(input: {{ threadId: $threadId }}) {{ thread {{ id isResolved }} }} }}"
    );

    let mut args = vec!["gh".to_string(), "api".to_string(), "graphql".to_string()];
    args.push("-f".to_string());
    args.push(format!("query={mutation}"));
    args.push("-f".to_string());
    args.push(format!("threadId={}", thread_id.trim()));
    args.extend(api_host_flags(remote));
    Ok(args)
}

/// Runs an argv built by one of the mutation builders above — the exact argv
/// the command gate judged.
fn run_guarded_gh_api(repo_path: &str, argv: &[String]) -> Result<Vec<u8>, CommandError> {
    let repo = validate_repo(repo_path)?;
    if argv.first().map(String::as_str) != Some("gh")
        || argv.get(1).map(String::as_str) != Some("api")
    {
        return Err("Not a GitHub API command".into());
    }
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let refs: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
    run_command_in("gh", &refs, MUTATION_TIMEOUT, Some(&repo))
        .map_err(|e| e.wrap(|e| bounded_error(e.to_string())))
}

pub fn parse_submit_review_response(stdout: &[u8]) -> Result<PrReviewSubmitted, CommandError> {
    let root = parse_graphql_envelope(stdout)?;
    let review = root
        .pointer("/data/addPullRequestReview/pullRequestReview")
        .filter(|v| !v.is_null())
        .ok_or_else(|| "GitHub did not return the submitted review".to_string())?;
    Ok(PrReviewSubmitted {
        id: str_field(review, "id"),
        state: str_field(review, "state"),
        url: str_field(review, "url"),
        submitted_at: str_field(review, "submittedAt"),
    })
}

pub fn parse_reply_thread_response(stdout: &[u8]) -> Result<PrThreadComment, CommandError> {
    let root = parse_graphql_envelope(stdout)?;
    let comment = root
        .pointer("/data/addPullRequestReviewThreadReply/comment")
        .filter(|v| !v.is_null())
        .ok_or_else(|| "GitHub did not return the reply comment".to_string())?;
    parse_thread_comment_node(comment)
        .ok_or_else(|| "GitHub returned an incomplete reply comment".into())
}

pub fn parse_resolve_thread_response(
    stdout: &[u8],
    resolve: bool,
) -> Result<PrThreadResolution, CommandError> {
    let root = parse_graphql_envelope(stdout)?;
    let op = if resolve {
        "resolveReviewThread"
    } else {
        "unresolveReviewThread"
    };
    let thread = root
        .pointer(&format!("/data/{op}/thread"))
        .filter(|v| !v.is_null())
        .ok_or_else(|| "GitHub did not return the updated review thread".to_string())?;
    Ok(PrThreadResolution {
        thread_id: str_field(thread, "id"),
        is_resolved: thread
            .get("isResolved")
            .and_then(Value::as_bool)
            .unwrap_or(resolve),
    })
}

pub fn run_submit_review(
    repo_path: &str,
    argv: &[String],
) -> Result<PrReviewSubmitted, CommandError> {
    let stdout = run_guarded_gh_api(repo_path, argv)?;
    parse_submit_review_response(&stdout)
}

pub fn run_reply_thread(repo_path: &str, argv: &[String]) -> Result<PrThreadComment, CommandError> {
    let stdout = run_guarded_gh_api(repo_path, argv)?;
    parse_reply_thread_response(&stdout)
}

pub fn run_resolve_thread(
    repo_path: &str,
    argv: &[String],
    resolve: bool,
) -> Result<PrThreadResolution, CommandError> {
    let stdout = run_guarded_gh_api(repo_path, argv)?;
    parse_resolve_thread_response(&stdout, resolve)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn github_remote(host: &str) -> GitHubRepoRef {
        GitHubRepoRef {
            host: host.to_string(),
            owner: "acme".to_string(),
            name: "waylode".to_string(),
        }
    }

    #[test]
    fn cursor_args_use_dash_f_and_pin_ghe_hostname() {
        let ghe = github_remote("git.corp.example");
        let args = gh_graphql_cursor_args(&ghe, "query { viewer { login } }", "CUR123");
        assert!(!args.iter().any(|a| a == "-F"), "must never use -F");
        assert!(args.windows(2).any(|w| w == ["-f", "cursor=CUR123"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--hostname", "git.corp.example"]));
    }

    #[test]
    fn submit_review_argv_pins_head_oid_and_uses_only_dash_f() {
        let ghe = github_remote("ghe.internal");
        let input = SubmitPrReviewInput {
            number: 42,
            pull_request_id: "PR_kwDOAA123".to_string(),
            head_oid: "a".repeat(40),
            verdict: PrReviewVerdict::RequestChanges,
            body: "Please address inline comments.".to_string(),
            comments: vec![PrInlineReviewComment {
                path: "src/auth.ts".to_string(),
                line: 24,
                start_line: Some(20),
                side: "RIGHT".to_string(),
                body: "Handle null token".to_string(),
            }],
        };

        let argv = submit_review_argv(&ghe, &input).expect("valid submit review argv");
        assert_eq!(argv[0], "gh");
        assert_eq!(argv[1], "api");
        assert_eq!(argv[2], "graphql");
        assert!(!argv.iter().any(|a| a == "-F"), "must never use -F");
        assert!(argv.windows(2).any(|w| w == ["--hostname", "ghe.internal"]));
        assert!(argv.iter().any(|a| a == "prId=PR_kwDOAA123"));
        assert!(argv
            .iter()
            .any(|a| a == &format!("commitOid={}", "a".repeat(40))));
        assert!(argv.iter().any(|a| a == "path_0=src/auth.ts"));
        assert!(argv.iter().any(|a| a == "body_0=Handle null token"));
        let query_arg = argv.iter().find(|a| a.starts_with("query=")).unwrap();
        assert!(query_arg.contains("event: REQUEST_CHANGES"));
        assert!(query_arg.contains("line: 24"));
        assert!(query_arg.contains("startLine: 20"));
        assert!(query_arg.contains("side: RIGHT"));
    }

    #[test]
    fn submit_review_rejects_empty_comment_verdict_without_inline_comments() {
        let remote = github_remote("github.com");
        let input = SubmitPrReviewInput {
            number: 1,
            pull_request_id: "PR_1".to_string(),
            head_oid: "b".repeat(40),
            verdict: PrReviewVerdict::Comment,
            body: "   ".to_string(),
            comments: vec![],
        };
        assert!(submit_review_argv(&remote, &input).is_err());
    }

    #[test]
    fn reply_and_resolve_argv_use_dash_f_and_host_flags() {
        let ghe = github_remote("git.enterprise.local");
        let reply = reply_thread_argv(&ghe, "PRRT_abc123", "Fixed in latest commit")
            .expect("valid reply argv");
        assert!(!reply.iter().any(|a| a == "-F"));
        assert!(reply
            .windows(2)
            .any(|w| w == ["--hostname", "git.enterprise.local"]));
        assert!(reply.iter().any(|a| a == "threadId=PRRT_abc123"));
        assert!(reply.iter().any(|a| a == "body=Fixed in latest commit"));

        let resolve = resolve_thread_argv(&ghe, "PRRT_abc123", true).expect("valid resolve argv");
        assert!(!resolve.iter().any(|a| a == "-F"));
        assert!(resolve
            .iter()
            .any(|a| a.starts_with("query=") && a.contains("resolveReviewThread")));

        let unresolve =
            resolve_thread_argv(&ghe, "PRRT_abc123", false).expect("valid unresolve argv");
        assert!(unresolve
            .iter()
            .any(|a| a.starts_with("query=") && a.contains("unresolveReviewThread")));
    }

    #[test]
    fn parse_workspace_initial_page_extracts_checks_threads_and_files() {
        let payload: serde_json::Value = serde_json::from_str(
            r#"{
            "data": {
                "repository": {
                    "pullRequest": {
                        "id": "PR_kwDO1",
                        "number": 19,
                        "title": "Add PR workspace",
                        "state": "OPEN",
                        "url": "https://github.com/acme/waylode/pull/19",
                        "isDraft": false,
                        "createdAt": "2026-10-01T10:00:00Z",
                        "updatedAt": "2026-10-01T12:00:00Z",
                        "author": { "login": "ada" },
                        "headRefName": "feat/pr-workspace",
                        "baseRefName": "main",
                        "headRefOid": "cccccccccccccccccccccccccccccccccccccccc",
                        "body": "Summary body",
                        "additions": 120,
                        "deletions": 15,
                        "changedFiles": 2,
                        "mergeable": "MERGEABLE",
                        "mergeStateStatus": "CLEAN",
                        "reviewDecision": "REVIEW_REQUIRED",
                        "commits": {
                            "nodes": [{
                                "commit": {
                                    "statusCheckRollup": {
                                        "contexts": {
                                            "pageInfo": { "hasNextPage": false, "endCursor": null },
                                            "nodes": [
                                                {
                                                    "__typename": "CheckRun",
                                                    "name": "vitest",
                                                    "status": "COMPLETED",
                                                    "conclusion": "FAILURE",
                                                    "detailsUrl": "https://github.com/acme/waylode/actions/runs/1/job/2",
                                                    "checkSuite": { "workflowRun": { "workflow": { "name": "CI" } } }
                                                },
                                                {
                                                    "__typename": "StatusContext",
                                                    "context": "license/cla",
                                                    "state": "SUCCESS",
                                                    "targetUrl": "https://cla.example/19"
                                                }
                                            ]
                                        }
                                    }
                                }
                            }]
                        },
                        "comments": {
                            "pageInfo": { "hasNextPage": false, "endCursor": null },
                            "nodes": [{
                                "id": "IC_1",
                                "body": "Looks promising",
                                "createdAt": "2026-10-01T10:30:00Z",
                                "updatedAt": "2026-10-01T10:30:00Z",
                                "url": "https://github.com/acme/waylode/pull/19#issuecomment-1",
                                "author": { "login": "grace" }
                            }]
                        },
                        "reviews": {
                            "pageInfo": { "hasNextPage": false, "endCursor": null },
                            "nodes": [{
                                "id": "PRR_1",
                                "state": "COMMENTED",
                                "body": "Left one inline note",
                                "submittedAt": "2026-10-01T11:00:00Z",
                                "url": "https://github.com/acme/waylode/pull/19#pullrequestreview-1",
                                "author": { "login": "linus" }
                            }]
                        },
                        "reviewThreads": {
                            "pageInfo": { "hasNextPage": false, "endCursor": null },
                            "nodes": [{
                                "id": "PRRT_1",
                                "path": "src/lib/auth.ts",
                                "line": 42,
                                "originalLine": 42,
                                "startLine": null,
                                "diffSide": "RIGHT",
                                "isResolved": false,
                                "isOutdated": false,
                                "isCollapsed": false,
                                "comments": {
                                    "nodes": [{
                                        "id": "PRRC_1",
                                        "body": "Guard against empty token",
                                        "createdAt": "2026-10-01T11:00:00Z",
                                        "updatedAt": "2026-10-01T11:00:00Z",
                                        "url": "https://github.com/acme/waylode/pull/19#discussion_r1",
                                        "diffHunk": "@@ -40,2 +40,3 @@",
                                        "outdated": false,
                                        "author": { "login": "linus" }
                                    }]
                                }
                            }]
                        },
                        "files": {
                            "pageInfo": { "hasNextPage": true, "endCursor": "F_CUR" },
                            "nodes": [{
                                "path": "src/lib/auth.ts",
                                "changeType": "MODIFIED",
                                "additions": 100,
                                "deletions": 10
                            }]
                        }
                    }
                }
            }
        }"#,
        )
        .expect("valid fixture json");

        let parsed = parse_workspace_initial_page(&payload).expect("parsed workspace");
        assert_eq!(parsed.data.number, 19);
        assert_eq!(parsed.data.ci_status, "failure");
        assert_eq!(parsed.data.checks.len(), 2);
        assert_eq!(parsed.data.checks[0].workflow_name, "CI");
        assert_eq!(parsed.data.checks[1].kind, "status_context");
        assert_eq!(parsed.data.threads.len(), 1);
        assert_eq!(parsed.data.threads[0].line, Some(42));
        assert_eq!(parsed.data.files.len(), 1);
        assert_eq!(parsed.data.files[0].status, "modified");
        assert!(parsed.files_next.0);
        assert_eq!(parsed.files_next.1.as_deref(), Some("F_CUR"));
    }

    #[test]
    fn synthesize_unified_file_patch_handles_added_deleted_and_renamed() {
        let added =
            synthesize_unified_file_patch("src/new.ts", None, "added", "@@ -0,0 +1,2 @@\n+a\n+b");
        assert!(added.contains("new file mode 100644"));
        assert!(added.contains("--- /dev/null"));
        assert!(added.contains("+++ b/src/new.ts"));

        let renamed = synthesize_unified_file_patch(
            "src/after.ts",
            Some("src/before.ts"),
            "renamed",
            "@@ -1,1 +1,1 @@\n-old\n+new",
        );
        assert!(renamed.contains("rename from src/before.ts"));
        assert!(renamed.contains("rename to src/after.ts"));
    }

    #[test]
    fn parse_graphql_envelope_surfaces_graphql_errors() {
        let body = br#"{"errors":[{"message":"Resource not accessible by integration"}]}"#;
        let err = parse_graphql_envelope(body).unwrap_err();
        assert!(err.into_message().contains("Resource not accessible"));
    }
}
