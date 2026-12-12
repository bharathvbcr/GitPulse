//! GitHub pull request review threads and viewer-owned pending (`PENDING`)
//! draft reviews over GraphQL (`gh api graphql`).
//!
//! Every read uses [`gh_graphql_args`] / [`capture_gh_graphql`] (carrying
//! [`api_host_flags`] for GitHub Enterprise compatibility). Every mutation
//! builds its exact `gh api graphql` argv once via [`pr_review_mutation_argv`],
//! hands that argv to the command gate in `commands/forge.rs`, and executes
//! the very same argv via [`run_pr_review_mutation`].

use super::{
    api_host_flags, bounded_error, capture_gh_args, capture_gh_graphql, discover_github_remote,
    gh_api_error_message, gh_graphql_args, gh_unavailable_reason, probe_gh_cli, validate_gh_body,
    GitHubRepoRef, PrReviewVerdict,
};
use crate::engine::git_cli::validate_repo;
use crate::engine::process::run_command_in;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;

const PR_REVIEW_READ_TIMEOUT: Duration = Duration::from_secs(30);
const PR_REVIEW_MUTATION_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_NODE_ID_BYTES: usize = 256;
const MAX_PATH_BYTES: usize = 1024;
const MAX_REVIEW_STATE_PAGES: usize = 10;

/// One inline review comment, either inside a published thread or attached to
/// the viewer's pending GitHub review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestReviewComment {
    pub id: String,
    pub body: String,
    pub author: String,
    pub created_at: String,
    pub updated_at: String,
    pub url: String,
    /// `SUBMITTED` | `PENDING` (or empty when unreported).
    pub state: String,
    pub path: String,
    pub line: Option<u32>,
    pub original_line: Option<u32>,
    pub start_line: Option<u32>,
    /// Diff side normalized to Waylode's `old` (`LEFT`) or `new` (`RIGHT`).
    pub side: String,
    pub outdated: bool,
    pub viewer_did_author: bool,
    pub review_id: Option<String>,
    pub reply_to_id: Option<String>,
}

/// One GitHub pull request review thread (published or carrying a pending reply).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestReviewThread {
    pub id: String,
    pub path: String,
    pub line: Option<u32>,
    pub original_line: Option<u32>,
    pub start_line: Option<u32>,
    /// Diff side normalized to `old` (`LEFT`) or `new` (`RIGHT`).
    pub side: String,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub is_collapsed: bool,
    pub comments: Vec<PullRequestReviewComment>,
}

/// The viewer's active GitHub `PENDING` draft review on this pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingPullRequestReview {
    pub id: String,
    pub body: String,
    pub commit_oid: String,
    pub author: String,
    pub comments: Vec<PullRequestReviewComment>,
}

/// Snapshot of a pull request's GitHub review threads and viewer-owned
/// pending draft review, returned by `cmd_github_pr_review_state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestReviewState {
    pub pull_request_id: String,
    pub head_oid: String,
    pub viewer_login: String,
    pub pending_review: Option<PendingPullRequestReview>,
    pub threads: Vec<PullRequestReviewThread>,
}

/// Tagged GraphQL mutation payload accepted by `cmd_github_pr_review_mutation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PrReviewMutation {
    StartPendingReview {
        pull_request_id: String,
        commit_oid: Option<String>,
        body: String,
    },
    AddPendingThread {
        pull_request_id: String,
        review_id: String,
        path: String,
        line: u32,
        side: String,
        body: String,
    },
    UpdatePendingComment {
        comment_id: String,
        body: String,
    },
    DeletePendingComment {
        comment_id: String,
    },
    SubmitPendingReview {
        review_id: String,
        verdict: PrReviewVerdict,
        body: String,
    },
    DiscardPendingReview {
        review_id: String,
    },
    ReplyToThread {
        thread_id: String,
        review_id: Option<String>,
        body: String,
    },
    ResolveThread {
        thread_id: String,
    },
    UnresolveThread {
        thread_id: String,
    },
}

/// Structured outcome of any [`PrReviewMutation`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrReviewMutationResult {
    pub review_id: Option<String>,
    pub thread_id: Option<String>,
    pub comment_id: Option<String>,
    pub is_resolved: Option<bool>,
    pub body: Option<String>,
    pub state: Option<String>,
    pub message: String,
}

fn validate_node_id(label: &str, id: &str) -> Result<(), CommandError> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} is required").into());
    }
    if trimmed.len() > MAX_NODE_ID_BYTES
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(format!("{label} is not a valid GitHub node ID").into());
    }
    Ok(())
}

fn validate_diff_path(path: &str) -> Result<(), CommandError> {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PATH_BYTES || trimmed.contains('\0') {
        return Err("Review comment file path is invalid".into());
    }
    Ok(())
}

fn normalize_graphql_side(raw: &str) -> &'static str {
    if raw.eq_ignore_ascii_case("LEFT") || raw.eq_ignore_ascii_case("old") {
        "old"
    } else {
        "new"
    }
}

fn to_graphql_diff_side(side: &str) -> Result<&'static str, CommandError> {
    match side.trim().to_ascii_lowercase().as_str() {
        "old" | "left" => Ok("LEFT"),
        "new" | "right" | "ctx" => Ok("RIGHT"),
        _ => Err("Review comment diff side must be old, new, or ctx".into()),
    }
}

fn to_graphql_review_event(verdict: &PrReviewVerdict) -> &'static str {
    match verdict {
        PrReviewVerdict::Approve => "APPROVE",
        PrReviewVerdict::RequestChanges => "REQUEST_CHANGES",
        PrReviewVerdict::Comment => "COMMENT",
    }
}

fn validate_optional_oid(oid: &Option<String>) -> Result<(), CommandError> {
    if let Some(sha) = oid {
        let trimmed = sha.trim();
        if !trimmed.is_empty()
            && (!matches!(trimmed.len(), 40 | 64)
                || !trimmed.chars().all(|c| c.is_ascii_hexdigit()))
        {
            return Err("Commit OID must be a full hexadecimal SHA".into());
        }
    }
    Ok(())
}

