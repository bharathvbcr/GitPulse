//! GraphQL pull request review session: inline review threads, viewer pending
//! reviews, atomic batched review submission, thread replies, and thread
//! resolution/unresolution.
//!
//! Built on [`super::gh_graphql_args`], [`super::api_host_flags`], and
//! [`super::actions::run_gh_in`]. Every mutating command builds its exact
//! `gh api graphql` argv once so the command gate judges the exact line that
//! executes. Every user-controlled string travels via `-f` (raw string), never
//! `-F`, so `@file` syntax in review text can never read local files.

use super::actions::run_gh_in;
use super::{
    api_host_flags, discover_github_remote, gh_graphql_args, gh_unavailable_reason, probe_gh_cli,
    validate_gh_body, GitHubRepoRef,
};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Maximum inline draft comments accepted in a single batch review submission.
const MAX_BATCH_COMMENTS: usize = 100;
/// Maximum byte length for a GitHub GraphQL node ID.
const MAX_NODE_ID_BYTES: usize = 256;
/// Maximum byte length for a repository-relative file path.
const MAX_PATH_BYTES: usize = 4096;

/// One comment inside a GitHub pull request review thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestReviewComment {
    pub id: String,
    pub author: String,
    pub avatar_url: String,
    pub body: String,
    pub created_at: String,
    pub url: String,
    pub is_pending: bool,
}

/// One line-anchored review thread on a pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestReviewThread {
    pub id: String,
    pub path: String,
    pub line: Option<u32>,
    pub start_line: Option<u32>,
    pub diff_side: String,
    pub start_diff_side: Option<String>,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub comments: Vec<PullRequestReviewComment>,
}

/// The authenticated viewer's active `PENDING` review on the pull request, if any.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingPullRequestReview {
    pub id: String,
    pub body: String,
    pub commit_oid: String,
    pub comment_count: u32,
    pub url: String,
}

/// Snapshot of a pull request's inline review threads and viewer pending review,
/// fetched in one GraphQL round trip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestReviewState {
    pub pull_request_id: String,
    pub head_oid: String,
    pub viewer_login: String,
    pub threads: Vec<PullRequestReviewThread>,
    pub threads_truncated: bool,
    pub pending_review: Option<PendingPullRequestReview>,
}

/// One line-anchored draft comment to include in a batched review submission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftReviewCommentInput {
    pub path: String,
    pub line: u32,
    pub start_line: Option<u32>,
    pub side: String,
    pub start_side: Option<String>,
    pub body: String,
}

/// Request payload for [`cmd_github_pr_submit_review_batch`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewBatchRequest {
    pub number: u64,
    pub pull_request_id: String,
    pub head_oid: String,
    pub verdict: String,
    pub body: String,
    pub comments: Vec<DraftReviewCommentInput>,
    pub pending_review_id: Option<String>,
    pub discard_pending: bool,
}

/// Result of submitting (or discarding) a batched pull request review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewBatchResult {
    pub review_id: String,
    pub state: String,
    pub url: String,
    pub submitted_comments: u32,
}

/// Result of replying to an existing pull request review thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadReplyResult {
    pub comment_id: String,
    pub url: String,
}

/// Result of resolving or unresolving a pull request review thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadResolveResult {
    pub thread_id: String,
    pub is_resolved: bool,
}

const PR_REVIEW_STATE_QUERY: &str = "\
query($owner: String!, $name: String!, $number: Int!) { \
  viewer { login } \
  repository(owner: $owner, name: $name) { \
    pullRequest(number: $number) { \
      id \
      headRefOid \
      reviewThreads(first: 100) { \
        pageInfo { hasNextPage } \
        nodes { \
          id \
          isResolved \
          isOutdated \
          path \
          line \
          originalLine \
          startLine \
          originalStartLine \
          diffSide \
          startDiffSide \
          comments(first: 50) { \
            nodes { \
              id \
              body \
              createdAt \
              url \
              state \
              author { login avatarUrl } \
              pullRequestReview { id state } \
            } \
          } \
        } \
      } \
      reviews(first: 20, states: [PENDING]) { \
        nodes { \
          id \
          state \
          body \
          url \
          commit { oid } \
          author { login } \
          comments(first: 1) { totalCount } \
        } \
      } \
    } \
  } \
}";

const PR_HEAD_OID_QUERY: &str = "\
query($owner: String!, $name: String!, $number: Int!) { \
  repository(owner: $owner, name: $name) { \
    pullRequest(number: $number) { \
      headRefOid \
    } \
  } \
}";

const REPLY_THREAD_MUTATION: &str = "\
mutation($threadId: ID!, $body: String!) { \
  addPullRequestReviewThreadReply(input: { pullRequestReviewThreadId: $threadId, body: $body }) { \
    comment { id url } \
  } \
}";

const REPLY_THREAD_PENDING_MUTATION: &str = "\
mutation($threadId: ID!, $body: String!, $reviewId: ID!) { \
  addPullRequestReviewThreadReply(input: { pullRequestReviewThreadId: $threadId, body: $body, pullRequestReviewId: $reviewId }) { \
    comment { id url } \
  } \
}";

