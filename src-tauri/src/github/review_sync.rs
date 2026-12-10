//! Server-synced GitHub pull request review threads and pending draft reviews.
//!
//! GitHub models an in-progress review as a single server-side `PENDING` review
//! per user per pull request, whose draft comments live inside that review
//! until submitted atomically. Loading both published `reviewThreads` and the
//! signed-in viewer's `PENDING` review over GraphQL lets reviewers move freely
//! between Waylode and github.com without losing draft comments.
//!
//! Every write mutation builds its `gh api graphql` argv once with
//! [`super::api_host_flags`] (never `--repo`, which `gh api` rejects) and raw
//! `-f` string variables (never `-F` for user text, which reads `@file`), hands
//! that exact argv to the command gate, and executes the same argv.

use crate::engine::git_cli::validate_repo;
use crate::engine::process::{capture_command, run_command_in};
use crate::github::{
    api_host_flags, bounded_error, discover_github_remote, gh_unavailable_reason, probe_gh_cli,
    sanitize_gh_body, validate_gh_body, GitHubRepoRef, PrReviewVerdict,
};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const GRAPHQL_READ_TIMEOUT: Duration = Duration::from_secs(45);
const GRAPHQL_WRITE_TIMEOUT: Duration = Duration::from_secs(60);

/// One comment inside a GitHub pull request review thread.
///
/// Carries `is_pending` so the UI can distinguish private draft replies from
/// published conversation entries within the same thread.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReviewThreadComment {
    pub id: String,
    pub database_id: Option<u64>,
    pub author: String,
    pub body: String,
    pub created_at: String,
    pub updated_at: String,
    pub is_pending: bool,
    pub url: String,
}

/// One inline GitHub review conversation anchored to a file and line.
///
/// Tracks `is_resolved` and `is_outdated` separately because reviewers filter
/// by both when auditing large pull requests.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReviewThread {
    pub id: String,
    pub path: String,
    pub line: Option<u64>,
    pub original_line: Option<u64>,
    pub start_line: Option<u64>,
    /// `"RIGHT"` (new/context side) or `"LEFT"` (deleted/old side).
    pub diff_side: String,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub is_collapsed: bool,
    pub comments: Vec<ReviewThreadComment>,
}

/// One draft inline comment inside the viewer's server-side `PENDING` review.
///
/// Private on GitHub until the enclosing pending review is submitted.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingReviewDraft {
    pub comment_id: String,
    pub thread_id: Option<String>,
    pub path: String,
    pub line: Option<u64>,
    pub start_line: Option<u64>,
    /// `"RIGHT"` or `"LEFT"`.
    pub diff_side: String,
    pub body: String,
    pub created_at: String,
    pub updated_at: String,
}

/// The signed-in viewer's active server-side `PENDING` review on a pull request.
///
/// GitHub permits at most one `PENDING` review per user per pull request; this
/// struct holds its node ID so subsequent draft mutations attach to it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingReview {
    pub id: String,
    pub body: String,
    pub commit_oid: String,
    pub drafts: Vec<PendingReviewDraft>,
}

/// Full server-synced review state for one pull request.
///
/// Returned by the read-only `cmd_github_pr_review_state` command and refreshed
/// after every review sync mutation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestReviewState {
    pub pull_request_id: String,
    pub number: u64,
    pub viewer_login: String,
    pub head_oid: String,
    pub threads: Vec<ReviewThread>,
    pub pending_review: Option<PendingReview>,
    pub synced_at: String,
    pub has_more_threads: bool,
}

/// Outcome of one gated review sync mutation, carrying the refreshed server
/// state so the frontend reconciles atomically without a second IPC round-trip.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReviewSyncState {
    pub state: PullRequestReviewState,
    pub message: String,
    pub conflict_reconciled: bool,
}

/// Every write mutation supported by `cmd_github_pr_review_sync_action`.
///
/// Tagged with `kind` in `snake_case` to mirror [`PrAction`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewSyncAction {
    AddDraftComment {
        number: u64,
        pull_request_id: String,
        pending_review_id: Option<String>,
        path: String,
        line: u64,
        start_line: Option<u64>,
        side: String,
        body: String,
        commit_oid: Option<String>,
    },
    UpdateDraftComment {
        number: u64,
        comment_id: String,
        body: String,
    },
    DeleteDraftComment {
        number: u64,
        comment_id: String,
    },
    SubmitPendingReview {
        number: u64,
        pull_request_review_id: String,
        verdict: PrReviewVerdict,
        body: String,
    },
    ReplyToThread {
        number: u64,
        thread_id: String,
        pull_request_review_id: Option<String>,
        body: String,
    },
    ResolveThread {
        number: u64,
        thread_id: String,
    },
    UnresolveThread {
        number: u64,
        thread_id: String,
    },
}