/// Builds the GraphQL query for `cmd_github_pr_review_state`.
/// Uses `$owner` and `$name` variables supplied by `gh_graphql_args` and
/// embeds the validated `u64` pull request number directly.
pub(crate) fn build_review_state_query(number: u64) -> String {
    format!(
        r#"query($owner: String!, $name: String!, $threadsCursor: String) {{
  viewer {{ login }}
  repository(owner: $owner, name: $name) {{
    pullRequest(number: {number}) {{
      id
      headRefOid
      reviewThreads(first: 100, after: $threadsCursor) {{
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
              state
              path
              line
              originalLine
              startLine
              outdated
              viewerDidAuthor
              author {{ login }}
              pullRequestReview {{ id state }}
              replyTo {{ id }}
            }}
          }}
        }}
      }}
      reviews(first: 10, states: [PENDING]) {{
        nodes {{
          id
          body
          state
          viewerDidAuthor
          author {{ login }}
          commit {{ oid }}
          comments(first: 100) {{
            pageInfo {{ hasNextPage endCursor }}
            nodes {{
              id
              body
              createdAt
              updatedAt
              url
              state
              path
              line
              originalLine
              startLine
              outdated
              viewerDidAuthor
              author {{ login }}
              pullRequestReview {{ id state }}
              replyTo {{ id }}
            }}
          }}
        }}
      }}
    }}
  }}
}}"#
    )
}

fn parse_comment_node(node: &Value, fallback_side: &str) -> Option<PullRequestReviewComment> {
    let id = node.get("id")?.as_str()?.to_string();
    if id.is_empty() {
        return None;
    }
    let body = node
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let author = node
        .pointer("/author/login")
        .and_then(Value::as_str)
        .unwrap_or("ghost")
        .to_string();
    let created_at = node
        .get("createdAt")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let updated_at = node
        .get("updatedAt")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let url = node
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let state = node
        .get("state")
        .and_then(Value::as_str)
        .or_else(|| {
            node.pointer("/pullRequestReview/state")
                .and_then(Value::as_str)
        })
        .unwrap_or_default()
        .to_string();
    let path = node
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let line = node
        .get("line")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let original_line = node
        .get("originalLine")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let start_line = node
        .get("startLine")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let side = node
        .get("diffSide")
        .and_then(Value::as_str)
        .map(normalize_graphql_side)
        .unwrap_or(normalize_graphql_side(fallback_side))
        .to_string();
    let outdated = node
        .get("outdated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let viewer_did_author = node
        .get("viewerDidAuthor")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let review_id = node
        .pointer("/pullRequestReview/id")
        .and_then(Value::as_str)
        .map(String::from);
    let reply_to_id = node
        .pointer("/replyTo/id")
        .and_then(Value::as_str)
        .map(String::from);

    Some(PullRequestReviewComment {
        id,
        body,
        author,
        created_at,
        updated_at,
        url,
        state,
        path,
        line,
        original_line,
        start_line,
        side,
        outdated,
        viewer_did_author,
        review_id,
        reply_to_id,
    })
}

fn extract_graphql_error(value: &Value) -> Option<String> {
    if let Some(errors) = value.get("errors").and_then(Value::as_array) {
        let messages: Vec<&str> = errors
            .iter()
            .filter_map(|e| e.get("message").and_then(Value::as_str))
            .filter(|m| !m.trim().is_empty())
            .collect();
        if !messages.is_empty() {
            return Some(bounded_error(messages.join("; ")));
        }
    }
    if let Some(message) = value.get("message").and_then(Value::as_str) {
        if !message.trim().is_empty() && value.get("data").is_none() {
            return Some(bounded_error(message.to_string()));
        }
    }
    None
}

struct ParsedReviewStatePage {
    state: PullRequestReviewState,
    next_threads_cursor: Option<String>,
    next_pending_comments_cursor: Option<String>,
    thread_side_by_comment: HashMap<String, String>,
}

fn next_page_cursor(container: &Value, pointer: &str) -> Option<String> {
    let page_info = container.pointer(pointer)?;
    let has_next = page_info
        .get("hasNextPage")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !has_next {
        return None;
    }
    page_info
        .get("endCursor")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn parse_review_state_page(stdout: &str) -> Result<ParsedReviewStatePage, CommandError> {
    let value: Value = serde_json::from_str(stdout.trim())
        .map_err(|e| format!("Invalid GitHub GraphQL review response: {e}"))?;
    if let Some(err) = extract_graphql_error(&value) {
        return Err(err.into());
    }
    let data = value
        .get("data")
        .ok_or("GitHub GraphQL review response omitted data")?;
    let viewer_login = data
        .pointer("/viewer/login")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let pr = data
        .pointer("/repository/pullRequest")
        .filter(|v| !v.is_null())
        .ok_or("Pull request not found on GitHub")?;
    let pull_request_id = pr
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let head_oid = pr
        .get("headRefOid")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    // Parse pending review owned by the authenticated viewer.
    let mut next_pending_comments_cursor: Option<String> = None;
    let pending_review = pr
        .pointer("/reviews/nodes")
        .and_then(Value::as_array)
        .and_then(|nodes| {
            nodes.iter().find_map(|node| {
                let id = node.get("id")?.as_str()?.to_string();
                let state = node.get("state").and_then(Value::as_str).unwrap_or("");
                if !state.eq_ignore_ascii_case("PENDING") {
                    return None;
                }
                let author = node
                    .pointer("/author/login")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let viewer_owned = node
                    .get("viewerDidAuthor")
                    .and_then(Value::as_bool)
                    .unwrap_or_else(|| {
                        !viewer_login.is_empty() && author.eq_ignore_ascii_case(&viewer_login)
                    });
                if !viewer_owned {
                    return None;
                }
                let body = node
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let commit_oid = node
                    .pointer("/commit/oid")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                next_pending_comments_cursor = next_page_cursor(node, "/comments/pageInfo");
                let comments = node
                    .pointer("/comments/nodes")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|c| parse_comment_node(c, "new"))
                            .collect()
                    })
                    .unwrap_or_default();
                Some(PendingPullRequestReview {
                    id,
                    body,
                    commit_oid,
                    author: if author.is_empty() {
                        viewer_login.clone()
                    } else {
                        author
                    },
                    comments,
                })
            })
        });

    let pending_review_id = pending_review.as_ref().map(|r| r.id.as_str());

    // Build a quick lookup of comment side from threads so pending comments
    // inherit their thread's diffSide if GitHub omits diffSide on the comment.
    let mut thread_side_by_comment: HashMap<String, String> = HashMap::new();

    let mut threads = Vec::new();
    let next_threads_cursor = next_page_cursor(pr, "/reviewThreads/pageInfo");
    if let Some(nodes) = pr.pointer("/reviewThreads/nodes").and_then(Value::as_array) {
        for node in nodes {
            let Some(id) = node.get("id").and_then(Value::as_str) else {
                continue;
            };
            let path = node
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let line = node
                .get("line")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok());
            let original_line = node
                .get("originalLine")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok());
            let start_line = node
                .get("startLine")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok());
            let side = node
                .get("diffSide")
                .and_then(Value::as_str)
                .map(normalize_graphql_side)
                .unwrap_or("new")
                .to_string();
            let is_resolved = node
                .get("isResolved")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let is_outdated = node
                .get("isOutdated")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let is_collapsed = node
                .get("isCollapsed")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let comments: Vec<PullRequestReviewComment> = node
                .pointer("/comments/nodes")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|c| {
                            let parsed = parse_comment_node(c, &side)?;
                            thread_side_by_comment.insert(parsed.id.clone(), side.clone());
                            Some(parsed)
                        })
                        .collect()
                })
                .unwrap_or_default();

            // Skip threads that consist exclusively of the viewer's pending
            // comments — those are surfaced in `pending_review.comments`.
            let only_pending = !comments.is_empty()
                && comments.iter().all(|c| {
                    c.state.eq_ignore_ascii_case("PENDING")
                        || (pending_review_id.is_some()
                            && c.review_id.as_deref() == pending_review_id)
                });
            if only_pending {
                continue;
            }

            threads.push(PullRequestReviewThread {
                id: id.to_string(),
                path,
                line,
                original_line,
                start_line,
                side,
                is_resolved,
                is_outdated,
                is_collapsed,
                comments,
            });
        }
    }

    let pending_review = pending_review.map(|mut pending| {
        for comment in &mut pending.comments {
            if let Some(thread_side) = thread_side_by_comment.get(&comment.id) {
                comment.side = thread_side.clone();
            }
        }
        pending
    });

    Ok(ParsedReviewStatePage {
        state: PullRequestReviewState {
            pull_request_id,
            head_oid,
            viewer_login,
            pending_review,
            threads,
        },
        next_threads_cursor,
        next_pending_comments_cursor,
        thread_side_by_comment,
    })
}

