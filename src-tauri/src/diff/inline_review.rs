//! GitHub pull-request inline review threads, resolution mutations, and batched
//! pending review submission via `gh api`.
//!
//! Fetches line-level PR review threads with resolved/outdated state using
//! GitHub's GraphQL `reviewThreads` query (falling back to REST
//! `pulls/{number}/comments` if GraphQL fails), builds policy-gated `gh api`
//! argvs for posting new inline review comments or replies, resolving or
//! unresolving GraphQL review threads, and submitting batched reviews with
//! `gh api --input -`.

use crate::github::actions::{run_gh_in, run_gh_in_with_stdin};
use crate::github::{
    api_host_flags, discover_github_remote, gh_graphql_args, gh_unavailable_reason, probe_gh_cli,
    GitHubRepoRef,
};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const MAX_REVIEW_COMMENT_BYTES: usize = 32 * 1024;
const MAX_REVIEW_PATH_BYTES: usize = 1024;
const MAX_THREAD_ID_BYTES: usize = 256;
const MAX_BATCHED_COMMENTS: usize = 200;

/// One comment inside a pull request inline review thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrReviewComment {
    pub id: u64,
    pub author: String,
    pub body: String,
    pub created_at: String,
    pub html_url: String,
    pub in_reply_to_id: Option<u64>,
}

/// One anchored inline review thread on a pull request file diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrReviewThread {
    pub id: String,
    pub path: String,
    pub line: Option<u64>,
    pub original_line: Option<u64>,
    /// `"LEFT"` or `"RIGHT"`.
    pub side: String,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub comments: Vec<PrReviewComment>,
}

/// Complete inline review thread report for a pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrReviewThreadsReport {
    pub number: u64,
    pub available: bool,
    pub threads: Vec<PrReviewThread>,
    pub resolved_count: usize,
    pub unresolved_count: usize,
    pub error: Option<String>,
}

/// Request payload for posting a line-level PR review comment or reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrInlineCommentInput {
    pub number: u64,
    pub path: String,
    pub line: u64,
    /// `"LEFT"` or `"RIGHT"` (defaults to `"RIGHT"` when empty).
    pub side: String,
    pub body: String,
    pub commit_id: Option<String>,
    pub in_reply_to_id: Option<u64>,
}

/// Outcome of resolving or unresolving a GitHub GraphQL review thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrThreadResolutionResult {
    pub thread_id: String,
    pub is_resolved: bool,
}

/// One inline comment included in a batched GitHub pull request review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrBatchedReviewComment {
    pub path: String,
    pub line: u64,
    /// `"LEFT"` or `"RIGHT"` (defaults to `"RIGHT"` when empty).
    pub side: String,
    pub body: String,
}

/// Request payload for publishing a batched GitHub pull request review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrBatchedReviewInput {
    pub number: u64,
    pub commit_id: String,
    /// `"approve"`, `"request_changes"`, `"comment"` (or uppercase GitHub equivalents).
    pub event: String,
    #[serde(default)]
    pub body: String,
    pub comments: Vec<PrBatchedReviewComment>,
}

/// Summary returned after GitHub accepts a batched pull request review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrReviewSubmitted {
    pub id: u64,
    pub state: String,
    pub html_url: String,
    pub comment_count: usize,
}

const PR_REVIEW_THREADS_QUERY: &str = r#"query($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      reviewThreads(first: 100) {
        nodes {
          id
          path
          line
          originalLine
          diffSide
          isResolved
          isOutdated
          comments(first: 50) {
            nodes {
              databaseId
              body
              createdAt
              url
              author { login }
              replyTo { databaseId }
            }
          }
        }
      }
    }
  }
}"#;

const RESOLVE_REVIEW_THREAD_MUTATION: &str = r#"mutation($threadId: ID!) {
  resolveReviewThread(input: { threadId: $threadId }) {
    thread {
      id
      isResolved
    }
  }
}"#;

const UNRESOLVE_REVIEW_THREAD_MUTATION: &str = r#"mutation($threadId: ID!) {
  unresolveReviewThread(input: { threadId: $threadId }) {
    thread {
      id
      isResolved
    }
  }
}"#;