impl ReviewSyncAction {
    /// Pull request number targeted by this mutation, used to reload state.
    pub fn number(&self) -> u64 {
        match self {
            Self::AddDraftComment { number, .. }
            | Self::UpdateDraftComment { number, .. }
            | Self::DeleteDraftComment { number, .. }
            | Self::SubmitPendingReview { number, .. }
            | Self::ReplyToThread { number, .. }
            | Self::ResolveThread { number, .. }
            | Self::UnresolveThread { number, .. } => *number,
        }
    }
}

const PR_REVIEW_STATE_QUERY: &str = r#"query($owner: String!, $name: String!, $number: Int!) {
  viewer { login }
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      id
      headRefOid
      reviewThreads(first: 100) {
        pageInfo { hasNextPage }
        nodes {
          id
          isResolved
          isOutdated
          isCollapsed
          path
          line
          originalLine
          startLine
          diffSide
          comments(first: 50) {
            nodes {
              id
              databaseId
              author { login }
              body
              createdAt
              updatedAt
              url
              pullRequestReview { id state }
            }
          }
        }
      }
      reviews(first: 20, states: [PENDING]) {
        nodes {
          id
          body
          author { login }
          commit { oid }
          comments(first: 100) {
            nodes {
              id
              path
              line
              originalLine
              startLine
              diffSide
              body
              createdAt
              updatedAt
            }
          }
        }
      }
    }
  }
}"#;

const ADD_PR_REVIEW_MUTATION: &str = r#"mutation($pullRequestId: ID!, $commitOID: GitObjectID) {
  addPullRequestReview(input: { pullRequestId: $pullRequestId, commitOID: $commitOID }) {
    pullRequestReview { id }
  }
}"#;

const ADD_PR_REVIEW_NO_OID_MUTATION: &str = r#"mutation($pullRequestId: ID!) {
  addPullRequestReview(input: { pullRequestId: $pullRequestId }) {
    pullRequestReview { id }
  }
}"#;

const ADD_PR_REVIEW_THREAD_MUTATION: &str = r#"mutation($pullRequestReviewId: ID!, $path: String!, $line: Int!, $side: DiffSide!, $body: String!) {
  addPullRequestReviewThread(input: {
    pullRequestReviewId: $pullRequestReviewId,
    path: $path,
    line: $line,
    side: $side,
    body: $body
  }) {
    thread {
      id
      comments(first: 1) { nodes { id } }
    }
  }
}"#;

const ADD_PR_REVIEW_THREAD_RANGE_MUTATION: &str = r#"mutation($pullRequestReviewId: ID!, $path: String!, $line: Int!, $startLine: Int!, $side: DiffSide!, $startSide: DiffSide!, $body: String!) {
  addPullRequestReviewThread(input: {
    pullRequestReviewId: $pullRequestReviewId,
    path: $path,
    line: $line,
    startLine: $startLine,
    side: $side,
    startSide: $startSide,
    body: $body
  }) {
    thread {
      id
      comments(first: 1) { nodes { id } }
    }
  }
}"#;

const UPDATE_PR_REVIEW_COMMENT_MUTATION: &str = r#"mutation($pullRequestReviewCommentId: ID!, $body: String!) {
  updatePullRequestReviewComment(input: {
    pullRequestReviewCommentId: $pullRequestReviewCommentId,
    body: $body
  }) {
    pullRequestReviewComment { id }
  }
}"#;

const DELETE_PR_REVIEW_COMMENT_MUTATION: &str = r#"mutation($id: ID!) {
  deletePullRequestReviewComment(input: { id: $id }) {
    pullRequestReview { id }
  }
}"#;

const SUBMIT_PR_REVIEW_MUTATION: &str = r#"mutation($pullRequestReviewId: ID!, $event: PullRequestReviewEvent!, $body: String) {
  submitPullRequestReview(input: {
    pullRequestReviewId: $pullRequestReviewId,
    event: $event,
    body: $body
  }) {
    pullRequestReview { id state }
  }
}"#;

const SUBMIT_PR_REVIEW_NO_BODY_MUTATION: &str = r#"mutation($pullRequestReviewId: ID!, $event: PullRequestReviewEvent!) {
  submitPullRequestReview(input: {
    pullRequestReviewId: $pullRequestReviewId,
    event: $event
  }) {
    pullRequestReview { id state }
  }
}"#;

const ADD_PR_REVIEW_THREAD_REPLY_MUTATION: &str = r#"mutation($pullRequestReviewThreadId: ID!, $body: String!) {
  addPullRequestReviewThreadReply(input: {
    pullRequestReviewThreadId: $pullRequestReviewThreadId,
    body: $body
  }) {
    comment { id }
  }
}"#;

const ADD_PR_REVIEW_THREAD_REPLY_IN_REVIEW_MUTATION: &str = r#"mutation($pullRequestReviewThreadId: ID!, $pullRequestReviewId: ID!, $body: String!) {
  addPullRequestReviewThreadReply(input: {
    pullRequestReviewThreadId: $pullRequestReviewThreadId,
    pullRequestReviewId: $pullRequestReviewId,
    body: $body
  }) {
    comment { id }
  }
}"#;