/// Parses the JSON output of `build_review_state_query`.
pub(crate) fn parse_review_state_response(
    stdout: &str,
) -> Result<PullRequestReviewState, CommandError> {
    Ok(parse_review_state_page(stdout)?.state)
}

fn parse_pending_comments_page(
    stdout: &str,
) -> Result<(Vec<PullRequestReviewComment>, Option<String>), CommandError> {
    let value: Value = serde_json::from_str(stdout.trim())
        .map_err(|e| format!("Invalid GitHub GraphQL pending review page: {e}"))?;
    if let Some(err) = extract_graphql_error(&value) {
        return Err(err.into());
    }
    let Some(node) = value.pointer("/data/node") else {
        return Ok((Vec::new(), None));
    };
    let next_cursor = next_page_cursor(node, "/comments/pageInfo");
    let comments = node
        .pointer("/comments/nodes")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|c| parse_comment_node(c, "new"))
                .collect()
        })
        .unwrap_or_default();
    Ok((comments, next_cursor))
}

/// Fetches published review threads and any viewer-owned `PENDING` draft review
/// for pull request `number`, following pagination cursors for large reviews.
pub fn fetch_pull_request_review_state(
    repo_path: &str,
    number: u64,
) -> Result<PullRequestReviewState, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let _repo = validate_repo(repo_path)?;
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| CommandError::plain("No GitHub remote configured"))?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let query = build_review_state_query(number);
    let out = capture_gh_graphql(&remote, &query, PR_REVIEW_READ_TIMEOUT)?;
    let stdout = out.stdout_text();
    let first_page = if out.success || serde_json::from_str::<Value>(stdout.trim()).is_ok() {
        parse_review_state_page(&stdout)?
    } else {
        return Err(bounded_error(gh_api_error_message(&out)).into());
    };

    let mut state = first_page.state;
    let mut thread_side_by_comment = first_page.thread_side_by_comment;
    let mut threads_cursor = first_page.next_threads_cursor;
    let mut page_count = 1usize;

    while let Some(cursor) = threads_cursor.take() {
        if page_count >= MAX_REVIEW_STATE_PAGES {
            break;
        }
        page_count += 1;
        let mut args = gh_graphql_args(&remote, &query);
        push_string_var(&mut args, "threadsCursor", &cursor);
        let page_out = capture_gh_args(&args, PR_REVIEW_READ_TIMEOUT)?;
        let page_stdout = page_out.stdout_text();
        let page = if page_out.success || serde_json::from_str::<Value>(page_stdout.trim()).is_ok()
        {
            parse_review_state_page(&page_stdout)?
        } else {
            return Err(bounded_error(gh_api_error_message(&page_out)).into());
        };
        thread_side_by_comment.extend(page.thread_side_by_comment);
        state.threads.extend(page.state.threads);
        threads_cursor = page.next_threads_cursor;
    }

    if let (Some(pending), Some(mut pending_cursor)) = (
        state.pending_review.as_mut(),
        first_page.next_pending_comments_cursor,
    ) {
        let pending_query = r#"query($reviewId: ID!, $cursor: String) {
  node(id: $reviewId) {
    ... on PullRequestReview {
      comments(first: 100, after: $cursor) {
        pageInfo { hasNextPage endCursor }
        nodes {
          id
          body
          createdAt
          updatedAt
          url
          state
          path
          line
          originalLine
          startLine
          outdated
          viewerDidAuthor
          author { login }
          pullRequestReview { id state }
          replyTo { id }
        }
      }
    }
  }
}"#;
        let mut pending_pages = 1usize;
        while pending_pages < MAX_REVIEW_STATE_PAGES {
            pending_pages += 1;
            let mut args: Vec<String> = vec!["api".into(), "graphql".into()];
            push_string_var(&mut args, "query", pending_query);
            push_string_var(&mut args, "reviewId", &pending.id);
            push_string_var(&mut args, "cursor", &pending_cursor);
            args.extend(api_host_flags(&remote));
            let page_out = capture_gh_args(&args, PR_REVIEW_READ_TIMEOUT)?;
            let page_stdout = page_out.stdout_text();
            let (more_comments, next_cursor) =
                if page_out.success || serde_json::from_str::<Value>(page_stdout.trim()).is_ok() {
                    parse_pending_comments_page(&page_stdout)?
                } else {
                    return Err(bounded_error(gh_api_error_message(&page_out)).into());
                };
            pending.comments.extend(more_comments);
            match next_cursor {
                Some(c) => pending_cursor = c,
                None => break,
            }
        }
        for comment in &mut pending.comments {
            if let Some(thread_side) = thread_side_by_comment.get(&comment.id) {
                comment.side = thread_side.clone();
            }
        }
    }

    Ok(state)
}