const RESOLVE_THREAD_MUTATION: &str = "\
mutation($threadId: ID!) { \
  resolveReviewThread(input: { threadId: $threadId }) { \
    thread { id isResolved } \
  } \
}";

const UNRESOLVE_THREAD_MUTATION: &str = "\
mutation($threadId: ID!) { \
  unresolveReviewThread(input: { threadId: $threadId }) { \
    thread { id isResolved } \
  } \
}";

const DELETE_PENDING_REVIEW_MUTATION: &str = "\
mutation($reviewId: ID!) { \
  deletePullRequestReview(input: { pullRequestReviewId: $reviewId }) { \
    pullRequestReview { id state } \
  } \
}";

fn validate_node_id(label: &str, value: &str) -> Result<String, CommandError> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_NODE_ID_BYTES
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '='))
    {
        return Err(format!("Invalid {label} identifier").into());
    }
    Ok(trimmed.to_string())
}

fn validate_head_oid(head_oid: &str) -> Result<String, CommandError> {
    let trimmed = head_oid.trim();
    if !matches!(trimmed.len(), 40 | 64) || !trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("Review submission needs the pull request head commit SHA".into());
    }
    Ok(trimmed.to_string())
}

fn validate_diff_side(side: &str) -> Result<&'static str, CommandError> {
    match side.trim().to_ascii_uppercase().as_str() {
        "LEFT" => Ok("LEFT"),
        "RIGHT" => Ok("RIGHT"),
        _ => Err(format!("Invalid diff side: {side}").into()),
    }
}

fn validate_verdict_event(verdict: &str) -> Result<&'static str, CommandError> {
    match verdict.trim().to_ascii_lowercase().as_str() {
        "approve" => Ok("APPROVE"),
        "comment" => Ok("COMMENT"),
        "request_changes" => Ok("REQUEST_CHANGES"),
        _ => Err(format!("Invalid review verdict: {verdict}").into()),
    }
}

fn validate_comment_path(path: &str) -> Result<String, CommandError> {
    let trimmed = path.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_PATH_BYTES
        || trimmed.contains('\0')
        || trimmed.contains('\n')
        || trimmed.contains('\r')
    {
        return Err("Invalid file path for inline review comment".into());
    }
    Ok(trimmed.to_string())
}

fn short_oid(oid: &str) -> &str {
    &oid[..oid.len().min(7)]
}

fn extract_graphql_error(value: &Value) -> Option<String> {
    let errors = value.get("errors")?.as_array()?;
    let messages: Vec<&str> = errors
        .iter()
        .filter_map(|entry| entry.get("message").and_then(Value::as_str))
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .collect();
    if messages.is_empty() {
        None
    } else {
        Some(messages.join("; "))
    }
}

/// Builds the `gh api graphql` argv for fetching a pull request's inline review
/// threads and viewer pending review in one round trip.
pub fn pr_review_state_argv(
    remote: &GitHubRepoRef,
    number: u64,
) -> Result<Vec<String>, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let mut argv = vec!["gh".to_string()];
    argv.extend(gh_graphql_args(remote, PR_REVIEW_STATE_QUERY));
    // `number` is a validated positive u64 (pure ASCII digits), safe for `-F`.
    argv.push("-F".to_string());
    argv.push(format!("number={number}"));
    Ok(argv)
}

fn pr_head_oid_argv(remote: &GitHubRepoRef, number: u64) -> Result<Vec<String>, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let mut argv = vec!["gh".to_string()];
    argv.extend(gh_graphql_args(remote, PR_HEAD_OID_QUERY));
    argv.push("-F".to_string());
    argv.push(format!("number={number}"));
    Ok(argv)
}