const RESOLVE_REVIEW_THREAD_MUTATION: &str = r#"mutation($threadId: ID!) {
  resolveReviewThread(input: { threadId: $threadId }) {
    thread { id isResolved }
  }
}"#;

const UNRESOLVE_REVIEW_THREAD_MUTATION: &str = r#"mutation($threadId: ID!) {
  unresolveReviewThread(input: { threadId: $threadId }) {
    thread { id isResolved }
  }
}"#;

fn now_unix_string() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs().to_string())
        .unwrap_or_else(|_| "0".to_string())
}

fn validate_node_id(label: &str, id: &str) -> Result<(), CommandError> {
    let trimmed = id.trim();
    if trimmed.is_empty()
        || trimmed.len() > 256
        || trimmed.bytes().any(|b| b.is_ascii_control() || b == b' ')
    {
        return Err(format!("Invalid {label} identifier").into());
    }
    Ok(())
}

fn validate_diff_side(side: &str) -> Result<&'static str, CommandError> {
    match side.trim().to_ascii_uppercase().as_str() {
        "LEFT" | "OLD" => Ok("LEFT"),
        "RIGHT" | "NEW" | "CTX" => Ok("RIGHT"),
        _ => Err("Diff side must be LEFT or RIGHT".into()),
    }
}

fn validate_path(path: &str) -> Result<(), CommandError> {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b.is_ascii_control()) {
        return Err("Review comment needs a valid file path".into());
    }
    Ok(())
}

fn validate_non_empty_comment(subject: &str, body: &str) -> Result<(), CommandError> {
    validate_gh_body(subject, body)?;
    if body.trim().is_empty() {
        return Err(format!("{subject} cannot be empty").into());
    }
    Ok(())
}

fn push_string_field(args: &mut Vec<String>, key: &str, value: &str) {
    args.push("-f".to_string());
    args.push(format!("{key}={value}"));
}

fn push_int_field(args: &mut Vec<String>, key: &str, value: u64) {
    args.push("-F".to_string());
    args.push(format!("{key}={value}"));
}

/// Builds the read-only `gh api graphql` argv for [`fetch_pr_review_state`].
pub(crate) fn review_state_query_argv(
    remote: &GitHubRepoRef,
    number: u64,
) -> Result<Vec<String>, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let mut args = vec!["api".to_string(), "graphql".to_string()];
    push_string_field(&mut args, "owner", &remote.owner);
    push_string_field(&mut args, "name", &remote.name);
    push_int_field(&mut args, "number", number);
    push_string_field(&mut args, "query", PR_REVIEW_STATE_QUERY);
    args.extend(api_host_flags(remote));
    Ok(args)
}

/// Builds the full `gh api graphql` argv (including leading `"gh"`) to open a
/// server-side `PENDING` review via `addPullRequestReview`.
pub fn create_pending_review_argv(
    remote: &GitHubRepoRef,
    pull_request_id: &str,
    commit_oid: Option<&str>,
) -> Result<Vec<String>, CommandError> {
    validate_node_id("pull request", pull_request_id)?;
    let mut args = vec!["gh".to_string(), "api".to_string(), "graphql".to_string()];
    push_string_field(&mut args, "pullRequestId", pull_request_id.trim());
    if let Some(oid) = commit_oid.map(str::trim).filter(|s| !s.is_empty()) {
        if !matches!(oid.len(), 40 | 64) || !oid.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err("Invalid commit OID for pending review".into());
        }
        push_string_field(&mut args, "commitOID", oid);
        push_string_field(&mut args, "query", ADD_PR_REVIEW_MUTATION);
    } else {
        push_string_field(&mut args, "query", ADD_PR_REVIEW_NO_OID_MUTATION);
    }
    args.extend(api_host_flags(remote));
    Ok(args)
}