#[derive(Debug, Deserialize)]
struct GqlResponse {
    data: Option<GqlData>,
}
#[derive(Debug, Deserialize)]
struct GqlData {
    repository: Option<GqlRepo>,
}
#[derive(Debug, Deserialize)]
struct GqlRepo {
    #[serde(rename = "pullRequest")]
    pull_request: Option<GqlPr>,
}
#[derive(Debug, Deserialize)]
struct GqlPr {
    #[serde(rename = "reviewThreads")]
    review_threads: Option<GqlThreadConn>,
}
#[derive(Debug, Deserialize)]
struct GqlThreadConn {
    #[serde(default)]
    nodes: Vec<GqlThread>,
}
#[derive(Debug, Deserialize)]
struct GqlThread {
    id: String,
    #[serde(default)]
    path: String,
    line: Option<u64>,
    #[serde(rename = "originalLine")]
    original_line: Option<u64>,
    #[serde(rename = "diffSide", default)]
    diff_side: Option<String>,
    #[serde(rename = "isResolved", default)]
    is_resolved: bool,
    #[serde(rename = "isOutdated", default)]
    is_outdated: bool,
    comments: Option<GqlCommentConn>,
}
#[derive(Debug, Deserialize)]
struct GqlCommentConn {
    #[serde(default)]
    nodes: Vec<GqlComment>,
}
#[derive(Debug, Deserialize)]
struct GqlComment {
    #[serde(rename = "databaseId", default)]
    database_id: Option<u64>,
    #[serde(default)]
    body: String,
    #[serde(rename = "createdAt", default)]
    created_at: String,
    #[serde(default)]
    url: String,
    author: Option<GqlAuthor>,
    #[serde(rename = "replyTo")]
    reply_to: Option<GqlReplyRef>,
}
#[derive(Debug, Deserialize)]
struct GqlAuthor {
    login: String,
}
#[derive(Debug, Deserialize)]
struct GqlReplyRef {
    #[serde(rename = "databaseId")]
    database_id: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct GqlErrorEntry {
    message: String,
}

#[derive(Debug, Deserialize)]
struct GqlThreadResolutionResponse {
    data: Option<GqlThreadResolutionData>,
    #[serde(default)]
    errors: Vec<GqlErrorEntry>,
}

#[derive(Debug, Deserialize)]
struct GqlThreadResolutionData {
    #[serde(rename = "resolveReviewThread")]
    resolve_review_thread: Option<GqlThreadResolutionPayload>,
    #[serde(rename = "unresolveReviewThread")]
    unresolve_review_thread: Option<GqlThreadResolutionPayload>,
}

#[derive(Debug, Deserialize)]
struct GqlThreadResolutionPayload {
    thread: Option<GqlResolvedThread>,
}

#[derive(Debug, Deserialize)]
struct GqlResolvedThread {
    id: String,
    #[serde(rename = "isResolved")]
    is_resolved: bool,
}

/// Parses GitHub GraphQL `reviewThreads` JSON into a normalized report.
pub fn parse_pr_review_threads_graphql(
    number: u64,
    stdout: &str,
) -> Result<PrReviewThreadsReport, String> {
    let parsed: GqlResponse = serde_json::from_str(stdout)
        .map_err(|e| format!("GitHub returned invalid review thread data: {e}"))?;
    let nodes = parsed
        .data
        .and_then(|d| d.repository)
        .and_then(|r| r.pull_request)
        .and_then(|p| p.review_threads)
        .map(|c| c.nodes)
        .ok_or_else(|| "GitHub response omitted pullRequest.reviewThreads".to_string())?;

    let mut threads = Vec::with_capacity(nodes.len());
    for node in nodes {
        let comments: Vec<PrReviewComment> = node
            .comments
            .map(|c| c.nodes)
            .unwrap_or_default()
            .into_iter()
            .map(|c| PrReviewComment {
                id: c.database_id.unwrap_or(0),
                author: c
                    .author
                    .map(|a| a.login)
                    .unwrap_or_else(|| "ghost".to_string()),
                body: c.body,
                created_at: c.created_at,
                html_url: c.url,
                in_reply_to_id: c.reply_to.and_then(|r| r.database_id),
            })
            .collect();
        if comments.is_empty() {
            continue;
        }
        threads.push(PrReviewThread {
            id: node.id,
            path: node.path,
            line: node.line,
            original_line: node.original_line,
            side: node
                .diff_side
                .filter(|s| s == "LEFT" || s == "RIGHT")
                .unwrap_or_else(|| "RIGHT".to_string()),
            is_resolved: node.is_resolved,
            is_outdated: node.is_outdated,
            comments,
        });
    }

    let resolved_count = threads.iter().filter(|t| t.is_resolved).count();
    let unresolved_count = threads.len().saturating_sub(resolved_count);
    Ok(PrReviewThreadsReport {
        number,
        available: true,
        threads,
        resolved_count,
        unresolved_count,
        error: None,
    })
}

#[derive(Debug, Deserialize)]
struct RestReviewComment {
    id: u64,
    #[serde(default)]
    path: String,
    line: Option<u64>,
    original_line: Option<u64>,
    #[serde(default)]
    side: Option<String>,
    #[serde(default)]
    body: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    html_url: String,
    in_reply_to_id: Option<u64>,
    user: Option<GqlAuthor>,
}

#[derive(Debug, Deserialize)]
struct RestSubmittedReview {
    #[serde(default)]
    id: u64,
    #[serde(default)]
    state: String,
    #[serde(default)]
    html_url: String,
}

#[derive(Debug, Serialize)]
struct RestBatchedReviewPayload<'a> {
    commit_id: &'a str,
    event: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<&'a str>,
    comments: Vec<RestBatchedReviewComment<'a>>,
}