/// Returns all GitHub node IDs targeted by a [`PrReviewMutation`] so they can
/// be verified against the selected repository before executing the mutation.
pub(crate) fn mutation_target_node_ids(mutation: &PrReviewMutation) -> Vec<&str> {
    match mutation {
        PrReviewMutation::StartPendingReview {
            pull_request_id, ..
        } => vec![pull_request_id.trim()],
        PrReviewMutation::AddPendingThread {
            pull_request_id,
            review_id,
            ..
        } => vec![pull_request_id.trim(), review_id.trim()],
        PrReviewMutation::UpdatePendingComment { comment_id, .. }
        | PrReviewMutation::DeletePendingComment { comment_id } => vec![comment_id.trim()],
        PrReviewMutation::SubmitPendingReview { review_id, .. }
        | PrReviewMutation::DiscardPendingReview { review_id } => vec![review_id.trim()],
        PrReviewMutation::ReplyToThread {
            thread_id,
            review_id,
            ..
        } => {
            let mut ids = vec![thread_id.trim()];
            if let Some(rid) = review_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                ids.push(rid);
            }
            ids
        }
        PrReviewMutation::ResolveThread { thread_id }
        | PrReviewMutation::UnresolveThread { thread_id } => vec![thread_id.trim()],
    }
}