/// Builds the full `gh api graphql` argv (including leading `"gh"`) for one
/// [`ReviewSyncAction`] mutation.
///
/// For [`ReviewSyncAction::AddDraftComment`], `resolved_pending_review_id` must
/// be supplied (either from the action or newly created by
/// [`create_pending_review_argv`]).
pub fn review_sync_mutation_argv(
    remote: &GitHubRepoRef,
    action: &ReviewSyncAction,
    resolved_pending_review_id: Option<&str>,
) -> Result<Vec<String>, CommandError> {
    if action.number() == 0 {
        return Err("Invalid pull request number".into());
    }
    let mut args = vec!["gh".to_string(), "api".to_string(), "graphql".to_string()];
    match action {
        ReviewSyncAction::AddDraftComment {
            path,
            line,
            start_line,
            side,
            body,
            ..
        } => {
            let review_id = resolved_pending_review_id
                .ok_or("Missing pending review identifier for draft comment")?;
            validate_node_id("pending review", review_id)?;
            validate_path(path)?;
            if *line == 0 {
                return Err("Review comment needs a valid line number".into());
            }
            let diff_side = validate_diff_side(side)?;
            validate_non_empty_comment("Draft comment", body)?;
            push_string_field(&mut args, "pullRequestReviewId", review_id.trim());
            push_string_field(&mut args, "path", path.trim());
            push_int_field(&mut args, "line", *line);
            push_string_field(&mut args, "side", diff_side);
            push_string_field(&mut args, "body", body);
            if let Some(start) = start_line.filter(|s| *s > 0 && *s < *line) {
                push_int_field(&mut args, "startLine", start);
                push_string_field(&mut args, "startSide", diff_side);
                push_string_field(&mut args, "query", ADD_PR_REVIEW_THREAD_RANGE_MUTATION);
            } else {
                push_string_field(&mut args, "query", ADD_PR_REVIEW_THREAD_MUTATION);
            }
        }
        ReviewSyncAction::UpdateDraftComment {
            comment_id, body, ..
        } => {
            validate_node_id("draft comment", comment_id)?;
            validate_non_empty_comment("Draft comment", body)?;
            push_string_field(&mut args, "pullRequestReviewCommentId", comment_id.trim());
            push_string_field(&mut args, "body", body);
            push_string_field(&mut args, "query", UPDATE_PR_REVIEW_COMMENT_MUTATION);
        }
        ReviewSyncAction::DeleteDraftComment { comment_id, .. } => {
            validate_node_id("draft comment", comment_id)?;
            push_string_field(&mut args, "id", comment_id.trim());
            push_string_field(&mut args, "query", DELETE_PR_REVIEW_COMMENT_MUTATION);
        }
        ReviewSyncAction::SubmitPendingReview {
            pull_request_review_id,
            verdict,
            body,
            ..
        } => {
            validate_node_id("pending review", pull_request_review_id)?;
            validate_gh_body("Review", body)?;
            let event = match verdict {
                PrReviewVerdict::Approve => "APPROVE",
                PrReviewVerdict::RequestChanges => "REQUEST_CHANGES",
                PrReviewVerdict::Comment => "COMMENT",
            };
            push_string_field(
                &mut args,
                "pullRequestReviewId",
                pull_request_review_id.trim(),
            );
            push_string_field(&mut args, "event", event);
            if !body.trim().is_empty() {
                push_string_field(&mut args, "body", body);
                push_string_field(&mut args, "query", SUBMIT_PR_REVIEW_MUTATION);
            } else {
                push_string_field(&mut args, "query", SUBMIT_PR_REVIEW_NO_BODY_MUTATION);
            }
        }
        ReviewSyncAction::ReplyToThread {
            thread_id,
            pull_request_review_id,
            body,
            ..
        } => {
            validate_node_id("review thread", thread_id)?;
            validate_non_empty_comment("Reply", body)?;
            push_string_field(&mut args, "pullRequestReviewThreadId", thread_id.trim());
            push_string_field(&mut args, "body", body);
            if let Some(review_id) = pull_request_review_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                validate_node_id("pending review", review_id)?;
                push_string_field(&mut args, "pullRequestReviewId", review_id);
                push_string_field(
                    &mut args,
                    "query",
                    ADD_PR_REVIEW_THREAD_REPLY_IN_REVIEW_MUTATION,
                );
            } else {
                push_string_field(&mut args, "query", ADD_PR_REVIEW_THREAD_REPLY_MUTATION);
            }
        }
        ReviewSyncAction::ResolveThread { thread_id, .. } => {
            validate_node_id("review thread", thread_id)?;
            push_string_field(&mut args, "threadId", thread_id.trim());
            push_string_field(&mut args, "query", RESOLVE_REVIEW_THREAD_MUTATION);
        }
        ReviewSyncAction::UnresolveThread { thread_id, .. } => {
            validate_node_id("review thread", thread_id)?;
            push_string_field(&mut args, "threadId", thread_id.trim());
            push_string_field(&mut args, "query", UNRESOLVE_REVIEW_THREAD_MUTATION);
        }
    }
    args.extend(api_host_flags(remote));
    Ok(args)
}

/// Classifies GraphQL error messages that indicate a concurrent browser session
/// created, modified, submitted, or deleted the viewer's pending review.
pub fn is_pending_review_conflict_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("only have one pending review")
        || lower.contains("already been submitted")
        || lower.contains("pull request review is not pending")
        || lower.contains("could not resolve to a node")
        || lower.contains("pull request review comment") && lower.contains("not found")
        || lower.contains("review thread") && lower.contains("not found")
}