/// Parses the GraphQL JSON response from [`PR_REVIEW_STATE_QUERY`].
pub fn parse_pr_review_state(stdout: &str) -> Result<PullRequestReviewState, CommandError> {
    let value: Value = serde_json::from_str(stdout.trim())
        .map_err(|e| CommandError::plain(format!("Malformed GitHub GraphQL response: {e}")))?;
    if let Some(err) = extract_graphql_error(&value) {
        return Err(err.into());
    }
    let data = value
        .get("data")
        .ok_or_else(|| CommandError::plain("GitHub GraphQL response had no data"))?;
    let viewer_login = data
        .pointer("/viewer/login")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let pr = data
        .pointer("/repository/pullRequest")
        .filter(|v| !v.is_null())
        .ok_or_else(|| CommandError::plain("Pull request not found on GitHub"))?;

    let pull_request_id = pr
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let head_oid = pr
        .get("headRefOid")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let threads_truncated = pr
        .pointer("/reviewThreads/pageInfo/hasNextPage")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut threads = Vec::new();
    if let Some(nodes) = pr.pointer("/reviewThreads/nodes").and_then(Value::as_array) {
        for node in nodes {
            if node.is_null() {
                continue;
            }
            let id = node
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let path = node
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if id.is_empty() || path.is_empty() {
                continue;
            }
            let line = node
                .get("line")
                .and_then(Value::as_u64)
                .or_else(|| node.get("originalLine").and_then(Value::as_u64))
                .and_then(|n| u32::try_from(n).ok());
            let start_line = node
                .get("startLine")
                .and_then(Value::as_u64)
                .or_else(|| node.get("originalStartLine").and_then(Value::as_u64))
                .and_then(|n| u32::try_from(n).ok());
            let diff_side = node
                .get("diffSide")
                .and_then(Value::as_str)
                .unwrap_or("RIGHT")
                .to_string();
            let start_diff_side = node
                .get("startDiffSide")
                .and_then(Value::as_str)
                .map(str::to_string);
            let is_resolved = node
                .get("isResolved")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let is_outdated = node
                .get("isOutdated")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let mut comments = Vec::new();
            if let Some(comment_nodes) = node.pointer("/comments/nodes").and_then(Value::as_array) {
                for c in comment_nodes {
                    if c.is_null() {
                        continue;
                    }
                    let cid = c
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let body = c
                        .get("body")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let created_at = c
                        .get("createdAt")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let url = c
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let author = c
                        .pointer("/author/login")
                        .and_then(Value::as_str)
                        .unwrap_or("ghost")
                        .to_string();
                    let avatar_url = c
                        .pointer("/author/avatarUrl")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let review_state = c
                        .pointer("/pullRequestReview/state")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let comment_state = c.get("state").and_then(Value::as_str).unwrap_or("");
                    let is_pending = review_state.eq_ignore_ascii_case("PENDING")
                        || comment_state.eq_ignore_ascii_case("PENDING");

                    comments.push(PullRequestReviewComment {
                        id: cid,
                        author,
                        avatar_url,
                        body,
                        created_at,
                        url,
                        is_pending,
                    });
                }
            }

            threads.push(PullRequestReviewThread {
                id,
                path,
                line,
                start_line,
                diff_side,
                start_diff_side,
                is_resolved,
                is_outdated,
                comments,
            });
        }
    }

    let pending_review = pr
        .pointer("/reviews/nodes")
        .and_then(Value::as_array)
        .and_then(|nodes| {
            nodes.iter().find_map(|node| {
                if node.is_null() {
                    return None;
                }
                let state = node.get("state").and_then(Value::as_str).unwrap_or("");
                if !state.eq_ignore_ascii_case("PENDING") {
                    return None;
                }
                let author = node
                    .pointer("/author/login")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !viewer_login.is_empty()
                    && !author.is_empty()
                    && !author.eq_ignore_ascii_case(&viewer_login)
                {
                    return None;
                }
                let id = node.get("id").and_then(Value::as_str)?.to_string();
                let body = node
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let commit_oid = node
                    .pointer("/commit/oid")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let comment_count = node
                    .pointer("/comments/totalCount")
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok())
                    .unwrap_or(0);
                let url = node
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                Some(PendingPullRequestReview {
                    id,
                    body,
                    commit_oid,
                    comment_count,
                    url,
                })
            })
        });

    Ok(PullRequestReviewState {
        pull_request_id,
        head_oid,
        viewer_login,
        threads,
        threads_truncated,
        pending_review,
    })
}

/// Fetches a pull request's inline review threads and viewer pending review in
/// a single GraphQL round trip.
pub fn load_pr_review_state(
    repo_path: &str,
    number: u64,
) -> Result<PullRequestReviewState, CommandError> {
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| CommandError::plain("No GitHub remote configured"))?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let argv = pr_review_state_argv(&remote, number)?;
    let stdout = run_gh_in(repo_path, &argv)?;
    parse_pr_review_state(&stdout)
}

/// Fetches only the current `headRefOid` of the pull request to verify
/// head-commit pinning before submitting a batched review.
pub fn verify_pr_head_oid(
    repo_path: &str,
    remote: &GitHubRepoRef,
    number: u64,
    expected_head_oid: &str,
) -> Result<(), CommandError> {
    let expected = validate_head_oid(expected_head_oid)?;
    let argv = pr_head_oid_argv(remote, number)?;
    let stdout = run_gh_in(repo_path, &argv)?;
    let value: Value = serde_json::from_str(stdout.trim())
        .map_err(|e| CommandError::plain(format!("Malformed GitHub GraphQL response: {e}")))?;
    if let Some(err) = extract_graphql_error(&value) {
        return Err(err.into());
    }
    let current = value
        .pointer("/data/repository/pullRequest/headRefOid")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if current.is_empty() {
        return Err("Could not verify the current pull request head commit".into());
    }
    if !current.eq_ignore_ascii_case(&expected) {
        return Err(format!(
            "Pull request head changed from {} to {} since the diff was loaded. Refresh Files before submitting; your local draft comments have been preserved.",
            short_oid(&expected),
            short_oid(current),
        )
        .into());
    }
    Ok(())
}