pub(crate) fn verify_node_ownership_response(
    expected_repo_nwo: &str,
    stdout: &str,
) -> Result<(), CommandError> {
    let value: Value = serde_json::from_str(stdout.trim())
        .map_err(|e| format!("Invalid GitHub node ownership response: {e}"))?;
    if let Some(err) = extract_graphql_error(&value) {
        return Err(err.into());
    }
    let Some(node) = value.pointer("/data/node").filter(|v| !v.is_null()) else {
        return Err("Target review resource could not be resolved on GitHub".into());
    };
    let actual_nwo = node
        .pointer("/repository/nameWithOwner")
        .or_else(|| node.pointer("/pullRequest/repository/nameWithOwner"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !actual_nwo.eq_ignore_ascii_case(expected_repo_nwo) {
        return Err("Target review resource does not belong to this repository".into());
    }
    Ok(())
}

/// Verifies that every GitHub node ID referenced by `mutation` belongs to the
/// selected repository (`remote.owner/remote.name`) before `guard()` or `gh`
/// executes the mutation.
pub fn verify_mutation_target_ownership(
    repo_path: &str,
    remote: &GitHubRepoRef,
    mutation: &PrReviewMutation,
) -> Result<(), CommandError> {
    let _repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let expected_nwo = format!("{}/{}", remote.owner, remote.name);
    let query = r#"query($id: ID!) {
  node(id: $id) {
    ... on PullRequest { repository { nameWithOwner } }
    ... on PullRequestReview { pullRequest { repository { nameWithOwner } } }
    ... on PullRequestReviewThread { pullRequest { repository { nameWithOwner } } }
    ... on PullRequestReviewComment { pullRequest { repository { nameWithOwner } } }
  }
}"#;
    for target_id in mutation_target_node_ids(mutation) {
        validate_node_id("Target node ID", target_id)?;
        let mut args: Vec<String> = vec!["api".into(), "graphql".into()];
        push_string_var(&mut args, "query", query);
        push_string_var(&mut args, "id", target_id);
        args.extend(api_host_flags(remote));
        let out = capture_gh_args(&args, PR_REVIEW_READ_TIMEOUT)?;
        let stdout = out.stdout_text();
        if out.success || serde_json::from_str::<Value>(stdout.trim()).is_ok() {
            verify_node_ownership_response(&expected_nwo, &stdout)?;
        } else {
            return Err(bounded_error(gh_api_error_message(&out)).into());
        }
    }
    Ok(())
}

fn push_string_var(args: &mut Vec<String>, key: &str, value: &str) {
    args.push("-f".to_string());
    args.push(format!("{key}={value}"));
}

fn push_int_var(args: &mut Vec<String>, key: &str, value: u32) {
    args.push("-F".to_string());
    args.push(format!("{key}={value}"));
}

/// Builds the exact `gh api graphql` argv (program name included) for a
/// [`PrReviewMutation`]. Both the command gate (`guard()`) and
/// [`run_pr_review_mutation`] consume this exact vector.
pub fn pr_review_mutation_argv(
    remote: &GitHubRepoRef,
    mutation: &PrReviewMutation,
) -> Result<Vec<String>, CommandError> {
    let mut args: Vec<String> = vec!["gh".into(), "api".into(), "graphql".into()];

    match mutation {
        PrReviewMutation::StartPendingReview {
            pull_request_id,
            commit_oid,
            body,
        } => {
            validate_node_id("Pull request ID", pull_request_id)?;
            validate_optional_oid(commit_oid)?;
            validate_gh_body("Review", body)?;
            let has_oid = commit_oid.as_deref().is_some_and(|s| !s.trim().is_empty());
            let query = if has_oid {
                r#"mutation($pullRequestId: ID!, $commitOID: GitObjectID, $body: String) {
  addPullRequestReview(input: { pullRequestId: $pullRequestId, commitOID: $commitOID, body: $body }) {
    pullRequestReview { id state body }
  }
}"#
            } else {
                r#"mutation($pullRequestId: ID!, $body: String) {
  addPullRequestReview(input: { pullRequestId: $pullRequestId, body: $body }) {
    pullRequestReview { id state body }
  }
}"#
            };
            push_string_var(&mut args, "query", query);
            push_string_var(&mut args, "pullRequestId", pull_request_id.trim());
            if let Some(oid) = commit_oid
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                push_string_var(&mut args, "commitOID", oid);
            }
            push_string_var(&mut args, "body", body);
        }
        PrReviewMutation::AddPendingThread {
            pull_request_id,
            review_id,
            path,
            line,
            side,
            body,
        } => {
            validate_node_id("Pull request ID", pull_request_id)?;
            validate_node_id("Pending review ID", review_id)?;
            validate_diff_path(path)?;
            if *line == 0 {
                return Err("Review comment line must be greater than zero".into());
            }
            if body.trim().is_empty() {
                return Err("Review comment body cannot be empty".into());
            }
            validate_gh_body("Review comment", body)?;
            let graphql_side = to_graphql_diff_side(side)?;
            let query = r#"mutation($pullRequestId: ID!, $pullRequestReviewId: ID!, $path: String!, $line: Int!, $side: DiffSide!, $body: String!) {
  addPullRequestReviewThread(input: {
    pullRequestId: $pullRequestId,
    pullRequestReviewId: $pullRequestReviewId,
    path: $path,
    line: $line,
    side: $side,
    body: $body
  }) {
    thread {
      id
      comments(first: 1) { nodes { id body state } }
    }
  }
}"#;
            push_string_var(&mut args, "query", query);
            push_string_var(&mut args, "pullRequestId", pull_request_id.trim());
            push_string_var(&mut args, "pullRequestReviewId", review_id.trim());
            push_string_var(&mut args, "path", path.trim());
            push_int_var(&mut args, "line", *line);
            push_string_var(&mut args, "side", graphql_side);
            push_string_var(&mut args, "body", body);
        }
        PrReviewMutation::UpdatePendingComment { comment_id, body } => {
            validate_node_id("Review comment ID", comment_id)?;
            if body.trim().is_empty() {
                return Err("Review comment body cannot be empty".into());
            }
            validate_gh_body("Review comment", body)?;
            let query = r#"mutation($pullRequestReviewCommentId: ID!, $body: String!) {
  updatePullRequestReviewComment(input: {
    pullRequestReviewCommentId: $pullRequestReviewCommentId,
    body: $body
  }) {
    pullRequestReviewComment { id body state }
  }
}"#;
            push_string_var(&mut args, "query", query);
            push_string_var(&mut args, "pullRequestReviewCommentId", comment_id.trim());
            push_string_var(&mut args, "body", body);
        }
        PrReviewMutation::DeletePendingComment { comment_id } => {
            validate_node_id("Review comment ID", comment_id)?;
            let query = r#"mutation($id: ID!) {
  deletePullRequestReviewComment(input: { id: $id }) {
    pullRequestReviewComment { id }
  }
}"#;
            push_string_var(&mut args, "query", query);
            push_string_var(&mut args, "id", comment_id.trim());
        }
        PrReviewMutation::SubmitPendingReview {
            review_id,
            verdict,
            body,
        } => {
            validate_node_id("Pending review ID", review_id)?;
            validate_gh_body("Review", body)?;
            let event = to_graphql_review_event(verdict);
            let query = r#"mutation($pullRequestReviewId: ID!, $event: PullRequestReviewEvent!, $body: String) {
  submitPullRequestReview(input: {
    pullRequestReviewId: $pullRequestReviewId,
    event: $event,
    body: $body
  }) {
    pullRequestReview { id state body }
  }
}"#;
            push_string_var(&mut args, "query", query);
            push_string_var(&mut args, "pullRequestReviewId", review_id.trim());
            push_string_var(&mut args, "event", event);
            push_string_var(&mut args, "body", body);
        }
        PrReviewMutation::DiscardPendingReview { review_id } => {
            validate_node_id("Pending review ID", review_id)?;
            let query = r#"mutation($pullRequestReviewId: ID!) {
  deletePullRequestReview(input: { pullRequestReviewId: $pullRequestReviewId }) {
    pullRequestReview { id state }
  }
}"#;
            push_string_var(&mut args, "query", query);
            push_string_var(&mut args, "pullRequestReviewId", review_id.trim());
        }
        PrReviewMutation::ReplyToThread {
            thread_id,
            review_id,
            body,
        } => {
            validate_node_id("Review thread ID", thread_id)?;
            if let Some(rid) = review_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                validate_node_id("Pending review ID", rid)?;
            }
            if body.trim().is_empty() {
                return Err("Reply body cannot be empty".into());
            }
            validate_gh_body("Review reply", body)?;
            let has_review = review_id.as_deref().is_some_and(|s| !s.trim().is_empty());
            let query = if has_review {
                r#"mutation($pullRequestReviewThreadId: ID!, $pullRequestReviewId: ID, $body: String!) {
  addPullRequestReviewThreadReply(input: {
    pullRequestReviewThreadId: $pullRequestReviewThreadId,
    pullRequestReviewId: $pullRequestReviewId,
    body: $body
  }) {
    comment { id body state }
  }
}"#
            } else {
                r#"mutation($pullRequestReviewThreadId: ID!, $body: String!) {
  addPullRequestReviewThreadReply(input: {
    pullRequestReviewThreadId: $pullRequestReviewThreadId,
    body: $body
  }) {
    comment { id body state }
  }
}"#
            };
            push_string_var(&mut args, "query", query);
            push_string_var(&mut args, "pullRequestReviewThreadId", thread_id.trim());
            if let Some(rid) = review_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                push_string_var(&mut args, "pullRequestReviewId", rid);
            }
            push_string_var(&mut args, "body", body);
        }
        PrReviewMutation::ResolveThread { thread_id } => {
            validate_node_id("Review thread ID", thread_id)?;
            let query = r#"mutation($threadId: ID!) {
  resolveReviewThread(input: { threadId: $threadId }) {
    thread { id isResolved }
  }
}"#;
            push_string_var(&mut args, "query", query);
            push_string_var(&mut args, "threadId", thread_id.trim());
        }
        PrReviewMutation::UnresolveThread { thread_id } => {
            validate_node_id("Review thread ID", thread_id)?;
            let query = r#"mutation($threadId: ID!) {
  unresolveReviewThread(input: { threadId: $threadId }) {
    thread { id isResolved }
  }
}"#;
            push_string_var(&mut args, "query", query);
            push_string_var(&mut args, "threadId", thread_id.trim());
        }
    }

    args.extend(api_host_flags(remote));
    Ok(args)
}