fn graphql_errors_message(payload: &Value) -> Option<String> {
    let errors = payload.get("errors")?.as_array()?;
    if errors.is_empty() {
        return None;
    }
    let joined: Vec<String> = errors
        .iter()
        .filter_map(|e| e.get("message").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if joined.is_empty() {
        Some("GitHub GraphQL returned an unspecified error".to_string())
    } else {
        Some(joined.join("; "))
    }
}

/// Parses the GraphQL response of [`PR_REVIEW_STATE_QUERY`] into a normalized
/// [`PullRequestReviewState`].
pub fn parse_pr_review_state(
    stdout: &[u8],
    number: u64,
    synced_at: String,
) -> Result<PullRequestReviewState, CommandError> {
    let payload: Value = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse GitHub review state response: {e}"))?;
    if let Some(err) = graphql_errors_message(&payload) {
        return Err(bounded_error(err).into());
    }
    let data = payload
        .get("data")
        .ok_or("GitHub review state response missing data")?;
    let viewer_login = data
        .pointer("/viewer/login")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let pr = data
        .pointer("/repository/pullRequest")
        .filter(|v| !v.is_null())
        .ok_or_else(|| format!("Pull request #{number} was not found on GitHub"))?;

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
    let has_more_threads = pr
        .pointer("/reviewThreads/pageInfo/hasNextPage")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut comment_to_thread: HashMap<String, String> = HashMap::new();
    let mut threads: Vec<ReviewThread> = Vec::new();
    if let Some(nodes) = pr.pointer("/reviewThreads/nodes").and_then(Value::as_array) {
        for node in nodes {
            if node.is_null() {
                continue;
            }
            let thread_id = node
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if thread_id.is_empty() {
                continue;
            }
            let mut comments = Vec::new();
            if let Some(comment_nodes) = node.pointer("/comments/nodes").and_then(Value::as_array) {
                for c in comment_nodes {
                    if c.is_null() {
                        continue;
                    }
                    let cid = c
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    if cid.is_empty() {
                        continue;
                    }
                    comment_to_thread.insert(cid.clone(), thread_id.clone());
                    let review_state = c
                        .pointer("/pullRequestReview/state")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let is_pending = review_state.eq_ignore_ascii_case("PENDING");
                    comments.push(ReviewThreadComment {
                        id: cid,
                        database_id: c.get("databaseId").and_then(Value::as_u64),
                        author: c
                            .pointer("/author/login")
                            .and_then(Value::as_str)
                            .unwrap_or("ghost")
                            .to_string(),
                        body: sanitize_gh_body(
                            c.get("body").and_then(Value::as_str).unwrap_or_default(),
                        ),
                        created_at: c
                            .get("createdAt")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        updated_at: c
                            .get("updatedAt")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        is_pending,
                        url: c
                            .get("url")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                    });
                }
            }
            // Threads whose only comments are pending drafts are rendered as
            // editable Pending draft cards from `pending_review.drafts`.
            let has_published = comments.iter().any(|c| !c.is_pending);
            if !has_published {
                continue;
            }
            threads.push(ReviewThread {
                id: thread_id,
                path: node
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                line: node.get("line").and_then(Value::as_u64),
                original_line: node.get("originalLine").and_then(Value::as_u64),
                start_line: node.get("startLine").and_then(Value::as_u64),
                diff_side: node
                    .get("diffSide")
                    .and_then(Value::as_str)
                    .unwrap_or("RIGHT")
                    .to_string(),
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
            });
        }
    }

    let mut pending_review: Option<PendingReview> = None;
    if let Some(review_nodes) = pr.pointer("/reviews/nodes").and_then(Value::as_array) {
        for r in review_nodes {
            if r.is_null() {
                continue;
            }
            let author_login = r
                .pointer("/author/login")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !viewer_login.is_empty()
                && !author_login.is_empty()
                && !author_login.eq_ignore_ascii_case(&viewer_login)
            {
                continue;
            }
            let id = r
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if id.is_empty() {
                continue;
            }
            let mut drafts = Vec::new();
            if let Some(draft_nodes) = r.pointer("/comments/nodes").and_then(Value::as_array) {
                for d in draft_nodes {
                    if d.is_null() {
                        continue;
                    }
                    let comment_id = d
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    if comment_id.is_empty() {
                        continue;
                    }
                    let line = d
                        .get("line")
                        .and_then(Value::as_u64)
                        .or_else(|| d.get("originalLine").and_then(Value::as_u64));
                    drafts.push(PendingReviewDraft {
                        thread_id: comment_to_thread.get(&comment_id).cloned(),
                        comment_id,
                        path: d
                            .get("path")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        line,
                        start_line: d.get("startLine").and_then(Value::as_u64),
                        diff_side: d
                            .get("diffSide")
                            .and_then(Value::as_str)
                            .unwrap_or("RIGHT")
                            .to_string(),
                        body: sanitize_gh_body(
                            d.get("body").and_then(Value::as_str).unwrap_or_default(),
                        ),
                        created_at: d
                            .get("createdAt")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        updated_at: d
                            .get("updatedAt")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                    });
                }
            }
            pending_review = Some(PendingReview {
                id,
                body: sanitize_gh_body(r.get("body").and_then(Value::as_str).unwrap_or_default()),
                commit_oid: r
                    .pointer("/commit/oid")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                drafts,
            });
            break;
        }
    }

    Ok(PullRequestReviewState {
        pull_request_id,
        number,
        viewer_login,
        head_oid,
        threads,
        pending_review,
        synced_at,
        has_more_threads,
    })
}

/// Loads published review threads and the viewer's active server-side `PENDING`
/// review for pull request `number`. Read-only and ungated.
pub fn fetch_pr_review_state(
    repo_path: &str,
    number: u64,
) -> Result<PullRequestReviewState, CommandError> {
    let _repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let args = review_state_query_argv(&remote, number)?;
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let captured = capture_command("gh", &refs, None, GRAPHQL_READ_TIMEOUT, &[])
        .map_err(|e| e.wrap(|e| bounded_error(e.to_string())))?;
    if captured.status_code != 0 {
        let stderr = String::from_utf8_lossy(&captured.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&captured.stdout).trim().to_string();
        let msg = if !stderr.is_empty() { stderr } else { stdout };
        return Err(bounded_error(if msg.is_empty() {
            format!("gh api graphql exited with {}", captured.status_code)
        } else {
            msg
        })
        .into());
    }
    parse_pr_review_state(&captured.stdout, number, now_unix_string())
}

/// Command-gate callback judging the exact `gh api graphql` argv before it runs.
pub type ReviewSyncGate<'a> = &'a dyn Fn(&str, &[&str]) -> Result<(), String>;

fn run_gated_graphql(
    repo_path: &str,
    argv: &[String],
    gate: ReviewSyncGate<'_>,
) -> Result<Value, CommandError> {
    let repo = validate_repo(repo_path)?;
    if argv.first().map(String::as_str) != Some("gh")
        || argv.get(1).map(String::as_str) != Some("api")
        || argv.get(2).map(String::as_str) != Some("graphql")
    {
        return Err("Not a GitHub GraphQL command".into());
    }
    let full_refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    gate(repo_path, &full_refs).map_err(CommandError::plain)?;
    let gh_args: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
    let stdout = run_command_in("gh", &gh_args, GRAPHQL_WRITE_TIMEOUT, Some(&repo))
        .map_err(|e| e.wrap(|e| bounded_error(e.to_string())))?;
    let payload: Value = serde_json::from_slice(&stdout)
        .map_err(|e| format!("could not parse GitHub GraphQL mutation response: {e}"))?;
    if let Some(err) = graphql_errors_message(&payload) {
        return Err(bounded_error(err).into());
    }
    Ok(payload)
}

/// Executes one [`ReviewSyncAction`] through `gate`, reconciles single-pending-
/// review conflicts when creating a draft, and reloads [`PullRequestReviewState`].
pub fn execute_review_sync_action(
    repo_path: &str,
    action: &ReviewSyncAction,
    gate: ReviewSyncGate<'_>,
) -> Result<ReviewSyncState, CommandError> {
    let _repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let mut conflict_reconciled = false;

    let message = match action {
        ReviewSyncAction::AddDraftComment {
            number,
            pull_request_id,
            pending_review_id,
            commit_oid,
            ..
        } => {
            let review_id = match pending_review_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(existing) => existing.to_string(),
                None => {
                    let create_argv = create_pending_review_argv(
                        &remote,
                        pull_request_id,
                        commit_oid.as_deref(),
                    )?;
                    match run_gated_graphql(repo_path, &create_argv, gate) {
                        Ok(payload) => payload
                            .pointer("/data/addPullRequestReview/pullRequestReview/id")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned)
                            .ok_or("GitHub did not return a pending review ID")?,
                        Err(err) if is_pending_review_conflict_error(err.message()) => {
                            // A concurrent browser session already opened the
                            // viewer's single PENDING review; reload and reuse it.
                            let refreshed = fetch_pr_review_state(repo_path, *number)?;
                            if let Some(pending) = refreshed.pending_review {
                                conflict_reconciled = true;
                                pending.id
                            } else {
                                return Err(err);
                            }
                        }
                        Err(err) => return Err(err),
                    }
                }
            };
            let thread_argv = review_sync_mutation_argv(&remote, action, Some(&review_id))?;
            run_gated_graphql(repo_path, &thread_argv, gate)?;
            "Pending draft synced with GitHub.".to_string()
        }
        ReviewSyncAction::UpdateDraftComment { .. } => {
            let argv = review_sync_mutation_argv(&remote, action, None)?;
            run_gated_graphql(repo_path, &argv, gate)?;
            "Pending draft updated on GitHub.".to_string()
        }
        ReviewSyncAction::DeleteDraftComment { .. } => {
            let argv = review_sync_mutation_argv(&remote, action, None)?;
            run_gated_graphql(repo_path, &argv, gate)?;
            "Pending draft deleted from GitHub.".to_string()
        }
        ReviewSyncAction::SubmitPendingReview { verdict, .. } => {
            let argv = review_sync_mutation_argv(&remote, action, None)?;
            run_gated_graphql(repo_path, &argv, gate)?;
            match verdict {
                PrReviewVerdict::Approve => "Pending review approved and submitted.".to_string(),
                PrReviewVerdict::RequestChanges => {
                    "Pending review submitted with requested changes.".to_string()
                }
                PrReviewVerdict::Comment => "Pending review submitted.".to_string(),
            }
        }
        ReviewSyncAction::ReplyToThread { .. } => {
            let argv = review_sync_mutation_argv(&remote, action, None)?;
            run_gated_graphql(repo_path, &argv, gate)?;
            "Reply posted to thread.".to_string()
        }
        ReviewSyncAction::ResolveThread { .. } => {
            let argv = review_sync_mutation_argv(&remote, action, None)?;
            run_gated_graphql(repo_path, &argv, gate)?;
            "Thread resolved.".to_string()
        }
        ReviewSyncAction::UnresolveThread { .. } => {
            let argv = review_sync_mutation_argv(&remote, action, None)?;
            run_gated_graphql(repo_path, &argv, gate)?;
            "Thread reopened.".to_string()
        }
    };

    let state = fetch_pr_review_state(repo_path, action.number())?;
    Ok(ReviewSyncState {
        state,
        message,
        conflict_reconciled,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dot_com_remote() -> GitHubRepoRef {
        GitHubRepoRef {
            host: "github.com".into(),
            owner: "waylode".into(),
            name: "core".into(),
        }
    }

    fn ghes_remote() -> GitHubRepoRef {
        GitHubRepoRef {
            host: "github.enterprise.internal".into(),
            owner: "waylode".into(),
            name: "core".into(),
        }
    }

    #[test]
    fn review_state_query_pins_ghes_host_and_never_uses_repo_flag() {
        let dot_com = review_state_query_argv(&dot_com_remote(), 142).unwrap();
        assert_eq!(dot_com[0], "api");
        assert_eq!(dot_com[1], "graphql");
        assert!(!dot_com.contains(&"--hostname".to_string()));
        assert!(!dot_com.contains(&"--repo".to_string()));
        assert!(dot_com.contains(&"number=142".to_string()));

        let ghes = review_state_query_argv(&ghes_remote(), 142).unwrap();
        assert!(ghes
            .windows(2)
            .any(|w| w == ["--hostname", "github.enterprise.internal"]));
        assert!(!ghes.contains(&"--repo".to_string()));
    }

    #[test]
    fn mutation_argv_uses_raw_f_for_user_text_and_pins_host() {
        let action = ReviewSyncAction::AddDraftComment {
            number: 142,
            pull_request_id: "PR_kwDO123".into(),
            pending_review_id: Some("PRR_kwDO456".into()),
            path: "src-tauri/src/github/mod.rs".into(),
            line: 2928,
            start_line: None,
            side: "RIGHT".into(),
            body: "@etc/passwd should stay literal".into(),
            commit_oid: None,
        };
        let argv = review_sync_mutation_argv(&ghes_remote(), &action, Some("PRR_kwDO456")).unwrap();
        assert_eq!(argv[0], "gh");
        assert_eq!(argv[1], "api");
        assert_eq!(argv[2], "graphql");
        assert!(argv
            .windows(2)
            .any(|w| w == ["-f", "body=@etc/passwd should stay literal"]));
        assert!(argv.windows(2).any(|w| w == ["-F", "line=2928"]));
        assert!(argv
            .windows(2)
            .any(|w| w == ["--hostname", "github.enterprise.internal"]));
        assert!(!argv.contains(&"--repo".to_string()));
    }

    #[test]
    fn mutation_argv_builds_all_supported_mutations() {
        let remote = dot_com_remote();
        let create = create_pending_review_argv(&remote, "PR_1", Some(&"a".repeat(40))).unwrap();
        assert!(create.iter().any(|a| a.contains("addPullRequestReview")));

        let update = review_sync_mutation_argv(
            &remote,
            &ReviewSyncAction::UpdateDraftComment {
                number: 1,
                comment_id: "PRRC_1".into(),
                body: "Updated note".into(),
            },
            None,
        )
        .unwrap();
        assert!(update
            .iter()
            .any(|a| a.contains("updatePullRequestReviewComment")));

        let delete = review_sync_mutation_argv(
            &remote,
            &ReviewSyncAction::DeleteDraftComment {
                number: 1,
                comment_id: "PRRC_1".into(),
            },
            None,
        )
        .unwrap();
        assert!(delete
            .iter()
            .any(|a| a.contains("deletePullRequestReviewComment")));

        let submit = review_sync_mutation_argv(
            &remote,
            &ReviewSyncAction::SubmitPendingReview {
                number: 1,
                pull_request_review_id: "PRR_1".into(),
                verdict: PrReviewVerdict::Approve,
                body: "LGTM".into(),
            },
            None,
        )
        .unwrap();
        assert!(submit.iter().any(|a| a.contains("submitPullRequestReview")));
        assert!(submit.windows(2).any(|w| w == ["-f", "event=APPROVE"]));

        let reply = review_sync_mutation_argv(
            &remote,
            &ReviewSyncAction::ReplyToThread {
                number: 1,
                thread_id: "PRRT_1".into(),
                pull_request_review_id: None,
                body: "Fixed in latest commit".into(),
            },
            None,
        )
        .unwrap();
        assert!(reply
            .iter()
            .any(|a| a.contains("addPullRequestReviewThreadReply")));

        let resolve = review_sync_mutation_argv(
            &remote,
            &ReviewSyncAction::ResolveThread {
                number: 1,
                thread_id: "PRRT_1".into(),
            },
            None,
        )
        .unwrap();
        assert!(resolve.iter().any(|a| a.contains("resolveReviewThread")));

        let unresolve = review_sync_mutation_argv(
            &remote,
            &ReviewSyncAction::UnresolveThread {
                number: 1,
                thread_id: "PRRT_1".into(),
            },
            None,
        )
        .unwrap();
        assert!(unresolve
            .iter()
            .any(|a| a.contains("unresolveReviewThread")));
    }

    #[test]
    fn parses_published_threads_and_viewer_pending_review() {
        let json = br#"{
          "data": {
            "viewer": { "login": "bharath" },
            "repository": {
              "pullRequest": {
                "id": "PR_142",
                "headRefOid": "8f3c1a28f3c1a28f3c1a28f3c1a28f3c1a28f3c1",
                "reviewThreads": {
                  "pageInfo": { "hasNextPage": false },
                  "nodes": [
                    {
                      "id": "PRRT_1",
                      "isResolved": false,
                      "isOutdated": false,
                      "isCollapsed": false,
                      "path": "src-tauri/src/github/mod.rs",
                      "line": 2914,
                      "originalLine": 2914,
                      "startLine": null,
                      "diffSide": "RIGHT",
                      "comments": {
                        "nodes": [
                          {
                            "id": "PRRC_1",
                            "databaseId": 1001,
                            "author": { "login": "maya-patel" },
                            "body": "Guard against dropped sender?",
                            "createdAt": "2026-12-09T18:00:00Z",
                            "updatedAt": "2026-12-09T18:00:00Z",
                            "url": "https://github.com/waylode/core/pull/142#discussion_r1001",
                            "pullRequestReview": { "id": "PRR_PUB", "state": "COMMENTED" }
                          }
                        ]
                      }
                    },
                    {
                      "id": "PRRT_DRAFT",
                      "isResolved": false,
                      "isOutdated": false,
                      "isCollapsed": false,
                      "path": "src-tauri/src/github/mod.rs",
                      "line": 2928,
                      "originalLine": 2928,
                      "startLine": null,
                      "diffSide": "RIGHT",
                      "comments": {
                        "nodes": [
                          {
                            "id": "PRRC_DRAFT_1",
                            "databaseId": 1002,
                            "author": { "login": "bharath" },
                            "body": "Drop lock before await.",
                            "createdAt": "2026-12-09T19:00:00Z",
                            "updatedAt": "2026-12-09T19:00:00Z",
                            "url": "",
                            "pullRequestReview": { "id": "PRR_PENDING", "state": "PENDING" }
                          }
                        ]
                      }
                    }
                  ]
                },
                "reviews": {
                  "nodes": [
                    {
                      "id": "PRR_PENDING",
                      "body": "Draft summary",
                      "author": { "login": "bharath" },
                      "commit": { "oid": "8f3c1a28f3c1a28f3c1a28f3c1a28f3c1a28f3c1" },
                      "comments": {
                        "nodes": [
                          {
                            "id": "PRRC_DRAFT_1",
                            "path": "src-tauri/src/github/mod.rs",
                            "line": 2928,
                            "originalLine": 2928,
                            "startLine": null,
                            "diffSide": "RIGHT",
                            "body": "Drop lock before await.",
                            "createdAt": "2026-12-09T19:00:00Z",
                            "updatedAt": "2026-12-09T19:00:00Z"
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

        let state = parse_pr_review_state(json, 142, "1700000000".into()).unwrap();
        assert_eq!(state.pull_request_id, "PR_142");
        assert_eq!(state.viewer_login, "bharath");
        assert_eq!(state.threads.len(), 1);
        assert_eq!(state.threads[0].id, "PRRT_1");
        assert_eq!(state.threads[0].comments[0].author, "maya-patel");

        let pending = state.pending_review.expect("expected pending review");
        assert_eq!(pending.id, "PRR_PENDING");
        assert_eq!(pending.drafts.len(), 1);
        assert_eq!(pending.drafts[0].comment_id, "PRRC_DRAFT_1");
        assert_eq!(pending.drafts[0].thread_id.as_deref(), Some("PRRT_DRAFT"));
        assert_eq!(pending.drafts[0].line, Some(2928));
    }

    #[test]
    fn classifies_concurrent_pending_review_conflicts() {
        assert!(is_pending_review_conflict_error(
            "GraphQL: User can only have one pending review per pull request"
        ));
        assert!(is_pending_review_conflict_error(
            "Pull request review has already been submitted"
        ));
        assert!(is_pending_review_conflict_error(
            "Could not resolve to a node with the global id of 'PRR_123'"
        ));
        assert!(!is_pending_review_conflict_error("API rate limit exceeded"));
    }
}