/// Builds the exact `gh api graphql` argv for submitting a batched pull request
/// review (or discarding an existing viewer `PENDING` review).
///
/// All user-supplied strings are passed through `-f key=value` (raw string),
/// never `-F`. Integers and GraphQL enums are validated in Rust and embedded
/// directly in the mutation document.
pub fn submit_review_batch_argv(
    remote: &GitHubRepoRef,
    request: &ReviewBatchRequest,
) -> Result<Vec<String>, CommandError> {
    if request.number == 0 {
        return Err("Invalid pull request number".into());
    }

    if request.discard_pending {
        let review_id = request
            .pending_review_id
            .as_deref()
            .ok_or_else(|| CommandError::plain("No pending review id to discard"))?;
        let review_id = validate_node_id("pending review", review_id)?;
        let mut argv = vec![
            "gh".to_string(),
            "api".to_string(),
            "graphql".to_string(),
            "-f".to_string(),
            format!("query={DELETE_PENDING_REVIEW_MUTATION}"),
            "-f".to_string(),
            format!("reviewId={review_id}"),
        ];
        argv.extend(api_host_flags(remote));
        return Ok(argv);
    }

    let event = validate_verdict_event(&request.verdict)?;
    let head_oid = validate_head_oid(&request.head_oid)?;
    validate_gh_body("Review", &request.body)?;

    if request.comments.len() > MAX_BATCH_COMMENTS {
        return Err(format!(
            "Too many inline comments in one review batch (max {MAX_BATCH_COMMENTS})"
        )
        .into());
    }

    let has_pending = request
        .pending_review_id
        .as_deref()
        .is_some_and(|id| !id.trim().is_empty());
    let has_body = !request.body.trim().is_empty();

    if event != "APPROVE" && !has_body && request.comments.is_empty() && !has_pending {
        return Err(
            "A review that comments or requests changes needs a summary body or at least one inline comment"
                .into(),
        );
    }

    struct ValidatedComment {
        path: String,
        line: u32,
        start_line: Option<u32>,
        side: &'static str,
        start_side: Option<&'static str>,
        body: String,
    }

    let mut validated = Vec::with_capacity(request.comments.len());
    for comment in &request.comments {
        let path = validate_comment_path(&comment.path)?;
        if comment.line == 0 {
            return Err(format!("Inline comment on {path} has an invalid line number").into());
        }
        validate_gh_body("Inline review comment", &comment.body)?;
        if comment.body.trim().is_empty() {
            return Err(
                format!("Inline comment on {path}:{} cannot be empty", comment.line).into(),
            );
        }
        let side = validate_diff_side(&comment.side)?;
        let (start_line, start_side) = match comment.start_line {
            Some(sl) if sl > 0 && sl < comment.line => {
                let ss = match comment.start_side.as_deref() {
                    Some(raw) if !raw.trim().is_empty() => validate_diff_side(raw)?,
                    _ => side,
                };
                (Some(sl), Some(ss))
            }
            Some(sl) if sl == comment.line => (None, None),
            Some(_) => {
                return Err(
                    format!("Inline comment on {path} has start_line greater than line").into(),
                );
            }
            None => (None, None),
        };
        validated.push(ValidatedComment {
            path,
            line: comment.line,
            start_line,
            side,
            start_side,
            body: comment.body.clone(),
        });
    }

    let mut var_decls: Vec<String> = Vec::new();
    let mut vars: Vec<(String, String)> = Vec::new();

    if has_body {
        var_decls.push("$body: String!".to_string());
        vars.push(("body".to_string(), request.body.clone()));
    }

    let mutation = if let Some(raw_review_id) = request
        .pending_review_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        let review_id = validate_node_id("pending review", raw_review_id)?;
        var_decls.push("$reviewId: ID!".to_string());
        vars.push(("reviewId".to_string(), review_id));

        let mut ops: Vec<String> = Vec::with_capacity(validated.len() + 1);
        for (idx, c) in validated.iter().enumerate() {
            var_decls.push(format!("$path{idx}: String!"));
            var_decls.push(format!("$body{idx}: String!"));
            vars.push((format!("path{idx}"), c.path.clone()));
            vars.push((format!("body{idx}"), c.body.clone()));
            let mut fields = vec![
                "pullRequestReviewId: $reviewId".to_string(),
                format!("path: $path{idx}"),
                format!("body: $body{idx}"),
                format!("line: {}", c.line),
                format!("side: {}", c.side),
            ];
            if let (Some(sl), Some(ss)) = (c.start_line, c.start_side) {
                fields.push(format!("startLine: {sl}"));
                fields.push(format!("startSide: {ss}"));
            }
            ops.push(format!(
                "t{idx}: addPullRequestReviewThread(input: {{ {} }}) {{ thread {{ id }} }}",
                fields.join(", ")
            ));
        }

        let mut submit_fields = vec![
            "pullRequestReviewId: $reviewId".to_string(),
            format!("event: {event}"),
        ];
        if has_body {
            submit_fields.push("body: $body".to_string());
        }
        ops.push(format!(
            "submitPullRequestReview(input: {{ {} }}) {{ pullRequestReview {{ id state url }} }}",
            submit_fields.join(", ")
        ));

        format!("mutation({}) {{ {} }}", var_decls.join(", "), ops.join(" "))
    } else {
        let pr_id = validate_node_id("pull request", &request.pull_request_id)?;
        var_decls.push("$pullRequestId: ID!".to_string());
        var_decls.push("$commitOid: GitObjectID!".to_string());
        vars.push(("pullRequestId".to_string(), pr_id));
        vars.push(("commitOid".to_string(), head_oid));

        let mut input_fields = vec![
            "pullRequestId: $pullRequestId".to_string(),
            "commitOID: $commitOid".to_string(),
            format!("event: {event}"),
        ];
        if has_body {
            input_fields.push("body: $body".to_string());
        }
        if !validated.is_empty() {
            let mut thread_entries = Vec::with_capacity(validated.len());
            for (idx, c) in validated.iter().enumerate() {
                var_decls.push(format!("$path{idx}: String!"));
                var_decls.push(format!("$body{idx}: String!"));
                vars.push((format!("path{idx}"), c.path.clone()));
                vars.push((format!("body{idx}"), c.body.clone()));
                let mut fields = vec![
                    format!("path: $path{idx}"),
                    format!("body: $body{idx}"),
                    format!("line: {}", c.line),
                    format!("side: {}", c.side),
                ];
                if let (Some(sl), Some(ss)) = (c.start_line, c.start_side) {
                    fields.push(format!("startLine: {sl}"));
                    fields.push(format!("startSide: {ss}"));
                }
                thread_entries.push(format!("{{ {} }}", fields.join(", ")));
            }
            input_fields.push(format!("threads: [{}]", thread_entries.join(", ")));
        }

        format!(
            "mutation({}) {{ addPullRequestReview(input: {{ {} }}) {{ pullRequestReview {{ id state url }} }} }}",
            var_decls.join(", "),
            input_fields.join(", ")
        )
    };

    let mut argv = vec![
        "gh".to_string(),
        "api".to_string(),
        "graphql".to_string(),
        "-f".to_string(),
        format!("query={mutation}"),
    ];
    for (k, v) in vars {
        argv.push("-f".to_string());
        argv.push(format!("{k}={v}"));
    }
    argv.extend(api_host_flags(remote));
    Ok(argv)
}