#[derive(Debug, Serialize)]
struct RestBatchedReviewComment<'a> {
    path: &'a str,
    line: u64,
    side: &'a str,
    body: &'a str,
}

/// Parses GitHub REST `pulls/{number}/comments` JSON and groups replies into threads.
pub fn parse_pr_review_comments_rest(
    number: u64,
    stdout: &str,
) -> Result<PrReviewThreadsReport, String> {
    let rows: Vec<RestReviewComment> = serde_json::from_str(stdout)
        .map_err(|e| format!("GitHub returned invalid REST review comments: {e}"))?;
    let mut by_root: BTreeMap<u64, PrReviewThread> = BTreeMap::new();
    for row in rows {
        let root_id = row.in_reply_to_id.unwrap_or(row.id);
        let comment = PrReviewComment {
            id: row.id,
            author: row
                .user
                .map(|u| u.login)
                .unwrap_or_else(|| "ghost".to_string()),
            body: row.body,
            created_at: row.created_at,
            html_url: row.html_url,
            in_reply_to_id: row.in_reply_to_id,
        };
        let entry = by_root.entry(root_id).or_insert_with(|| PrReviewThread {
            id: format!("rest-{root_id}"),
            path: row.path.clone(),
            line: row.line,
            original_line: row.original_line,
            side: row
                .side
                .clone()
                .filter(|s| s == "LEFT" || s == "RIGHT")
                .unwrap_or_else(|| "RIGHT".to_string()),
            is_resolved: false,
            is_outdated: row.line.is_none() && row.original_line.is_some(),
            comments: Vec::new(),
        });
        entry.comments.push(comment);
    }
    let threads: Vec<PrReviewThread> = by_root.into_values().collect();
    let unresolved_count = threads.len();
    Ok(PrReviewThreadsReport {
        number,
        available: true,
        threads,
        resolved_count: 0,
        unresolved_count,
        error: None,
    })
}

/// Fetches inline review threads for PR `number`. Degrades honestly when `gh`
/// or the remote is unavailable rather than claiming zero comments.
pub fn fetch_pr_review_threads(repo_path: &str, number: u64) -> PrReviewThreadsReport {
    let unavailable = |reason: String| PrReviewThreadsReport {
        number,
        available: false,
        threads: Vec::new(),
        resolved_count: 0,
        unresolved_count: 0,
        error: Some(reason),
    };
    if number == 0 {
        return unavailable("Invalid pull request number".into());
    }
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return unavailable(reason);
    }
    let remote = match discover_github_remote(repo_path) {
        Ok(Some(r)) => r,
        Ok(None) => return unavailable("No GitHub remote configured".into()),
        Err(e) => return unavailable(e.into_message()),
    };

    // Primary: GraphQL reviewThreads (includes isResolved and isOutdated).
    let mut gql_args = vec!["gh".to_string()];
    gql_args.extend(gh_graphql_args(&remote, PR_REVIEW_THREADS_QUERY));
    gql_args.push("-F".to_string());
    gql_args.push(format!("number={number}"));

    if let Ok(stdout) = run_gh_in(repo_path, &gql_args) {
        if let Ok(report) = parse_pr_review_threads_graphql(number, &stdout) {
            return report;
        }
    }

    // Fallback: REST pulls/{number}/comments.
    let endpoint = format!(
        "repos/{}/{}/pulls/{number}/comments",
        remote.owner, remote.name
    );
    let mut rest_args = vec!["gh".to_string(), "api".to_string(), endpoint];
    rest_args.extend(api_host_flags(&remote));

    match run_gh_in(repo_path, &rest_args) {
        Ok(stdout) => match parse_pr_review_comments_rest(number, &stdout) {
            Ok(report) => report,
            Err(e) => unavailable(e),
        },
        Err(e) => unavailable(e.into_message()),
    }
}