/// Parses the GraphQL JSON response for a [`PrReviewMutation`].
pub(crate) fn parse_mutation_response(
    mutation: &PrReviewMutation,
    stdout: &str,
) -> Result<PrReviewMutationResult, CommandError> {
    let value: Value = serde_json::from_str(stdout.trim())
        .map_err(|e| format!("Invalid GitHub GraphQL mutation response: {e}"))?;
    if let Some(err) = extract_graphql_error(&value) {
        return Err(err.into());
    }
    let data = value
        .get("data")
        .ok_or("GitHub GraphQL mutation response omitted data")?;

    match mutation {
        PrReviewMutation::StartPendingReview { .. } => {
            let review = data.pointer("/addPullRequestReview/pullRequestReview");
            Ok(PrReviewMutationResult {
                review_id: review
                    .and_then(|v| v.get("id"))
                    .and_then(Value::as_str)
                    .map(String::from),
                thread_id: None,
                comment_id: None,
                is_resolved: None,
                body: review
                    .and_then(|v| v.get("body"))
                    .and_then(Value::as_str)
                    .map(String::from),
                state: review
                    .and_then(|v| v.get("state"))
                    .and_then(Value::as_str)
                    .map(String::from),
                message: "Started pending review on GitHub.".to_string(),
            })
        }
        PrReviewMutation::AddPendingThread { review_id, .. } => {
            let thread = data.pointer("/addPullRequestReviewThread/thread");
            let first_comment = thread
                .and_then(|t| t.pointer("/comments/nodes"))
                .and_then(Value::as_array)
                .and_then(|arr| arr.first());
            Ok(PrReviewMutationResult {
                review_id: Some(review_id.clone()),
                thread_id: thread
                    .and_then(|v| v.get("id"))
                    .and_then(Value::as_str)
                    .map(String::from),
                comment_id: first_comment
                    .and_then(|v| v.get("id"))
                    .and_then(Value::as_str)
                    .map(String::from),
                is_resolved: None,
                body: first_comment
                    .and_then(|v| v.get("body"))
                    .and_then(Value::as_str)
                    .map(String::from),
                state: first_comment
                    .and_then(|v| v.get("state"))
                    .and_then(Value::as_str)
                    .map(String::from),
                message: "Added pending review comment on GitHub.".to_string(),
            })
        }
        PrReviewMutation::UpdatePendingComment { comment_id, .. } => {
            let comment = data.pointer("/updatePullRequestReviewComment/pullRequestReviewComment");
            Ok(PrReviewMutationResult {
                review_id: None,
                thread_id: None,
                comment_id: comment
                    .and_then(|v| v.get("id"))
                    .and_then(Value::as_str)
                    .map(String::from)
                    .or_else(|| Some(comment_id.clone())),
                is_resolved: None,
                body: comment
                    .and_then(|v| v.get("body"))
                    .and_then(Value::as_str)
                    .map(String::from),
                state: comment
                    .and_then(|v| v.get("state"))
                    .and_then(Value::as_str)
                    .map(String::from),
                message: "Updated pending review comment.".to_string(),
            })
        }
        PrReviewMutation::DeletePendingComment { comment_id } => {
            let comment = data.pointer("/deletePullRequestReviewComment/pullRequestReviewComment");
            Ok(PrReviewMutationResult {
                review_id: None,
                thread_id: None,
                comment_id: comment
                    .and_then(|v| v.get("id"))
                    .and_then(Value::as_str)
                    .map(String::from)
                    .or_else(|| Some(comment_id.clone())),
                is_resolved: None,
                body: None,
                state: None,
                message: "Deleted pending review comment.".to_string(),
            })
        }
        PrReviewMutation::SubmitPendingReview { review_id, .. } => {
            let review = data.pointer("/submitPullRequestReview/pullRequestReview");
            Ok(PrReviewMutationResult {
                review_id: review
                    .and_then(|v| v.get("id"))
                    .and_then(Value::as_str)
                    .map(String::from)
                    .or_else(|| Some(review_id.clone())),
                thread_id: None,
                comment_id: None,
                is_resolved: None,
                body: review
                    .and_then(|v| v.get("body"))
                    .and_then(Value::as_str)
                    .map(String::from),
                state: review
                    .and_then(|v| v.get("state"))
                    .and_then(Value::as_str)
                    .map(String::from),
                message: "Submitted pending review to GitHub.".to_string(),
            })
        }
        PrReviewMutation::DiscardPendingReview { review_id } => {
            let review = data.pointer("/deletePullRequestReview/pullRequestReview");
            Ok(PrReviewMutationResult {
                review_id: review
                    .and_then(|v| v.get("id"))
                    .and_then(Value::as_str)
                    .map(String::from)
                    .or_else(|| Some(review_id.clone())),
                thread_id: None,
                comment_id: None,
                is_resolved: None,
                body: None,
                state: review
                    .and_then(|v| v.get("state"))
                    .and_then(Value::as_str)
                    .map(String::from),
                message: "Discarded pending review on GitHub.".to_string(),
            })
        }
        PrReviewMutation::ReplyToThread {
            thread_id,
            review_id,
            ..
        } => {
            let comment = data.pointer("/addPullRequestReviewThreadReply/comment");
            Ok(PrReviewMutationResult {
                review_id: review_id.clone(),
                thread_id: Some(thread_id.clone()),
                comment_id: comment
                    .and_then(|v| v.get("id"))
                    .and_then(Value::as_str)
                    .map(String::from),
                is_resolved: None,
                body: comment
                    .and_then(|v| v.get("body"))
                    .and_then(Value::as_str)
                    .map(String::from),
                state: comment
                    .and_then(|v| v.get("state"))
                    .and_then(Value::as_str)
                    .map(String::from),
                message: "Posted reply to review thread.".to_string(),
            })
        }
        PrReviewMutation::ResolveThread { thread_id } => {
            let thread = data.pointer("/resolveReviewThread/thread");
            Ok(PrReviewMutationResult {
                review_id: None,
                thread_id: thread
                    .and_then(|v| v.get("id"))
                    .and_then(Value::as_str)
                    .map(String::from)
                    .or_else(|| Some(thread_id.clone())),
                comment_id: None,
                is_resolved: thread
                    .and_then(|v| v.get("isResolved"))
                    .and_then(Value::as_bool)
                    .or(Some(true)),
                body: None,
                state: None,
                message: "Resolved review thread.".to_string(),
            })
        }
        PrReviewMutation::UnresolveThread { thread_id } => {
            let thread = data.pointer("/unresolveReviewThread/thread");
            Ok(PrReviewMutationResult {
                review_id: None,
                thread_id: thread
                    .and_then(|v| v.get("id"))
                    .and_then(Value::as_str)
                    .map(String::from)
                    .or_else(|| Some(thread_id.clone())),
                comment_id: None,
                is_resolved: thread
                    .and_then(|v| v.get("isResolved"))
                    .and_then(Value::as_bool)
                    .or(Some(false)),
                body: None,
                state: None,
                message: "Reopened review thread.".to_string(),
            })
        }
    }
}