/// Parses the GraphQL JSON response from [`submit_review_batch_argv`].
pub fn parse_review_batch_result(
    stdout: &str,
    submitted_comments: u32,
) -> Result<ReviewBatchResult, CommandError> {
    let value: Value = serde_json::from_str(stdout.trim())
        .map_err(|e| CommandError::plain(format!("Malformed GitHub GraphQL response: {e}")))?;
    if let Some(err) = extract_graphql_error(&value) {
        return Err(err.into());
    }
    let review = value
        .pointer("/data/addPullRequestReview/pullRequestReview")
        .or_else(|| value.pointer("/data/submitPullRequestReview/pullRequestReview"))
        .or_else(|| value.pointer("/data/deletePullRequestReview/pullRequestReview"))
        .filter(|v| !v.is_null())
        .ok_or_else(|| {
            CommandError::plain("GitHub did not return a pull request review payload")
        })?;
    Ok(ReviewBatchResult {
        review_id: review
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        state: review
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        url: review
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        submitted_comments,
    })
}

/// Executes an approved [`submit_review_batch_argv`] line via [`run_gh_in`].
pub fn run_submit_review_batch(
    repo_path: &str,
    argv: &[String],
    submitted_comments: u32,
) -> Result<ReviewBatchResult, CommandError> {
    if argv.first().map(String::as_str) != Some("gh")
        || argv.get(1).map(String::as_str) != Some("api")
        || argv.get(2).map(String::as_str) != Some("graphql")
    {
        return Err("Not a GitHub GraphQL command".into());
    }
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let stdout = run_gh_in(repo_path, argv)?;
    parse_review_batch_result(&stdout, submitted_comments)
}

/// Builds the exact `gh api graphql` argv for replying to an existing review thread.
pub fn reply_thread_argv(
    remote: &GitHubRepoRef,
    thread_id: &str,
    body: &str,
    pending_review_id: Option<&str>,
) -> Result<Vec<String>, CommandError> {
    let thread_id = validate_node_id("review thread", thread_id)?;
    validate_gh_body("Thread reply", body)?;
    if body.trim().is_empty() {
        return Err("Reply text cannot be empty".into());
    }
    let mut argv = vec!["gh".to_string(), "api".to_string(), "graphql".to_string()];
    if let Some(raw_review_id) = pending_review_id.filter(|s| !s.trim().is_empty()) {
        let review_id = validate_node_id("pending review", raw_review_id)?;
        argv.extend([
            "-f".to_string(),
            format!("query={REPLY_THREAD_PENDING_MUTATION}"),
            "-f".to_string(),
            format!("threadId={thread_id}"),
            "-f".to_string(),
            format!("body={body}"),
            "-f".to_string(),
            format!("reviewId={review_id}"),
        ]);
    } else {
        argv.extend([
            "-f".to_string(),
            format!("query={REPLY_THREAD_MUTATION}"),
            "-f".to_string(),
            format!("threadId={thread_id}"),
            "-f".to_string(),
            format!("body={body}"),
        ]);
    }
    argv.extend(api_host_flags(remote));
    Ok(argv)
}