fn validate_commit_sha(raw: &str) -> Result<&str, CommandError> {
    let sha = raw.trim();
    if sha.is_empty()
        || sha.contains('\0')
        || !sha.chars().all(|c| c.is_ascii_hexdigit())
        || sha.len() < 7
        || sha.len() > 64
    {
        return Err("Invalid commit id for pull request comment".into());
    }
    Ok(sha)
}

fn validate_diff_path(raw: &str) -> Result<&str, CommandError> {
    let path = raw.trim();
    if path.is_empty()
        || path.len() > MAX_REVIEW_PATH_BYTES
        || path.contains('\0')
        || path.starts_with('-')
    {
        return Err("File path is required for a line comment".into());
    }
    Ok(path)
}

fn normalize_diff_side(raw: &str) -> Result<&'static str, CommandError> {
    if raw.eq_ignore_ascii_case("LEFT") {
        Ok("LEFT")
    } else if raw.is_empty() || raw.eq_ignore_ascii_case("RIGHT") {
        Ok("RIGHT")
    } else {
        Err("Side must be LEFT or RIGHT".into())
    }
}

/// Validates a GitHub GraphQL review thread node ID before constructing a
/// `resolveReviewThread` / `unresolveReviewThread` mutation. Rejects synthetic
/// `rest-*` fallback IDs, NUL bytes, leading dashes, and unexpected characters.
pub fn validate_graphql_thread_id(raw: &str) -> Result<&str, CommandError> {
    let id = raw.trim();
    if id.is_empty()
        || id.len() > MAX_THREAD_ID_BYTES
        || id.contains('\0')
        || id.starts_with('-')
        || id.starts_with("rest-")
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '=' | '+' | '/'))
    {
        return Err("Invalid GitHub GraphQL review thread id".into());
    }
    Ok(id)
}

/// Validates an inline PR comment input and constructs the exact `gh api` argv
/// both Manvi's command gate judges and [`post_pr_review_comment`] executes.
pub fn build_pr_review_comment_argv(
    remote: &GitHubRepoRef,
    input: &PrInlineCommentInput,
) -> Result<Vec<String>, CommandError> {
    if input.number == 0 {
        return Err("Invalid pull request number".into());
    }
    let body = input.body.trim();
    if body.is_empty() {
        return Err("Comment text is required".into());
    }
    if body.len() > MAX_REVIEW_COMMENT_BYTES || body.contains('\0') {
        return Err("Comment text is invalid or exceeds size limit".into());
    }
    let path = if input.in_reply_to_id.is_none() {
        let p = validate_diff_path(&input.path)?;
        if input.line == 0 {
            return Err("Line number must be at least 1".into());
        }
        p
    } else {
        input.path.trim()
    };
    let side = normalize_diff_side(&input.side)?;

    let mut args = vec![
        "gh".to_string(),
        "api".to_string(),
        "-X".to_string(),
        "POST".to_string(),
    ];
    if let Some(reply_id) = input.in_reply_to_id {
        if reply_id == 0 {
            return Err("Invalid reply comment id".into());
        }
        args.push(format!(
            "repos/{}/{}/pulls/{}/comments/{reply_id}/replies",
            remote.owner, remote.name, input.number
        ));
        args.push("-f".to_string());
        args.push(format!("body={body}"));
    } else {
        let commit_raw = input
            .commit_id
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .ok_or("Pull request head commit id is required to anchor an inline comment")?;
        let commit_id = validate_commit_sha(commit_raw)?;
        args.push(format!(
            "repos/{}/{}/pulls/{}/comments",
            remote.owner, remote.name, input.number
        ));
        args.push("-f".to_string());
        args.push(format!("body={body}"));
        args.push("-f".to_string());
        args.push(format!("commit_id={commit_id}"));
        args.push("-f".to_string());
        args.push(format!("path={path}"));
        args.push("-F".to_string());
        args.push(format!("line={}", input.line));
        args.push("-f".to_string());
        args.push(format!("side={side}"));
    }

    args.extend(api_host_flags(remote));
    Ok(args)
}

/// Executes a pre-built, policy-judged `gh api` argv and parses the created comment.
pub fn post_pr_review_comment(
    repo_path: &str,
    argv: &[String],
) -> Result<PrReviewComment, CommandError> {
    if argv.first().map(String::as_str) != Some("gh")
        || argv.get(1).map(String::as_str) != Some("api")
    {
        return Err("Refused unexpected review comment command".into());
    }
    let stdout = run_gh_in(repo_path, argv)?;
    let created: RestReviewComment = serde_json::from_str(&stdout)
        .map_err(|e| format!("GitHub returned unexpected comment response: {e}"))?;
    Ok(PrReviewComment {
        id: created.id,
        author: created
            .user
            .map(|u| u.login)
            .unwrap_or_else(|| "you".to_string()),
        body: created.body,
        created_at: created.created_at,
        html_url: created.html_url,
        in_reply_to_id: created.in_reply_to_id,
    })
}

