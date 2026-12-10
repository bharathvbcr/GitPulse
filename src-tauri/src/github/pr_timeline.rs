//! Unified pull-request conversation timeline via GitHub GraphQL (`gh api graphql`).
//!
//! Fetches commits, top-level conversation comments, review summaries, review
//! threads (with bounded diff hunk previews and resolution state), and head
//! check rollup verdicts in one bounded GraphQL round trip. Uses
//! `capture_gh_graphql` so GitHub Enterprise host pinning (`api_host_flags`)
//! is always respected.

use super::{
    bounded_error, capture_gh_graphql, discover_github_remote, gh_api_error_message,
    gh_unavailable_reason, probe_gh_cli, sanitize_gh_body, sanitize_gh_title,
};
use crate::engine::git_cli::validate_repo;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

/// Maximum number of timeline items requested per pull request.
pub const MAX_TIMELINE_ITEMS: usize = 100;
/// Maximum number of review threads requested per pull request.
pub const MAX_REVIEW_THREADS: usize = 100;
/// Maximum number of comments requested per review thread.
pub const MAX_COMMENTS_PER_THREAD: usize = 50;
/// Maximum number of check contexts requested on the head commit.
pub const MAX_CHECKS: usize = 50;
/// Maximum bytes kept for any comment or review body in the timeline payload.
pub const MAX_TIMELINE_BODY_BYTES: usize = 8 * 1024;
/// Maximum trailing lines kept from each thread's `diffHunk`.
pub const MAX_DIFF_HUNK_LINES: usize = 12;
/// Maximum bytes kept for each thread's `diffHunk`.
pub const MAX_DIFF_HUNK_BYTES: usize = 2048;

const TIMELINE_CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// One check run or commit status context on the pull request head commit.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrCheckRun {
    pub name: String,
    pub status: String,
    pub conclusion: String,
    /// Normalized outcome: `passed` | `failed` | `in_flight` | `cancelled` | `neutral`.
    pub outcome: String,
    pub details_url: String,
    pub completed_at: String,
}

/// One comment inside a pull-request review thread.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewThreadComment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub created_at: String,
    pub url: String,
}

/// A GitHub pull-request review thread anchored to a diff file and line.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewThread {
    pub id: String,
    pub path: String,
    pub line: Option<u64>,
    pub original_line: Option<u64>,
    pub start_line: Option<u64>,
    /// `"RIGHT"` (new/context side) or `"LEFT"` (old/deleted side).
    pub diff_side: String,
    pub is_resolved: bool,
    pub is_outdated: bool,
    /// Bounded trailing lines of the thread's diff hunk for inline preview.
    pub diff_hunk: String,
    /// Timestamp of the thread's opening comment, used for chronological ordering.
    pub created_at: String,
    pub comments: Vec<PrReviewThreadComment>,
    pub comments_truncated: bool,
}

/// One chronological entry in the unified pull-request conversation timeline.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrTimelineEvent {
    pub id: String,
    /// `commit` | `comment` | `review` | `check` | `review_thread`.
    pub kind: String,
    pub created_at: String,
    pub author: String,
    pub title: String,
    pub body: String,
    pub oid: Option<String>,
    pub state: Option<String>,
    pub url: Option<String>,
    /// Links `kind == "review_thread"` events to `PullRequestTimeline.review_threads`.
    pub thread_id: Option<String>,
}

/// Unified pull-request timeline payload returned by `cmd_github_pr_timeline`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestTimeline {
    pub number: u64,
    pub events: Vec<PrTimelineEvent>,
    pub review_threads: Vec<PrReviewThread>,
    pub checks: Vec<PrCheckRun>,
    pub unresolved_thread_count: usize,
    pub resolved_thread_count: usize,
    pub truncated: bool,
    pub truncation_notice: Option<String>,
}