/// Parses the GraphQL JSON response from [`reply_thread_argv`].
pub fn parse_reply_thread_result(stdout: &str) -> Result<ThreadReplyResult, CommandError> {
    let value: Value = serde_json::from_str(stdout.trim())
        .map_err(|e| CommandError::plain(format!("Malformed GitHub GraphQL response: {e}")))?;
    if let Some(err) = extract_graphql_error(&value) {
        return Err(err.into());
    }
    let comment = value
        .pointer("/data/addPullRequestReviewThreadReply/comment")
        .filter(|v| !v.is_null())
        .ok_or_else(|| CommandError::plain("GitHub did not return the created reply comment"))?;
    Ok(ThreadReplyResult {
        comment_id: comment
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        url: comment
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    })
}

/// Executes an approved [`reply_thread_argv`] line via [`run_gh_in`].
pub fn run_reply_thread(
    repo_path: &str,
    argv: &[String],
) -> Result<ThreadReplyResult, CommandError> {
    if argv.first().map(String::as_str) != Some("gh")
        || argv.get(1).map(String::as_str) != Some("api")
        || argv.get(2).map(String::as_str) != Some("graphql")
    {
        return Err("Not a GitHub GraphQL command".into());
    }
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let stdout = run_gh_in(repo_path, argv)?;
    parse_reply_thread_result(&stdout)
}

/// Builds the exact `gh api graphql` argv for resolving or unresolving a thread.
pub fn resolve_thread_argv(
    remote: &GitHubRepoRef,
    thread_id: &str,
    resolved: bool,
) -> Result<Vec<String>, CommandError> {
    let thread_id = validate_node_id("review thread", thread_id)?;
    let mutation = if resolved {
        RESOLVE_THREAD_MUTATION
    } else {
        UNRESOLVE_THREAD_MUTATION
    };
    let mut argv = vec![
        "gh".to_string(),
        "api".to_string(),
        "graphql".to_string(),
        "-f".to_string(),
        format!("query={mutation}"),
        "-f".to_string(),
        format!("threadId={thread_id}"),
    ];
    argv.extend(api_host_flags(remote));
    Ok(argv)
}