/// Constructs the exact `gh api graphql` argv for resolving or unresolving a
/// GitHub review thread, shared by Manvi's command gate and [`set_pr_thread_resolved`].
pub fn build_pr_thread_resolution_argv(
    remote: &GitHubRepoRef,
    thread_id: &str,
    resolved: bool,
) -> Result<Vec<String>, CommandError> {
    let valid_id = validate_graphql_thread_id(thread_id)?;
    let mutation = if resolved {
        RESOLVE_REVIEW_THREAD_MUTATION
    } else {
        UNRESOLVE_REVIEW_THREAD_MUTATION
    };
    let mut args = vec![
        "gh".to_string(),
        "api".to_string(),
        "graphql".to_string(),
        "-f".to_string(),
        format!("query={mutation}"),
        "-f".to_string(),
        format!("threadId={valid_id}"),
    ];
    args.extend(api_host_flags(remote));
    Ok(args)
}

/// Parses the GraphQL response from `resolveReviewThread` or `unresolveReviewThread`.
pub fn parse_pr_thread_resolution_graphql(
    stdout: &str,
    resolved: bool,
) -> Result<PrThreadResolutionResult, CommandError> {
    let parsed: GqlThreadResolutionResponse = serde_json::from_str(stdout)
        .map_err(|e| format!("GitHub returned invalid thread resolution data: {e}"))?;
    let thread = parsed.data.and_then(|d| {
        if resolved {
            d.resolve_review_thread.and_then(|p| p.thread)
        } else {
            d.unresolve_review_thread.and_then(|p| p.thread)
        }
    });
    match thread {
        Some(t) => Ok(PrThreadResolutionResult {
            thread_id: t.id,
            is_resolved: t.is_resolved,
        }),
        None => {
            if let Some(first_err) = parsed.errors.first() {
                Err(first_err.message.clone().into())
            } else {
                Err("GitHub response omitted updated review thread state".into())
            }
        }
    }
}

/// Executes a pre-built, policy-judged GraphQL resolution mutation argv.
pub fn set_pr_thread_resolved(
    repo_path: &str,
    argv: &[String],
    resolved: bool,
) -> Result<PrThreadResolutionResult, CommandError> {
    if argv.first().map(String::as_str) != Some("gh")
        || argv.get(1).map(String::as_str) != Some("api")
        || argv.get(2).map(String::as_str) != Some("graphql")
    {
        return Err("Refused unexpected thread resolution command".into());
    }
    let stdout = run_gh_in(repo_path, argv)?;
    parse_pr_thread_resolution_graphql(&stdout, resolved)
}

fn normalize_review_event(raw: &str) -> Result<&'static str, CommandError> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "APPROVE" => Ok("APPROVE"),
        "REQUEST_CHANGES" => Ok("REQUEST_CHANGES"),
        "COMMENT" => Ok("COMMENT"),
        _ => Err("Review event must be APPROVE, REQUEST_CHANGES, or COMMENT".into()),
    }
}

/// Validates a batched PR review submission and constructs the exact `gh api`
/// argv (with `--input -`) plus its serialized JSON stdin payload.
pub fn build_pr_submit_review_request(
    remote: &GitHubRepoRef,
    input: &PrBatchedReviewInput,
) -> Result<(Vec<String>, Vec<u8>), CommandError> {
    if input.number == 0 {
        return Err("Invalid pull request number".into());
    }
    let commit_id = validate_commit_sha(&input.commit_id)?;
    let event = normalize_review_event(&input.event)?;
    let summary_body = input.body.trim();
    if summary_body.len() > MAX_REVIEW_COMMENT_BYTES || summary_body.contains('\0') {
        return Err("Review summary is invalid or exceeds size limit".into());
    }
    if input.comments.len() > MAX_BATCHED_COMMENTS {
        return Err(format!(
            "A batched review cannot exceed {MAX_BATCHED_COMMENTS} inline comments"
        )
        .into());
    }
    if event != "APPROVE" && summary_body.is_empty() && input.comments.is_empty() {
        return Err(
            "A review that comments or requests changes needs a summary or inline comments".into(),
        );
    }

    let mut normalized_comments = Vec::with_capacity(input.comments.len());
    for comment in &input.comments {
        let path = validate_diff_path(&comment.path)?;
        if comment.line == 0 {
            return Err("Line number must be at least 1".into());
        }
        let side = normalize_diff_side(&comment.side)?;
        let body = comment.body.trim();
        if body.is_empty() {
            return Err("Each inline review comment requires text".into());
        }
        if body.len() > MAX_REVIEW_COMMENT_BYTES || body.contains('\0') {
            return Err("Comment text is invalid or exceeds size limit".into());
        }
        normalized_comments.push(RestBatchedReviewComment {
            path,
            line: comment.line,
            side,
            body,
        });
    }

    let payload = RestBatchedReviewPayload {
        commit_id,
        event,
        body: (!summary_body.is_empty()).then_some(summary_body),
        comments: normalized_comments,
    };
    let stdin_bytes = serde_json::to_vec(&payload)
        .map_err(|e| format!("Failed to serialize batched review payload: {e}"))?;

    let mut argv = vec![
        "gh".to_string(),
        "api".to_string(),
        "-X".to_string(),
        "POST".to_string(),
        format!(
            "repos/{}/{}/pulls/{}/reviews",
            remote.owner, remote.name, input.number
        ),
        "--input".to_string(),
        "-".to_string(),
    ];
    argv.extend(api_host_flags(remote));
    Ok((argv, stdin_bytes))
}