/// Builds the bounded GraphQL query for one pull request's timeline, review threads,
/// and head check rollup. `$owner` and `$name` are supplied by `gh_graphql_args`.
pub fn build_pr_timeline_query(number: u64) -> String {
    format!(
        r#"query($owner: String!, $name: String!) {{
  repository(owner: $owner, name: $name) {{
    pullRequest(number: {number}) {{
      timelineItems(last: {MAX_TIMELINE_ITEMS}, itemTypes: [PULL_REQUEST_COMMIT, ISSUE_COMMENT, PULL_REQUEST_REVIEW]) {{
        pageInfo {{ hasPreviousPage }}
        totalCount
        nodes {{
          __typename
          ... on PullRequestCommit {{
            commit {{
              oid
              abbreviatedOid
              messageHeadline
              committedDate
              authoredDate
              url
              author {{
                name
                user {{ login }}
              }}
            }}
          }}
          ... on IssueComment {{
            id
            author {{ login }}
            body
            createdAt
            url
          }}
          ... on PullRequestReview {{
            id
            author {{ login }}
            state
            body
            submittedAt
            createdAt
            url
          }}
        }}
      }}
      reviewThreads(first: {MAX_REVIEW_THREADS}) {{
        pageInfo {{ hasNextPage }}
        totalCount
        nodes {{
          id
          isResolved
          isOutdated
          path
          line
          originalLine
          startLine
          diffSide
          comments(first: {MAX_COMMENTS_PER_THREAD}) {{
            pageInfo {{ hasNextPage }}
            nodes {{
              id
              author {{ login }}
              body
              diffHunk
              createdAt
              url
            }}
          }}
        }}
      }}
      commits(last: 1) {{
        nodes {{
          commit {{
            statusCheckRollup {{
              contexts(first: {MAX_CHECKS}) {{
                pageInfo {{ hasNextPage }}
                nodes {{
                  __typename
                  ... on CheckRun {{
                    name
                    status
                    conclusion
                    detailsUrl
                    completedAt
                    startedAt
                  }}
                  ... on StatusContext {{
                    context
                    state
                    targetUrl
                    createdAt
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

fn bound_body(raw: &str) -> String {
    let clean = sanitize_gh_body(raw);
    if clean.len() <= MAX_TIMELINE_BODY_BYTES {
        return clean;
    }
    let mut cut = MAX_TIMELINE_BODY_BYTES;
    while cut > 0 && !clean.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", &clean[..cut])
}

/// Bounds a GitHub `diffHunk` to its trailing lines (where the anchored line lives)
/// and caps total byte size to prevent memory spikes on large diffs.
pub fn bound_diff_hunk(raw: &str) -> String {
    let clean = sanitize_gh_body(raw);
    let lines: Vec<&str> = clean.lines().collect();
    let start = lines.len().saturating_sub(MAX_DIFF_HUNK_LINES);
    let joined = lines[start..].join("\n");
    if joined.len() <= MAX_DIFF_HUNK_BYTES {
        return joined;
    }
    let mut cut = joined.len().saturating_sub(MAX_DIFF_HUNK_BYTES);
    while cut < joined.len() && !joined.is_char_boundary(cut) {
        cut += 1;
    }
    joined[cut..].to_string()
}

fn normalize_check_outcome(status: &str, conclusion: &str) -> String {
    let status_upper = status.to_ascii_uppercase();
    let concl_upper = conclusion.to_ascii_uppercase();
    if matches!(
        status_upper.as_str(),
        "QUEUED" | "IN_PROGRESS" | "PENDING" | "WAITING" | "REQUESTED"
    ) {
        return "in_flight".to_string();
    }
    match concl_upper.as_str() {
        "SUCCESS" => "passed".to_string(),
        "FAILURE" | "TIMED_OUT" | "STARTUP_FAILURE" | "ERROR" => "failed".to_string(),
        "CANCELLED" | "STALE" => "cancelled".to_string(),
        "NEUTRAL" | "SKIPPED" | "ACTION_REQUIRED" => "neutral".to_string(),
        "" => match status_upper.as_str() {
            "SUCCESS" => "passed".to_string(),
            "FAILURE" | "ERROR" => "failed".to_string(),
            "EXPECTED" | "PENDING" => "in_flight".to_string(),
            _ => "neutral".to_string(),
        },
        _ => "neutral".to_string(),
    }
}

fn str_field(val: &Value, key: &str) -> String {
    val.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn u64_field(val: &Value, key: &str) -> Option<u64> {
    val.get(key).and_then(Value::as_u64)
}

fn author_login(val: &Value) -> String {
    val.get("author")
        .and_then(|a| a.get("login"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// Extracts the first GraphQL error message from a response body, if present.
pub fn graphql_errors_message(value: &Value) -> Option<String> {
    let errors = value.get("errors").and_then(Value::as_array)?;
    if errors.is_empty() {
        return None;
    }
    let messages: Vec<&str> = errors
        .iter()
        .filter_map(|e| e.get("message").and_then(Value::as_str))
        .filter(|m| !m.is_empty())
        .take(3)
        .collect();
    if messages.is_empty() {
        Some("GitHub GraphQL returned an unspecified error".to_string())
    } else {
        Some(bounded_error(messages.join("; ")))
    }
}

/// Parses a `gh api graphql` response into a bounded, chronologically sorted
/// [`PullRequestTimeline`].
pub fn parse_pr_timeline(number: u64, raw: &str) -> Result<PullRequestTimeline, String> {
    let root: Value = serde_json::from_str(raw.trim())
        .map_err(|e| format!("could not parse pull-request timeline: {e}"))?;

    if let Some(err) = graphql_errors_message(&root) {
        return Err(err);
    }

    let pr = root
        .pointer("/data/repository/pullRequest")
        .filter(|v| !v.is_null())
        .ok_or_else(|| format!("Pull request #{number} was not found"))?;

    let mut events: Vec<PrTimelineEvent> = Vec::new();
    let mut truncation_reasons: Vec<String> = Vec::new();

    // 1. Timeline items (commits, issue comments, review summaries)
    if let Some(timeline) = pr.get("timelineItems") {
        if timeline
            .pointer("/pageInfo/hasPreviousPage")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            truncation_reasons.push(format!(
                "older timeline activity omitted (showing latest {MAX_TIMELINE_ITEMS} items)"
            ));
        }
        if let Some(nodes) = timeline.get("nodes").and_then(Value::as_array) {
            for (idx, node) in nodes.iter().enumerate() {
                let typename = node
                    .get("__typename")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match typename {
                    "PullRequestCommit" => {
                        let Some(commit) = node.get("commit") else {
                            continue;
                        };
                        let oid = str_field(commit, "oid");
                        let short_oid = str_field(commit, "abbreviatedOid");
                        let headline = sanitize_gh_title(&str_field(commit, "messageHeadline"));
                        let created_at = {
                            let c = str_field(commit, "committedDate");
                            if c.is_empty() {
                                str_field(commit, "authoredDate")
                            } else {
                                c
                            }
                        };
                        let author = commit
                            .pointer("/author/user/login")
                            .and_then(Value::as_str)
                            .or_else(|| commit.pointer("/author/name").and_then(Value::as_str))
                            .unwrap_or_default()
                            .to_string();
                        let url = str_field(commit, "url");
                        events.push(PrTimelineEvent {
                            id: if oid.is_empty() {
                                format!("commit-{idx}")
                            } else {
                                format!("commit-{oid}")
                            },
                            kind: "commit".to_string(),
                            created_at,
                            author,
                            title: headline,
                            body: String::new(),
                            oid: if !short_oid.is_empty() {
                                Some(short_oid)
                            } else if !oid.is_empty() {
                                Some(oid.chars().take(7).collect())
                            } else {
                                None
                            },
                            state: None,
                            url: if url.is_empty() { None } else { Some(url) },
                            thread_id: None,
                        });
                    }
                    "IssueComment" => {
                        let id = str_field(node, "id");
                        let url = str_field(node, "url");
                        events.push(PrTimelineEvent {
                            id: if id.is_empty() {
                                format!("comment-{idx}")
                            } else {
                                id
                            },
                            kind: "comment".to_string(),
                            created_at: str_field(node, "createdAt"),
                            author: author_login(node),
                            title: "Commented".to_string(),
                            body: bound_body(&str_field(node, "body")),
                            oid: None,
                            state: None,
                            url: if url.is_empty() { None } else { Some(url) },
                            thread_id: None,
                        });
                    }
                    "PullRequestReview" => {
                        let id = str_field(node, "id");
                        let state = str_field(node, "state");
                        let body = bound_body(&str_field(node, "body"));
                        // Skip empty COMMENTED review wrappers that only exist as parents of inline threads
                        if state.eq_ignore_ascii_case("COMMENTED") && body.trim().is_empty() {
                            continue;
                        }
                        let created_at = {
                            let s = str_field(node, "submittedAt");
                            if s.is_empty() {
                                str_field(node, "createdAt")
                            } else {
                                s
                            }
                        };
                        let url = str_field(node, "url");
                        let title = match state.to_ascii_uppercase().as_str() {
                            "APPROVED" => "Approved".to_string(),
                            "CHANGES_REQUESTED" => "Requested changes".to_string(),
                            "DISMISSED" => "Dismissed review".to_string(),
                            _ => "Reviewed".to_string(),
                        };
                        events.push(PrTimelineEvent {
                            id: if id.is_empty() {
                                format!("review-{idx}")
                            } else {
                                id
                            },
                            kind: "review".to_string(),
                            created_at,
                            author: author_login(node),
                            title,
                            body,
                            oid: None,
                            state: if state.is_empty() { None } else { Some(state) },
                            url: if url.is_empty() { None } else { Some(url) },
                            thread_id: None,
                        });
                    }
                    _ => {}
                }
            }
        }
    }

    // 2. Review threads
    let mut review_threads: Vec<PrReviewThread> = Vec::new();
    let mut any_thread_comments_truncated = false;
    if let Some(threads) = pr.get("reviewThreads") {
        if threads
            .pointer("/pageInfo/hasNextPage")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            truncation_reasons.push(format!(
                "additional review threads omitted (showing first {MAX_REVIEW_THREADS} threads)"
            ));
        }
        if let Some(nodes) = threads.get("nodes").and_then(Value::as_array) {
            for (idx, node) in nodes.iter().enumerate() {
                let id = str_field(node, "id");
                let thread_id = if id.is_empty() {
                    format!("thread-{idx}")
                } else {
                    id
                };
                let path = sanitize_gh_title(&str_field(node, "path"));
                let line = u64_field(node, "line");
                let original_line = u64_field(node, "originalLine");
                let start_line = u64_field(node, "startLine");
                let diff_side = match str_field(node, "diffSide").to_ascii_uppercase().as_str() {
                    "LEFT" => "LEFT".to_string(),
                    _ => "RIGHT".to_string(),
                };
                let is_resolved = node
                    .get("isResolved")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let is_outdated = node
                    .get("isOutdated")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);

                let comments_obj = node.get("comments");
                let comments_truncated = comments_obj
                    .and_then(|c| c.pointer("/pageInfo/hasNextPage"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if comments_truncated {
                    any_thread_comments_truncated = true;
                }

                let mut comments: Vec<PrReviewThreadComment> = Vec::new();
                let mut diff_hunk = String::new();
                if let Some(comment_nodes) = comments_obj
                    .and_then(|c| c.get("nodes"))
                    .and_then(Value::as_array)
                {
                    for (cidx, cnode) in comment_nodes.iter().enumerate() {
                        if diff_hunk.is_empty() {
                            let raw_hunk = str_field(cnode, "diffHunk");
                            if !raw_hunk.is_empty() {
                                diff_hunk = bound_diff_hunk(&raw_hunk);
                            }
                        }
                        let cid = str_field(cnode, "id");
                        comments.push(PrReviewThreadComment {
                            id: if cid.is_empty() {
                                format!("{thread_id}-c{cidx}")
                            } else {
                                cid
                            },
                            author: author_login(cnode),
                            body: bound_body(&str_field(cnode, "body")),
                            created_at: str_field(cnode, "createdAt"),
                            url: str_field(cnode, "url"),
                        });
                    }
                }

                let created_at = comments
                    .first()
                    .map(|c| c.created_at.clone())
                    .unwrap_or_default();
                let first_author = comments
                    .first()
                    .map(|c| c.author.clone())
                    .unwrap_or_default();
                let first_url = comments
                    .first()
                    .map(|c| c.url.clone())
                    .filter(|u| !u.is_empty());

                events.push(PrTimelineEvent {
                    id: format!("thread-event-{thread_id}"),
                    kind: "review_thread".to_string(),
                    created_at: created_at.clone(),
                    author: first_author,
                    title: path.clone(),
                    body: comments.first().map(|c| c.body.clone()).unwrap_or_default(),
                    oid: None,
                    state: Some(if is_resolved {
                        "RESOLVED".to_string()
                    } else {
                        "UNRESOLVED".to_string()
                    }),
                    url: first_url,
                    thread_id: Some(thread_id.clone()),
                });

                review_threads.push(PrReviewThread {
                    id: thread_id,
                    path,
                    line,
                    original_line,
                    start_line,
                    diff_side,
                    is_resolved,
                    is_outdated,
                    diff_hunk,
                    created_at,
                    comments,
                    comments_truncated,
                });
            }
        }
    }
    if any_thread_comments_truncated {
        truncation_reasons.push(format!(
            "some review threads have more than {MAX_COMMENTS_PER_THREAD} comments"
        ));
    }

    // 3. Head commit status check rollup
    let mut checks: Vec<PrCheckRun> = Vec::new();
    if let Some(contexts) = pr.pointer("/commits/nodes/0/commit/statusCheckRollup/contexts") {
        if contexts
            .pointer("/pageInfo/hasNextPage")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            truncation_reasons.push(format!(
                "additional CI checks omitted (showing first {MAX_CHECKS} checks)"
            ));
        }
        if let Some(nodes) = contexts.get("nodes").and_then(Value::as_array) {
            for (idx, node) in nodes.iter().enumerate() {
                let typename = node
                    .get("__typename")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let check = match typename {
                    "CheckRun" => {
                        let name = sanitize_gh_title(&str_field(node, "name"));
                        let status = str_field(node, "status");
                        let conclusion = str_field(node, "conclusion");
                        let outcome = normalize_check_outcome(&status, &conclusion);
                        let completed_at = {
                            let c = str_field(node, "completedAt");
                            if c.is_empty() {
                                str_field(node, "startedAt")
                            } else {
                                c
                            }
                        };
                        PrCheckRun {
                            name,
                            status,
                            conclusion,
                            outcome,
                            details_url: str_field(node, "detailsUrl"),
                            completed_at,
                        }
                    }
                    "StatusContext" => {
                        let name = sanitize_gh_title(&str_field(node, "context"));
                        let state = str_field(node, "state");
                        let outcome = normalize_check_outcome(&state, &state);
                        PrCheckRun {
                            name,
                            status: state.clone(),
                            conclusion: state,
                            outcome,
                            details_url: str_field(node, "targetUrl"),
                            completed_at: str_field(node, "createdAt"),
                        }
                    }
                    _ => continue,
                };
                events.push(PrTimelineEvent {
                    id: format!("check-{idx}-{}", check.name),
                    kind: "check".to_string(),
                    created_at: check.completed_at.clone(),
                    author: String::new(),
                    title: check.name.clone(),
                    body: String::new(),
                    oid: None,
                    state: Some(check.outcome.clone()),
                    url: if check.details_url.is_empty() {
                        None
                    } else {
                        Some(check.details_url.clone())
                    },
                    thread_id: None,
                });
                checks.push(check);
            }
        }
    }

    // Sort events chronologically by ISO-8601 timestamp (stable for equal timestamps).
    events.sort_by(|a, b| a.created_at.cmp(&b.created_at));

    let resolved_thread_count = review_threads.iter().filter(|t| t.is_resolved).count();
    let unresolved_thread_count = review_threads.len().saturating_sub(resolved_thread_count);
    let truncated = !truncation_reasons.is_empty();
    let truncation_notice = if truncated {
        Some(format!(
            "Timeline preview bounded: {}. Open the pull request on GitHub for full history.",
            truncation_reasons.join("; ")
        ))
    } else {
        None
    };

    Ok(PullRequestTimeline {
        number,
        events,
        review_threads,
        checks,
        unresolved_thread_count,
        resolved_thread_count,
        truncated,
        truncation_notice,
    })
}

/// Fetches the unified conversation timeline for one pull request via
/// `gh api graphql`, respecting GitHub Enterprise host pinning.
pub fn fetch_pull_request_timeline(
    repo_path: &str,
    number: u64,
) -> Result<PullRequestTimeline, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let _repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let query = build_pr_timeline_query(number);
    let out = capture_gh_graphql(&remote, &query, TIMELINE_CALL_TIMEOUT)
        .map_err(|e| CommandError::plain(bounded_error(e.into_message())))?;
    let stdout = out.stdout_text();
    if !out.success {
        let has_json = serde_json::from_str::<Value>(stdout.trim()).is_ok_and(|v| {
            v.get("data").is_some() || v.get("errors").is_some() || v.get("message").is_some()
        });
        if !has_json {
            return Err(CommandError::plain(bounded_error(gh_api_error_message(
                &out,
            ))));
        }
    }
    parse_pr_timeline(number, &stdout).map_err(CommandError::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_embeds_bounds_and_pr_number() {
        let q = build_pr_timeline_query(42);
        assert!(q.contains("pullRequest(number: 42)"));
        assert!(q.contains(&format!("last: {MAX_TIMELINE_ITEMS}")));
        assert!(q.contains(&format!("first: {MAX_REVIEW_THREADS}")));
        assert!(q.contains(&format!("first: {MAX_COMMENTS_PER_THREAD}")));
        assert!(q.contains(&format!("first: {MAX_CHECKS}")));
        assert!(q.contains("statusCheckRollup"));
    }

    #[test]
    fn parses_chronological_timeline_threads_and_checks() {
        let payload = serde_json::json!({
            "data": {
                "repository": {
                    "pullRequest": {
                        "timelineItems": {
                            "pageInfo": { "hasPreviousPage": false },
                            "totalCount": 3,
                            "nodes": [
                                {
                                    "__typename": "PullRequestCommit",
                                    "commit": {
                                        "oid": "1111111111111111111111111111111111111111",
                                        "abbreviatedOid": "1111111",
                                        "messageHeadline": "feat: add timeline",
                                        "committedDate": "2026-12-01T10:00:00Z",
                                        "url": "https://github.com/acme/repo/commit/1111111",
                                        "author": { "name": "Ada", "user": { "login": "ada" } }
                                    }
                                },
                                {
                                    "__typename": "IssueComment",
                                    "id": "IC_1",
                                    "author": { "login": "bob" },
                                    "body": "Looks good overall",
                                    "createdAt": "2026-12-01T11:00:00Z",
                                    "url": "https://github.com/acme/repo/pull/7#issuecomment-1"
                                },
                                {
                                    "__typename": "PullRequestReview",
                                    "id": "PRR_1",
                                    "author": { "login": "carol" },
                                    "state": "CHANGES_REQUESTED",
                                    "body": "Please fix the edge case",
                                    "submittedAt": "2026-12-01T12:00:00Z",
                                    "url": "https://github.com/acme/repo/pull/7#pullrequestreview-1"
                                }
                            ]
                        },
                        "reviewThreads": {
                            "pageInfo": { "hasNextPage": false },
                            "totalCount": 2,
                            "nodes": [
                                {
                                    "id": "PRRT_unresolved",
                                    "isResolved": false,
                                    "isOutdated": false,
                                    "path": "src/auth.ts",
                                    "line": 14,
                                    "originalLine": 14,
                                    "startLine": null,
                                    "diffSide": "RIGHT",
                                    "comments": {
                                        "pageInfo": { "hasNextPage": false },
                                        "nodes": [
                                            {
                                                "id": "PRRC_1",
                                                "author": { "login": "carol" },
                                                "body": "Handle null token",
                                                "diffHunk": "@@ -10,3 +10,5 @@\n const a = 1;\n+if (!token) return;",
                                                "createdAt": "2026-12-01T11:30:00Z",
                                                "url": "https://github.com/acme/repo/pull/7#discussion_r1"
                                            }
                                        ]
                                    }
                                },
                                {
                                    "id": "PRRT_resolved",
                                    "isResolved": true,
                                    "isOutdated": true,
                                    "path": "src/old.ts",
                                    "line": null,
                                    "originalLine": 5,
                                    "startLine": null,
                                    "diffSide": "LEFT",
                                    "comments": {
                                        "pageInfo": { "hasNextPage": false },
                                        "nodes": [
                                            {
                                                "id": "PRRC_2",
                                                "author": { "login": "dan" },
                                                "body": "Typo fixed",
                                                "diffHunk": "@@ -4,2 +4,2 @@\n-old\n+new",
                                                "createdAt": "2026-12-01T10:30:00Z",
                                                "url": "https://github.com/acme/repo/pull/7#discussion_r2"
                                            }
                                        ]
                                    }
                                }
                            ]
                        },
                        "commits": {
                            "nodes": [{
                                "commit": {
                                    "statusCheckRollup": {
                                        "contexts": {
                                            "pageInfo": { "hasNextPage": false },
                                            "nodes": [
                                                {
                                                    "__typename": "CheckRun",
                                                    "name": "CI / test",
                                                    "status": "COMPLETED",
                                                    "conclusion": "SUCCESS",
                                                    "detailsUrl": "https://github.com/acme/repo/runs/1",
                                                    "completedAt": "2026-12-01T10:05:00Z"
                                                }
                                            ]
                                        }
                                    }
                                }
                            }]
                        }
                    }
                }
            }
        });

        let timeline = parse_pr_timeline(7, &payload.to_string()).expect("parsed");
        assert_eq!(timeline.number, 7);
        assert_eq!(timeline.unresolved_thread_count, 1);
        assert_eq!(timeline.resolved_thread_count, 1);
        assert_eq!(timeline.checks.len(), 1);
        assert_eq!(timeline.checks[0].outcome, "passed");
        assert!(!timeline.truncated);
        assert!(timeline.truncation_notice.is_none());

        // Chronological order: commit (10:00) -> check (10:05) -> resolved thread (10:30)
        // -> comment (11:00) -> unresolved thread (11:30) -> review (12:00)
        let kinds: Vec<&str> = timeline.events.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec![
                "commit",
                "check",
                "review_thread",
                "comment",
                "review_thread",
                "review"
            ]
        );
    }

    #[test]
    fn emits_explicit_truncation_notice_and_bounds_diff_hunk() {
        let long_hunk = (1..=30)
            .map(|i| format!("+line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let bounded = bound_diff_hunk(&long_hunk);
        assert_eq!(bounded.lines().count(), MAX_DIFF_HUNK_LINES);
        assert!(bounded.ends_with("+line 30"));

        let payload = serde_json::json!({
            "data": {
                "repository": {
                    "pullRequest": {
                        "timelineItems": {
                            "pageInfo": { "hasPreviousPage": true },
                            "nodes": []
                        },
                        "reviewThreads": {
                            "pageInfo": { "hasNextPage": true },
                            "nodes": []
                        },
                        "commits": { "nodes": [] }
                    }
                }
            }
        });
        let timeline = parse_pr_timeline(9, &payload.to_string()).expect("parsed");
        assert!(timeline.truncated);
        let notice = timeline.truncation_notice.expect("notice");
        assert!(notice.contains("older timeline activity omitted"));
        assert!(notice.contains("additional review threads omitted"));
    }

    #[test]
    fn surfaces_graphql_errors_clearly() {
        let payload = serde_json::json!({
            "errors": [{ "message": "Resource not accessible by integration" }]
        });
        let err = parse_pr_timeline(7, &payload.to_string()).unwrap_err();
        assert!(err.contains("Resource not accessible"));
    }
}