/// Executes the exact argv built by [`pr_review_mutation_argv`] and judged by
/// the command gate.
pub fn run_pr_review_mutation(
    repo_path: &str,
    argv: &[String],
    mutation: &PrReviewMutation,
) -> Result<PrReviewMutationResult, CommandError> {
    let repo = validate_repo(repo_path)?;
    if argv.first().map(String::as_str) != Some("gh")
        || argv.get(1).map(String::as_str) != Some("api")
        || argv.get(2).map(String::as_str) != Some("graphql")
    {
        return Err("Not a GitHub GraphQL review mutation command".into());
    }
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let refs: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
    let stdout = run_command_in("gh", &refs, PR_REVIEW_MUTATION_TIMEOUT, Some(&repo))
        .map_err(|e| e.wrap(|e| bounded_error(e.to_string())))?;
    let text = String::from_utf8_lossy(&stdout);
    parse_mutation_response(mutation, &text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn github_remote() -> GitHubRepoRef {
        GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            name: "waylode".into(),
        }
    }

    fn ghe_remote() -> GitHubRepoRef {
        GitHubRepoRef {
            host: "git.corp.example".into(),
            owner: "acme".into(),
            name: "waylode".into(),
        }
    }

    #[test]
    fn parses_review_state_with_pending_review_and_published_threads() {
        let json = r#"{
          "data": {
            "viewer": { "login": "bharathvbcr" },
            "repository": {
              "pullRequest": {
                "id": "PR_kwDO123",
                "headRefOid": "9f4c2a1000000000000000000000000000000000",
                "reviewThreads": {
                  "nodes": [
                    {
                      "id": "PRRT_pending_only",
                      "path": "src/lib/github/prActions.ts",
                      "line": 44,
                      "originalLine": 44,
                      "startLine": null,
                      "diffSide": "RIGHT",
                      "isResolved": false,
                      "isOutdated": false,
                      "isCollapsed": false,
                      "comments": {
                        "nodes": [
                          {
                            "id": "PRRC_pending_1",
                            "body": "Validate empty review body.",
                            "createdAt": "2026-12-09T10:00:00Z",
                            "updatedAt": "2026-12-09T10:00:00Z",
                            "url": "https://github.com/acme/waylode/pull/184#discussion_r1",
                            "state": "PENDING",
                            "path": "src/lib/github/prActions.ts",
                            "line": 44,
                            "originalLine": 44,
                            "startLine": null,
                            "outdated": false,
                            "viewerDidAuthor": true,
                            "author": { "login": "bharathvbcr" },
                            "pullRequestReview": { "id": "PRR_pending_1", "state": "PENDING" },
                            "replyTo": null
                          }
                        ]
                      }
                    },
                    {
                      "id": "PRRT_published_1",
                      "path": "src/lib/github/prActions.ts",
                      "line": 47,
                      "originalLine": 47,
                      "startLine": null,
                      "diffSide": "LEFT",
                      "isResolved": false,
                      "isOutdated": false,
                      "isCollapsed": false,
                      "comments": {
                        "nodes": [
                          {
                            "id": "PRRC_pub_1",
                            "body": "Pass commit_id explicitly?",
                            "createdAt": "2026-12-09T09:46:00Z",
                            "updatedAt": "2026-12-09T09:46:00Z",
                            "url": "https://github.com/acme/waylode/pull/184#discussion_r2",
                            "state": "SUBMITTED",
                            "path": "src/lib/github/prActions.ts",
                            "line": 47,
                            "originalLine": 47,
                            "startLine": null,
                            "outdated": false,
                            "viewerDidAuthor": false,
                            "author": { "login": "alexchen" },
                            "pullRequestReview": { "id": "PRR_pub_1", "state": "COMMENTED" },
                            "replyTo": null
                          }
                        ]
                      }
                    }
                  ]
                },
                "reviews": {
                  "nodes": [
                    {
                      "id": "PRR_other_user",
                      "body": "",
                      "state": "PENDING",
                      "viewerDidAuthor": false,
                      "author": { "login": "alexchen" },
                      "commit": { "oid": "9f4c2a1000000000000000000000000000000000" },
                      "comments": { "nodes": [] }
                    },
                    {
                      "id": "PRR_pending_1",
                      "body": "Draft summary",
                      "state": "PENDING",
                      "viewerDidAuthor": true,
                      "author": { "login": "bharathvbcr" },
                      "commit": { "oid": "9f4c2a1000000000000000000000000000000000" },
                      "comments": {
                        "nodes": [
                          {
                            "id": "PRRC_pending_1",
                            "body": "Validate empty review body.",
                            "createdAt": "2026-12-09T10:00:00Z",
                            "updatedAt": "2026-12-09T10:00:00Z",
                            "url": "https://github.com/acme/waylode/pull/184#discussion_r1",
                            "state": "PENDING",
                            "path": "src/lib/github/prActions.ts",
                            "line": 44,
                            "originalLine": 44,
                            "startLine": null,
                            "outdated": false,
                            "viewerDidAuthor": true,
                            "author": { "login": "bharathvbcr" },
                            "pullRequestReview": { "id": "PRR_pending_1", "state": "PENDING" },
                            "replyTo": null
                          }
                        ]
                      }
                    }
                  ]
                }
              }
            }
          }
        }"#;

        let state = parse_review_state_response(json).expect("valid review state");
        assert_eq!(state.pull_request_id, "PR_kwDO123");
        assert_eq!(state.viewer_login, "bharathvbcr");
        assert_eq!(state.threads.len(), 1);
        assert_eq!(state.threads[0].id, "PRRT_published_1");
        assert_eq!(state.threads[0].side, "old");
        let pending = state.pending_review.expect("viewer pending review");
        assert_eq!(pending.id, "PRR_pending_1");
        assert_eq!(pending.comments.len(), 1);
        assert_eq!(pending.comments[0].side, "new");
        assert_eq!(pending.comments[0].line, Some(44));
    }

    #[test]
    fn mutation_argv_includes_enterprise_hostname_and_validates_inputs() {
        let remote = ghe_remote();
        let argv = pr_review_mutation_argv(
            &remote,
            &PrReviewMutation::AddPendingThread {
                pull_request_id: "PR_1".into(),
                review_id: "PRR_1".into(),
                path: "src/app.ts".into(),
                line: 44,
                side: "old".into(),
                body: "Check null case".into(),
            },
        )
        .expect("valid add pending thread argv");

        assert_eq!(argv[0], "gh");
        assert_eq!(argv[1], "api");
        assert_eq!(argv[2], "graphql");
        assert!(argv.iter().any(|a| a == "line=44"));
        assert!(argv.iter().any(|a| a == "side=LEFT"));
        assert!(argv.iter().any(|a| a == "--hostname"));
        assert!(argv.iter().any(|a| a == "git.corp.example"));

        let empty_body = pr_review_mutation_argv(
            &github_remote(),
            &PrReviewMutation::UpdatePendingComment {
                comment_id: "PRRC_1".into(),
                body: "   ".into(),
            },
        );
        assert!(empty_body.is_err());

        let zero_line = pr_review_mutation_argv(
            &github_remote(),
            &PrReviewMutation::AddPendingThread {
                pull_request_id: "PR_1".into(),
                review_id: "PRR_1".into(),
                path: "src/app.ts".into(),
                line: 0,
                side: "new".into(),
                body: "Hi".into(),
            },
        );
        assert!(zero_line.is_err());
    }

    #[test]
    fn mutation_argv_covers_all_lifecycle_operations() {
        let remote = github_remote();
        let cases = vec![
            (
                PrReviewMutation::StartPendingReview {
                    pull_request_id: "PR_1".into(),
                    commit_oid: Some("a".repeat(40)),
                    body: String::new(),
                },
                "addPullRequestReview",
            ),
            (
                PrReviewMutation::AddPendingThread {
                    pull_request_id: "PR_1".into(),
                    review_id: "PRR_1".into(),
                    path: "src/a.ts".into(),
                    line: 12,
                    side: "new".into(),
                    body: "note".into(),
                },
                "addPullRequestReviewThread",
            ),
            (
                PrReviewMutation::UpdatePendingComment {
                    comment_id: "PRRC_1".into(),
                    body: "updated".into(),
                },
                "updatePullRequestReviewComment",
            ),
            (
                PrReviewMutation::DeletePendingComment {
                    comment_id: "PRRC_1".into(),
                },
                "deletePullRequestReviewComment",
            ),
            (
                PrReviewMutation::SubmitPendingReview {
                    review_id: "PRR_1".into(),
                    verdict: PrReviewVerdict::RequestChanges,
                    body: "Please fix".into(),
                },
                "submitPullRequestReview",
            ),
            (
                PrReviewMutation::DiscardPendingReview {
                    review_id: "PRR_1".into(),
                },
                "deletePullRequestReview",
            ),
            (
                PrReviewMutation::ReplyToThread {
                    thread_id: "PRRT_1".into(),
                    review_id: Some("PRR_1".into()),
                    body: "Done".into(),
                },
                "addPullRequestReviewThreadReply",
            ),
            (
                PrReviewMutation::ResolveThread {
                    thread_id: "PRRT_1".into(),
                },
                "resolveReviewThread",
            ),
            (
                PrReviewMutation::UnresolveThread {
                    thread_id: "PRRT_1".into(),
                },
                "unresolveReviewThread",
            ),
        ];

        for (mutation, expected_op) in cases {
            let argv = pr_review_mutation_argv(&remote, &mutation).expect("valid mutation argv");
            assert!(
                argv.iter().any(|arg| arg.contains(expected_op)),
                "expected {expected_op} in argv: {argv:?}"
            );
            assert!(!argv.iter().any(|arg| arg == "--hostname"));
        }
    }

    #[test]
    fn parses_graphql_errors_clearly() {
        let json = r#"{
          "data": { "addPullRequestReview": null },
          "errors": [{ "message": "User can only have one pending review per pull request" }]
        }"#;
        let err = parse_mutation_response(
            &PrReviewMutation::StartPendingReview {
                pull_request_id: "PR_1".into(),
                commit_oid: None,
                body: String::new(),
            },
            json,
        )
        .expect_err("GraphQL error must fail");
        assert!(err.message().contains("one pending review"));
    }

    #[test]
    fn verifies_node_ownership_against_selected_repository() {
        let same_repo = r#"{
          "data": {
            "node": {
              "pullRequest": { "repository": { "nameWithOwner": "acme/waylode" } }
            }
          }
        }"#;
        assert!(verify_node_ownership_response("acme/waylode", same_repo).is_ok());

        let other_repo = r#"{
          "data": {
            "node": {
              "pullRequest": { "repository": { "nameWithOwner": "other/secret-repo" } }
            }
          }
        }"#;
        let err = verify_node_ownership_response("acme/waylode", other_repo)
            .expect_err("cross-repo target must be rejected");
        assert!(err.message().contains("does not belong to this repository"));
    }

    #[test]
    fn extracts_pagination_cursors_from_review_state_page() {
        let json = r#"{
          "data": {
            "viewer": { "login": "bharathvbcr" },
            "repository": {
              "pullRequest": {
                "id": "PR_kwDO123",
                "headRefOid": "9f4c2a1000000000000000000000000000000000",
                "reviewThreads": {
                  "pageInfo": { "hasNextPage": true, "endCursor": "cursor_threads_2" },
                  "nodes": []
                },
                "reviews": {
                  "nodes": [
                    {
                      "id": "PRR_pending_1",
                      "body": "Draft",
                      "state": "PENDING",
                      "viewerDidAuthor": true,
                      "author": { "login": "bharathvbcr" },
                      "commit": { "oid": "9f4c2a1000000000000000000000000000000000" },
                      "comments": {
                        "pageInfo": { "hasNextPage": true, "endCursor": "cursor_pending_2" },
                        "nodes": []
                      }
                    }
                  ]
                }
              }
            }
          }
        }"#;
        let page = parse_review_state_page(json).expect("valid page");
        assert_eq!(
            page.next_threads_cursor.as_deref(),
            Some("cursor_threads_2")
        );
        assert_eq!(
            page.next_pending_comments_cursor.as_deref(),
            Some("cursor_pending_2")
        );
    }
}