/// Executes a pre-built, policy-judged batched review command with its JSON
/// stdin payload and parses the created review summary.
pub fn submit_pr_review(
    repo_path: &str,
    argv: &[String],
    stdin_bytes: &[u8],
    comment_count: usize,
) -> Result<PrReviewSubmitted, CommandError> {
    if argv.first().map(String::as_str) != Some("gh")
        || argv.get(1).map(String::as_str) != Some("api")
    {
        return Err("Refused unexpected batched review command".into());
    }
    let stdout = run_gh_in_with_stdin(repo_path, argv, stdin_bytes)?;
    let submitted: RestSubmittedReview = serde_json::from_str(&stdout)
        .map_err(|e| format!("GitHub returned unexpected review response: {e}"))?;
    Ok(PrReviewSubmitted {
        id: submitted.id,
        state: submitted.state,
        html_url: submitted.html_url,
        comment_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_remote() -> GitHubRepoRef {
        GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            name: "waylode".into(),
        }
    }

    fn enterprise_remote() -> GitHubRepoRef {
        GitHubRepoRef {
            host: "git.corp.example".into(),
            owner: "acme".into(),
            name: "waylode".into(),
        }
    }

    #[test]
    fn parses_graphql_review_threads_with_resolved_and_outdated_flags() {
        let json = r#"{
          "data": {
            "repository": {
              "pullRequest": {
                "reviewThreads": {
                  "nodes": [
                    {
                      "id": "PRRT_1",
                      "path": "src/main.rs",
                      "line": 42,
                      "originalLine": 42,
                      "diffSide": "RIGHT",
                      "isResolved": true,
                      "isOutdated": false,
                      "comments": {
                        "nodes": [
                          {
                            "databaseId": 101,
                            "body": "Looks clean",
                            "createdAt": "2026-11-25T10:00:00Z",
                            "url": "https://github.com/acme/waylode/pull/7#discussion_r101",
                            "author": { "login": "alice" },
                            "replyTo": null
                          }
                        ]
                      }
                    },
                    {
                      "id": "PRRT_2",
                      "path": "src/lib.rs",
                      "line": 18,
                      "originalLine": 15,
                      "diffSide": "LEFT",
                      "isResolved": false,
                      "isOutdated": true,
                      "comments": {
                        "nodes": [
                          {
                            "databaseId": 201,
                            "body": "Handle empty input here",
                            "createdAt": "2026-11-25T11:00:00Z",
                            "url": "https://github.com/acme/waylode/pull/7#discussion_r201",
                            "author": { "login": "bob" },
                            "replyTo": null
                          },
                          {
                            "databaseId": 202,
                            "body": "Added guard",
                            "createdAt": "2026-11-25T11:05:00Z",
                            "url": "https://github.com/acme/waylode/pull/7#discussion_r202",
                            "author": { "login": "alice" },
                            "replyTo": { "databaseId": 201 }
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

        let report = parse_pr_review_threads_graphql(7, json).expect("parse graphql");
        assert!(report.available);
        assert_eq!(report.number, 7);
        assert_eq!(report.threads.len(), 2);
        assert_eq!(report.resolved_count, 1);
        assert_eq!(report.unresolved_count, 1);
        assert!(report.threads[0].is_resolved);
        assert_eq!(report.threads[1].side, "LEFT");
        assert!(report.threads[1].is_outdated);
        assert_eq!(report.threads[1].comments.len(), 2);
        assert_eq!(report.threads[1].comments[1].in_reply_to_id, Some(201));
    }

    #[test]
    fn groups_rest_comments_into_threads() {
        let json = r#"[
          {
            "id": 10,
            "path": "src/a.ts",
            "line": 12,
            "original_line": 12,
            "side": "RIGHT",
            "body": "Check null",
            "created_at": "2026-11-25T10:00:00Z",
            "html_url": "https://github.com/acme/waylode/pull/3#r10",
            "in_reply_to_id": null,
            "user": { "login": "alice" }
          },
          {
            "id": 11,
            "path": "src/a.ts",
            "line": 12,
            "original_line": 12,
            "side": "RIGHT",
            "body": "Fixed",
            "created_at": "2026-11-25T10:02:00Z",
            "html_url": "https://github.com/acme/waylode/pull/3#r11",
            "in_reply_to_id": 10,
            "user": { "login": "bob" }
          }
        ]"#;
        let report = parse_pr_review_comments_rest(3, json).expect("parse rest");
        assert_eq!(report.threads.len(), 1);
        assert_eq!(report.threads[0].id, "rest-10");
        assert_eq!(report.threads[0].comments.len(), 2);
        assert_eq!(report.threads[0].path, "src/a.ts");
        assert_eq!(report.resolved_count, 0);
        assert_eq!(report.unresolved_count, 1);
    }

    #[test]
    fn builds_and_validates_pr_review_comment_argv() {
        let remote = sample_remote();
        let new_comment = PrInlineCommentInput {
            number: 9,
            path: "src/diff.rs".into(),
            line: 24,
            side: "RIGHT".into(),
            body: "Consider clamping this index.".into(),
            commit_id: Some("abcdef1234567".into()),
            in_reply_to_id: None,
        };
        let argv = build_pr_review_comment_argv(&remote, &new_comment).expect("argv");
        assert_eq!(argv[0], "gh");
        assert_eq!(argv[1], "api");
        assert!(argv.contains(&"repos/acme/waylode/pulls/9/comments".to_string()));
        assert!(argv.contains(&"line=24".to_string()));

        let reply = PrInlineCommentInput {
            number: 9,
            path: "".into(),
            line: 0,
            side: "RIGHT".into(),
            body: "Done!".into(),
            commit_id: None,
            in_reply_to_id: Some(555),
        };
        let reply_argv = build_pr_review_comment_argv(&remote, &reply).expect("reply argv");
        assert!(reply_argv.contains(&"repos/acme/waylode/pulls/9/comments/555/replies".to_string()));

        let bad_path = PrInlineCommentInput {
            number: 9,
            path: "-evil".into(),
            line: 1,
            side: "RIGHT".into(),
            body: "hi".into(),
            commit_id: Some("abcdef1".into()),
            in_reply_to_id: None,
        };
        assert!(build_pr_review_comment_argv(&remote, &bad_path).is_err());

        let zero_pr = PrInlineCommentInput {
            number: 0,
            ..new_comment.clone()
        };
        assert!(build_pr_review_comment_argv(&remote, &zero_pr).is_err());

        let nul_body = PrInlineCommentInput {
            body: "bad\0body".into(),
            ..new_comment
        };
        assert!(build_pr_review_comment_argv(&remote, &nul_body).is_err());
    }

    #[test]
    fn builds_and_validates_thread_resolution_argv_and_parses_response() {
        let remote = enterprise_remote();
        let resolve_argv =
            build_pr_thread_resolution_argv(&remote, "PRRT_kwDOA1234", true).expect("resolve argv");
        assert_eq!(resolve_argv[0], "gh");
        assert_eq!(resolve_argv[1], "api");
        assert_eq!(resolve_argv[2], "graphql");
        assert!(resolve_argv
            .iter()
            .any(|arg| arg.contains("resolveReviewThread")));
        assert!(resolve_argv.contains(&"threadId=PRRT_kwDOA1234".to_string()));
        assert!(resolve_argv.contains(&"--hostname".to_string()));
        assert!(resolve_argv.contains(&"git.corp.example".to_string()));

        let unresolve_argv = build_pr_thread_resolution_argv(&remote, "PRRT_kwDOA1234", false)
            .expect("unresolve argv");
        assert!(unresolve_argv
            .iter()
            .any(|arg| arg.contains("unresolveReviewThread")));

        // Reject REST fallback IDs, leading dashes, NULs, spaces, and empty strings.
        for bad_id in ["", "   ", "rest-10", "-PRRT_1", "PRRT\0bad", "PRRT bad"] {
            assert!(
                build_pr_thread_resolution_argv(&remote, bad_id, true).is_err(),
                "expected invalid thread id {bad_id:?} to fail"
            );
        }

        let resolved_json = r#"{"data":{"resolveReviewThread":{"thread":{"id":"PRRT_kwDOA1234","isResolved":true}}}}"#;
        let resolved =
            parse_pr_thread_resolution_graphql(resolved_json, true).expect("parse resolve");
        assert_eq!(resolved.thread_id, "PRRT_kwDOA1234");
        assert!(resolved.is_resolved);

        let unresolved_json = r#"{"data":{"unresolveReviewThread":{"thread":{"id":"PRRT_kwDOA1234","isResolved":false}}}}"#;
        let unresolved =
            parse_pr_thread_resolution_graphql(unresolved_json, false).expect("parse unresolve");
        assert_eq!(unresolved.thread_id, "PRRT_kwDOA1234");
        assert!(!unresolved.is_resolved);

        let error_json =
            r#"{"data":null,"errors":[{"message":"Resource not accessible by integration"}]}"#;
        let err = parse_pr_thread_resolution_graphql(error_json, true).unwrap_err();
        assert!(err.message().contains("Resource not accessible"));
    }

    #[test]
    fn builds_and_serializes_batched_review_payload_and_validates_inputs() {
        let remote = sample_remote();
        let input = PrBatchedReviewInput {
            number: 42,
            commit_id: "0123456789abcdef0123456789abcdef01234567".into(),
            event: "request_changes".into(),
            body: "Please address these three items.".into(),
            comments: vec![
                PrBatchedReviewComment {
                    path: "src/auth.rs".into(),
                    line: 14,
                    side: "RIGHT".into(),
                    body: "Validate token expiry.".into(),
                },
                PrBatchedReviewComment {
                    path: "src/auth.rs".into(),
                    line: 30,
                    side: "LEFT".into(),
                    body: "Keep old fallback path.".into(),
                },
                PrBatchedReviewComment {
                    path: "src/lib.rs".into(),
                    line: 5,
                    side: "".into(),
                    body: "Document this invariant.".into(),
                },
            ],
        };

        let (argv, stdin_bytes) =
            build_pr_submit_review_request(&remote, &input).expect("batched review request");
        assert_eq!(
            argv,
            vec![
                "gh",
                "api",
                "-X",
                "POST",
                "repos/acme/waylode/pulls/42/reviews",
                "--input",
                "-",
            ]
        );

        let payload: serde_json::Value =
            serde_json::from_slice(&stdin_bytes).expect("valid json payload");
        assert_eq!(
            payload["commit_id"],
            "0123456789abcdef0123456789abcdef01234567"
        );
        assert_eq!(payload["event"], "REQUEST_CHANGES");
        assert_eq!(payload["body"], "Please address these three items.");
        let comments = payload["comments"].as_array().expect("comments array");
        assert_eq!(comments.len(), 3);
        assert_eq!(comments[0]["path"], "src/auth.rs");
        assert_eq!(comments[0]["line"], 14);
        assert_eq!(comments[0]["side"], "RIGHT");
        assert_eq!(comments[1]["side"], "LEFT");
        assert_eq!(comments[2]["side"], "RIGHT");

        // APPROVE allows empty summary body and omits `body` field.
        let approve_input = PrBatchedReviewInput {
            event: "approve".into(),
            body: "   ".into(),
            comments: vec![],
            ..input.clone()
        };
        let (_, approve_bytes) =
            build_pr_submit_review_request(&remote, &approve_input).expect("approve");
        let approve_json: serde_json::Value = serde_json::from_slice(&approve_bytes).unwrap();
        assert_eq!(approve_json["event"], "APPROVE");
        assert!(approve_json.get("body").is_none());

        // Reject invalid event, bad commit sha, empty comment, leading-dash path, and oversized body.
        assert!(build_pr_submit_review_request(
            &remote,
            &PrBatchedReviewInput {
                event: "MERGE".into(),
                ..input.clone()
            }
        )
        .is_err());
        assert!(build_pr_submit_review_request(
            &remote,
            &PrBatchedReviewInput {
                commit_id: "not-a-sha".into(),
                ..input.clone()
            }
        )
        .is_err());
        assert!(build_pr_submit_review_request(
            &remote,
            &PrBatchedReviewInput {
                comments: vec![PrBatchedReviewComment {
                    path: "-bad".into(),
                    line: 1,
                    side: "RIGHT".into(),
                    body: "note".into(),
                }],
                ..input.clone()
            }
        )
        .is_err());
        assert!(build_pr_submit_review_request(
            &remote,
            &PrBatchedReviewInput {
                body: "x".repeat(MAX_REVIEW_COMMENT_BYTES + 1),
                ..input
            }
        )
        .is_err());
    }
}