/// Parses the GraphQL JSON response from [`resolve_thread_argv`].
pub fn parse_resolve_thread_result(stdout: &str) -> Result<ThreadResolveResult, CommandError> {
    let value: Value = serde_json::from_str(stdout.trim())
        .map_err(|e| CommandError::plain(format!("Malformed GitHub GraphQL response: {e}")))?;
    if let Some(err) = extract_graphql_error(&value) {
        return Err(err.into());
    }
    let thread = value
        .pointer("/data/resolveReviewThread/thread")
        .or_else(|| value.pointer("/data/unresolveReviewThread/thread"))
        .filter(|v| !v.is_null())
        .ok_or_else(|| CommandError::plain("GitHub did not return the updated review thread"))?;
    Ok(ThreadResolveResult {
        thread_id: thread
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        is_resolved: thread
            .get("isResolved")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

/// Executes an approved [`resolve_thread_argv`] line via [`run_gh_in`].
pub fn run_resolve_thread(
    repo_path: &str,
    argv: &[String],
) -> Result<ThreadResolveResult, CommandError> {
    if argv.first().map(String::as_str) != Some("gh")
        || argv.get(1).map(String::as_str) != Some("api")
        || argv.get(2).map(String::as_str) != Some("graphql")
    {
        return Err("Not a GitHub GraphQL command".into());
    }
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let stdout = run_gh_in(repo_path, argv)?;
    parse_resolve_thread_result(&stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn github_remote() -> GitHubRepoRef {
        GitHubRepoRef {
            host: "github.com".into(),
            owner: "bharathvbcr".into(),
            name: "GitPulse".into(),
        }
    }

    fn enterprise_remote() -> GitHubRepoRef {
        GitHubRepoRef {
            host: "git.corp.example".into(),
            owner: "acme".into(),
            name: "app".into(),
        }
    }

    #[test]
    fn review_state_argv_includes_owner_name_number_and_enterprise_host() {
        let argv = pr_review_state_argv(&enterprise_remote(), 1884).expect("argv");
        assert_eq!(argv[0], "gh");
        assert_eq!(argv[1], "api");
        assert_eq!(argv[2], "graphql");
        assert!(argv.contains(&"owner=acme".to_string()));
        assert!(argv.contains(&"name=app".to_string()));
        assert!(argv.contains(&"number=1884".to_string()));
        assert!(argv.contains(&"--hostname".to_string()));
        assert!(argv.contains(&"git.corp.example".to_string()));
    }

    #[test]
    fn review_state_argv_rejects_zero_pr_number() {
        assert!(pr_review_state_argv(&github_remote(), 0).is_err());
    }

    #[test]
    fn parses_review_threads_and_viewer_pending_review_in_one_payload() {
        let payload = serde_json::json!({
            "data": {
                "viewer": { "login": "bharathvbcr" },
                "repository": {
                    "pullRequest": {
                        "id": "PR_kwDO1234",
                        "headRefOid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                        "reviewThreads": {
                            "pageInfo": { "hasNextPage": false },
                            "nodes": [
                                {
                                    "id": "PRRT_1",
                                    "isResolved": false,
                                    "isOutdated": false,
                                    "path": "src/lib/github/prActions.ts",
                                    "line": 120,
                                    "startLine": 115,
                                    "diffSide": "RIGHT",
                                    "startDiffSide": "RIGHT",
                                    "comments": {
                                        "nodes": [
                                            {
                                                "id": "PRRC_1",
                                                "body": "Please guard empty input.",
                                                "createdAt": "2026-12-15T00:00:00Z",
                                                "url": "https://github.com/bharathvbcr/GitPulse/pull/1884#discussion_r1",
                                                "state": "SUBMITTED",
                                                "author": { "login": "coderabbitai", "avatarUrl": "https://avatars/1" },
                                                "pullRequestReview": { "id": "PRR_1", "state": "COMMENTED" }
                                            }
                                        ]
                                    }
                                },
                                {
                                    "id": "PRRT_2",
                                    "isResolved": true,
                                    "isOutdated": true,
                                    "path": "src-tauri/src/github/mod.rs",
                                    "line": null,
                                    "originalLine": 42,
                                    "startLine": null,
                                    "originalStartLine": null,
                                    "diffSide": "LEFT",
                                    "startDiffSide": null,
                                    "comments": {
                                        "nodes": [
                                            {
                                                "id": "PRRC_2",
                                                "body": "Draft note from web.",
                                                "createdAt": "2026-12-15T01:00:00Z",
                                                "url": "https://github.com/bharathvbcr/GitPulse/pull/1884#discussion_r2",
                                                "state": "PENDING",
                                                "author": { "login": "bharathvbcr", "avatarUrl": "" },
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
                                    "state": "PENDING",
                                    "body": "WIP review",
                                    "url": "https://github.com/bharathvbcr/GitPulse/pull/1884#pullrequestreview-9",
                                    "commit": { "oid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" },
                                    "author": { "login": "bharathvbcr" },
                                    "comments": { "totalCount": 1 }
                                }
                            ]
                        }
                    }
                }
            }
        });

        let state = parse_pr_review_state(&payload.to_string()).expect("parse state");
        assert_eq!(state.pull_request_id, "PR_kwDO1234");
        assert_eq!(state.head_oid, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        assert_eq!(state.viewer_login, "bharathvbcr");
        assert!(!state.threads_truncated);
        assert_eq!(state.threads.len(), 2);

        assert_eq!(state.threads[0].line, Some(120));
        assert_eq!(state.threads[0].start_line, Some(115));
        assert_eq!(state.threads[0].diff_side, "RIGHT");
        assert!(!state.threads[0].is_resolved);
        assert!(!state.threads[0].comments[0].is_pending);

        assert_eq!(state.threads[1].line, Some(42));
        assert!(state.threads[1].is_resolved);
        assert!(state.threads[1].is_outdated);
        assert!(state.threads[1].comments[0].is_pending);

        let pending = state.pending_review.expect("pending review");
        assert_eq!(pending.id, "PRR_PENDING");
        assert_eq!(pending.comment_count, 1);
        assert_eq!(pending.body, "WIP review");
    }

    #[test]
    fn submit_review_batch_argv_uses_raw_f_flags_for_all_user_strings_and_pins_commit() {
        let req = ReviewBatchRequest {
            number: 1884,
            pull_request_id: "PR_kwDO1234".into(),
            head_oid: "a".repeat(40),
            verdict: "request_changes".into(),
            body: "@etc/passwd summary".into(),
            comments: vec![
                DraftReviewCommentInput {
                    path: "src/a.ts".into(),
                    line: 20,
                    start_line: Some(15),
                    side: "RIGHT".into(),
                    start_side: Some("RIGHT".into()),
                    body: "@secret line comment".into(),
                },
                DraftReviewCommentInput {
                    path: "src/b.ts".into(),
                    line: 8,
                    start_line: None,
                    side: "LEFT".into(),
                    start_side: None,
                    body: "Removed line note".into(),
                },
            ],
            pending_review_id: None,
            discard_pending: false,
        };

        let argv = submit_review_batch_argv(&github_remote(), &req).expect("argv");
        assert_eq!(&argv[..3], ["gh", "api", "graphql"]);
        // Never uses -F so @file in user comments cannot read local files.
        assert!(!argv.iter().any(|arg| arg == "-F"));
        let query_arg = argv
            .iter()
            .find(|a| a.starts_with("query="))
            .expect("query arg");
        assert!(query_arg.contains("addPullRequestReview"));
        assert!(query_arg.contains("commitOID: $commitOid"));
        assert!(query_arg.contains("event: REQUEST_CHANGES"));
        assert!(query_arg.contains("startLine: 15"));
        assert!(query_arg.contains("startSide: RIGHT"));
        assert!(query_arg.contains("line: 8"));
        assert!(query_arg.contains("side: LEFT"));
        assert!(argv.contains(&"body=@etc/passwd summary".to_string()));
        assert!(argv.contains(&"body0=@secret line comment".to_string()));
        assert!(argv.contains(&format!("commitOid={}", "a".repeat(40))));
    }

    #[test]
    fn submit_review_batch_argv_reconciles_existing_pending_review_and_adds_new_drafts() {
        let req = ReviewBatchRequest {
            number: 1880,
            pull_request_id: "PR_kwDO5678".into(),
            head_oid: "b".repeat(40),
            verdict: "comment".into(),
            body: "Final thoughts".into(),
            comments: vec![DraftReviewCommentInput {
                path: "src/main.rs".into(),
                line: 42,
                start_line: None,
                side: "RIGHT".into(),
                start_side: None,
                body: "One more draft".into(),
            }],
            pending_review_id: Some("PRR_PENDING_1".into()),
            discard_pending: false,
        };

        let argv = submit_review_batch_argv(&github_remote(), &req).expect("argv");
        let query_arg = argv
            .iter()
            .find(|a| a.starts_with("query="))
            .expect("query arg");
        assert!(query_arg.contains("t0: addPullRequestReviewThread"));
        assert!(query_arg.contains("submitPullRequestReview"));
        assert!(query_arg.contains("event: COMMENT"));
        assert!(argv.contains(&"reviewId=PRR_PENDING_1".to_string()));
    }

    #[test]
    fn submit_review_batch_argv_discards_pending_review() {
        let req = ReviewBatchRequest {
            number: 1880,
            pull_request_id: "PR_kwDO5678".into(),
            head_oid: "b".repeat(40),
            verdict: "comment".into(),
            body: String::new(),
            comments: Vec::new(),
            pending_review_id: Some("PRR_PENDING_1".into()),
            discard_pending: true,
        };
        let argv = submit_review_batch_argv(&github_remote(), &req).expect("argv");
        let query_arg = argv
            .iter()
            .find(|a| a.starts_with("query="))
            .expect("query arg");
        assert!(query_arg.contains("deletePullRequestReview"));
        assert!(argv.contains(&"reviewId=PRR_PENDING_1".to_string()));
    }

    #[test]
    fn submit_review_batch_rejects_invalid_head_oid_or_empty_comment_review() {
        let bad_oid = ReviewBatchRequest {
            number: 1,
            pull_request_id: "PR_1".into(),
            head_oid: "not-a-sha".into(),
            verdict: "approve".into(),
            body: String::new(),
            comments: Vec::new(),
            pending_review_id: None,
            discard_pending: false,
        };
        assert!(submit_review_batch_argv(&github_remote(), &bad_oid).is_err());

        let empty_request_changes = ReviewBatchRequest {
            number: 1,
            pull_request_id: "PR_1".into(),
            head_oid: "c".repeat(40),
            verdict: "request_changes".into(),
            body: "   ".into(),
            comments: Vec::new(),
            pending_review_id: None,
            discard_pending: false,
        };
        assert!(submit_review_batch_argv(&github_remote(), &empty_request_changes).is_err());
    }

    #[test]
    fn reply_and_resolve_thread_argv_and_parsers_work() {
        let reply_argv =
            reply_thread_argv(&enterprise_remote(), "PRRT_99", "Done in next commit", None)
                .expect("reply argv");
        assert_eq!(&reply_argv[..3], ["gh", "api", "graphql"]);
        assert!(reply_argv.contains(&"threadId=PRRT_99".to_string()));
        assert!(reply_argv.contains(&"body=Done in next commit".to_string()));
        assert!(reply_argv.contains(&"--hostname".to_string()));

        let reply_parsed = parse_reply_thread_result(
            r#"{"data":{"addPullRequestReviewThreadReply":{"comment":{"id":"PRRC_5","url":"https://github.com/x"}}}}"#,
        )
        .expect("parse reply");
        assert_eq!(reply_parsed.comment_id, "PRRC_5");

        let resolve_argv =
            resolve_thread_argv(&github_remote(), "PRRT_99", true).expect("resolve argv");
        assert!(resolve_argv
            .iter()
            .any(|a| a.contains("resolveReviewThread")));
        let unresolve_argv =
            resolve_thread_argv(&github_remote(), "PRRT_99", false).expect("unresolve argv");
        assert!(unresolve_argv
            .iter()
            .any(|a| a.contains("unresolveReviewThread")));

        let resolved = parse_resolve_thread_result(
            r#"{"data":{"resolveReviewThread":{"thread":{"id":"PRRT_99","isResolved":true}}}}"#,
        )
        .expect("parse resolve");
        assert!(resolved.is_resolved);
    }
}
