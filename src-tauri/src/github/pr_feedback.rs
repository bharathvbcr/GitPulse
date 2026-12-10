//! Read-only GitHub GraphQL pull request feedback loader.
//!
//! Fetches line-anchored `reviewThreads` (path, line, diff hunk, `isResolved`,
//! `isOutdated`, thread comments), top-level PR comments, submitted reviews,
//! and per-check `statusCheckRollup` nodes in one bounded GraphQL pass.
//!
//! All untrusted remote text (comments, review bodies, diff hunks) is stripped
//! of bidi/control characters, scrubbed with `dc_redact` and `ledger::redact`,
//! neutralized against untrusted-delimiter injection, and byte-capped before
//! leaving Rust. Older GitHub Enterprise Server instances that lack newer
//! GraphQL fields degrade gracefully to a compatibility query with an explicit
//! `partial_data_notice` rather than rendering an empty thread list.

use super::ci_watch_playbook::{UNTRUSTED_CI_LOG_BEGIN, UNTRUSTED_CI_LOG_END};
use super::{
    bounded_error, capture_gh_graphql_with_vars, discover_github_remote, gh_api_error_message,
    gh_unavailable_reason, probe_gh_cli, sanitize_gh_body, sanitize_gh_title, GitHubRepoRef,
};
use crate::engine::git_cli::validate_repo;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

const PR_FEEDBACK_CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// GraphQL page size for `reviewThreads` (capped to avoid memory/rate-limit spikes).
pub const PR_FEEDBACK_THREADS_PAGE_SIZE: usize = 50;
/// Maximum GraphQL pages fetched for `reviewThreads` per PR (100 threads total).
pub const MAX_PR_FEEDBACK_THREAD_PAGES: usize = 2;
pub const MAX_PR_FEEDBACK_THREADS: usize =
    PR_FEEDBACK_THREADS_PAGE_SIZE * MAX_PR_FEEDBACK_THREAD_PAGES;
pub const MAX_PR_THREAD_COMMENTS: usize = 20;
pub const MAX_PR_TOP_COMMENTS: usize = 50;
pub const MAX_PR_REVIEWS: usize = 50;
pub const MAX_PR_CHECKS: usize = 100;
const MAX_COMMENT_BODY_BYTES: usize = 8 * 1024;
const MAX_DIFF_HUNK_BYTES: usize = 4 * 1024;

/// One comment inside a line-anchored pull request review thread.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrThreadComment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub diff_hunk: String,
    pub created_at: String,
    pub url: String,
}

/// One line-anchored pull request review thread from GraphQL `reviewThreads`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewThread {
    pub id: String,
    pub path: String,
    pub line: Option<u64>,
    pub original_line: Option<u64>,
    pub start_line: Option<u64>,
    pub original_start_line: Option<u64>,
    /// GitHub's `LEFT` | `RIGHT` | empty when omitted by older GHES.
    pub diff_side: String,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub comments: Vec<PrThreadComment>,
    pub comments_truncated: bool,
}

/// One top-level conversation comment on a pull request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrTopLevelComment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub created_at: String,
    pub url: String,
}

/// One submitted pull request review summary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewSummary {
    pub id: String,
    pub author: String,
    pub state: String,
    pub body: String,
    pub submitted_at: String,
    pub url: String,
}

/// One per-check node from `statusCheckRollup` (`CheckRun` or `StatusContext`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrStatusCheck {
    pub name: String,
    pub status: String,
    pub conclusion: String,
    pub details_url: String,
    pub app_name: String,
}

/// Aggregated pull request review feedback and per-check statuses.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestFeedback {
    pub number: u64,
    pub review_threads: Vec<PrReviewThread>,
    pub threads_truncated: bool,
    pub comments: Vec<PrTopLevelComment>,
    pub comments_truncated: bool,
    pub reviews: Vec<PrReviewSummary>,
    pub reviews_truncated: bool,
    pub checks: Vec<PrStatusCheck>,
    pub checks_truncated: bool,
    pub redacted_secrets: usize,
    /// Non-empty when GitHub (or an older GHES) returned partial data or omitted fields.
    pub partial_data_notice: Option<String>,
}

/// Strips bidi/control chars, redacts secrets with `dc_redact` and
/// `ledger::redact`, neutralizes untrusted-block delimiters, and caps UTF-8 size.
pub(crate) fn sanitize_and_redact_text(raw: &str, max_bytes: usize) -> (String, usize) {
    let clean = sanitize_gh_body(raw);
    let report = dc_redact::redact_secrets_report(&clean);
    let contextual = crate::ledger::redact::text(&report.text);
    let redacted = report.spans + usize::from(contextual != report.text);
    let neutralized = contextual
        .replace(UNTRUSTED_CI_LOG_BEGIN, "[UNTRUSTED_DELIMITER_STRIPPED]")
        .replace(UNTRUSTED_CI_LOG_END, "[UNTRUSTED_DELIMITER_STRIPPED]");

    if neutralized.len() <= max_bytes {
        return (neutralized, redacted);
    }
    let mut cut = max_bytes;
    while cut > 0 && !neutralized.is_char_boundary(cut) {
        cut -= 1;
    }
    (format!("{}…", &neutralized[..cut]), redacted)
}

/// Builds the GraphQL query for page 1 of PR feedback.
///
/// `number` is a validated positive `u64` embedded as a GraphQL integer literal
/// because `gh api graphql -f` only accepts string variables (and `-F` is
/// avoided so `@file` interpolation can never trigger).
pub(crate) fn build_pr_feedback_query(number: u64, legacy: bool) -> String {
    if legacy {
        return format!(
            "query($owner: String!, $name: String!) {{\n\
              repository(owner: $owner, name: $name) {{\n\
                pullRequest(number: {number}) {{\n\
                  reviewThreads(first: {PR_FEEDBACK_THREADS_PAGE_SIZE}) {{\n\
                    pageInfo {{ hasNextPage endCursor }}\n\
                    nodes {{\n\
                      id\n\
                      path\n\
                      line\n\
                      originalLine\n\
                      isResolved\n\
                      comments(first: {MAX_PR_THREAD_COMMENTS}) {{\n\
                        pageInfo {{ hasNextPage }}\n\
                        nodes {{\n\
                          id\n\
                          body\n\
                          diffHunk\n\
                          createdAt\n\
                          url\n\
                          author {{ login }}\n\
                        }}\n\
                      }}\n\
                    }}\n\
                  }}\n\
                  comments(first: {MAX_PR_TOP_COMMENTS}) {{\n\
                    pageInfo {{ hasNextPage }}\n\
                    nodes {{\n\
                      id\n\
                      body\n\
                      createdAt\n\
                      url\n\
                      author {{ login }}\n\
                    }}\n\
                  }}\n\
                  reviews(first: {MAX_PR_REVIEWS}) {{\n\
                    pageInfo {{ hasNextPage }}\n\
                    nodes {{\n\
                      id\n\
                      state\n\
                      body\n\
                      submittedAt\n\
                      url\n\
                      author {{ login }}\n\
                    }}\n\
                  }}\n\
                }}\n\
              }}\n\
            }}"
        );
    }

    format!(
        "query($owner: String!, $name: String!) {{\n\
          repository(owner: $owner, name: $name) {{\n\
            pullRequest(number: {number}) {{\n\
              reviewThreads(first: {PR_FEEDBACK_THREADS_PAGE_SIZE}) {{\n\
                pageInfo {{ hasNextPage endCursor }}\n\
                nodes {{\n\
                  id\n\
                  path\n\
                  line\n\
                  originalLine\n\
                  startLine\n\
                  originalStartLine\n\
                  diffSide\n\
                  isResolved\n\
                  isOutdated\n\
                  comments(first: {MAX_PR_THREAD_COMMENTS}) {{\n\
                    pageInfo {{ hasNextPage }}\n\
                    nodes {{\n\
                      id\n\
                      body\n\
                      diffHunk\n\
                      createdAt\n\
                      url\n\
                      author {{ login }}\n\
                    }}\n\
                  }}\n\
                }}\n\
              }}\n\
              comments(first: {MAX_PR_TOP_COMMENTS}) {{\n\
                pageInfo {{ hasNextPage }}\n\
                nodes {{\n\
                  id\n\
                  body\n\
                  createdAt\n\
                  url\n\
                  author {{ login }}\n\
                }}\n\
              }}\n\
              reviews(first: {MAX_PR_REVIEWS}) {{\n\
                pageInfo {{ hasNextPage }}\n\
                nodes {{\n\
                  id\n\
                  state\n\
                  body\n\
                  submittedAt\n\
                  url\n\
                  author {{ login }}\n\
                }}\n\
              }}\n\
              commits(last: 1) {{\n\
                nodes {{\n\
                  commit {{\n\
                    statusCheckRollup {{\n\
                      contexts(first: {MAX_PR_CHECKS}) {{\n\
                        pageInfo {{ hasNextPage }}\n\
                        nodes {{\n\
                          __typename\n\
                          ... on CheckRun {{\n\
                            name\n\
                            status\n\
                            conclusion\n\
                            detailsUrl\n\
                            checkSuite {{ app {{ name }} }}\n\
                          }}\n\
                          ... on StatusContext {{\n\
                            context\n\
                            state\n\
                            targetUrl\n\
                          }}\n\
                        }}\n\
                      }}\n\
                    }}\n\
                  }}\n\
                }}\n\
              }}\n\
            }}\n\
          }}\n\
        }}"
    )
}

/// Builds the continuation query for additional `reviewThreads` pages.
pub(crate) fn build_pr_threads_page_query(number: u64, legacy: bool) -> String {
    let extra_fields = if legacy {
        ""
    } else {
        "startLine\noriginalStartLine\ndiffSide\nisOutdated\n"
    };
    format!(
        "query($owner: String!, $name: String!, $after: String!) {{\n\
          repository(owner: $owner, name: $name) {{\n\
            pullRequest(number: {number}) {{\n\
              reviewThreads(first: {PR_FEEDBACK_THREADS_PAGE_SIZE}, after: $after) {{\n\
                pageInfo {{ hasNextPage endCursor }}\n\
                nodes {{\n\
                  id\n\
                  path\n\
                  line\n\
                  originalLine\n\
                  {extra_fields}\
                  isResolved\n\
                  comments(first: {MAX_PR_THREAD_COMMENTS}) {{\n\
                    pageInfo {{ hasNextPage }}\n\
                    nodes {{\n\
                      id\n\
                      body\n\
                      diffHunk\n\
                      createdAt\n\
                      url\n\
                      author {{ login }}\n\
                    }}\n\
                  }}\n\
                }}\n\
              }}\n\
            }}\n\
          }}\n\
        }}"
    )
}

#[derive(Debug, Default)]
pub(crate) struct ParsedThreadsPage {
    pub threads: Vec<PrReviewThread>,
    pub has_next_page: bool,
    pub end_cursor: Option<String>,
    pub redacted_secrets: usize,
}

fn json_str(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn json_u64(v: &Value, key: &str) -> Option<u64> {
    v.get(key).and_then(Value::as_u64)
}

fn json_author(v: &Value) -> String {
    v.get("author")
        .and_then(|a| a.get("login"))
        .and_then(Value::as_str)
        .map(sanitize_gh_title)
        .unwrap_or_default()
}

fn parse_threads_connection(conn: &Value) -> ParsedThreadsPage {
    let mut out = ParsedThreadsPage::default();
    let page_info = conn.get("pageInfo");
    out.has_next_page = page_info
        .and_then(|p| p.get("hasNextPage"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    out.end_cursor = page_info
        .and_then(|p| p.get("endCursor"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from);

    let Some(nodes) = conn.get("nodes").and_then(Value::as_array) else {
        return out;
    };
    for node in nodes {
        if node.is_null() {
            continue;
        }
        let comments_conn = node.get("comments");
        let comments_truncated = comments_conn
            .and_then(|c| c.get("pageInfo"))
            .and_then(|p| p.get("hasNextPage"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut comments = Vec::new();
        if let Some(c_nodes) = comments_conn
            .and_then(|c| c.get("nodes"))
            .and_then(Value::as_array)
        {
            for cn in c_nodes.iter().take(MAX_PR_THREAD_COMMENTS) {
                if cn.is_null() {
                    continue;
                }
                let (body, red_body) =
                    sanitize_and_redact_text(&json_str(cn, "body"), MAX_COMMENT_BODY_BYTES);
                let (diff_hunk, red_hunk) =
                    sanitize_and_redact_text(&json_str(cn, "diffHunk"), MAX_DIFF_HUNK_BYTES);
                out.redacted_secrets += red_body + red_hunk;
                comments.push(PrThreadComment {
                    id: json_str(cn, "id"),
                    author: json_author(cn),
                    body,
                    diff_hunk,
                    created_at: json_str(cn, "createdAt"),
                    url: json_str(cn, "url"),
                });
            }
        }
        out.threads.push(PrReviewThread {
            id: json_str(node, "id"),
            path: sanitize_gh_title(&json_str(node, "path")),
            line: json_u64(node, "line"),
            original_line: json_u64(node, "originalLine"),
            start_line: json_u64(node, "startLine"),
            original_start_line: json_u64(node, "originalStartLine"),
            diff_side: json_str(node, "diffSide"),
            is_resolved: node
                .get("isResolved")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            is_outdated: node
                .get("isOutdated")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            comments,
            comments_truncated,
        });
    }
    out
}

fn extract_graphql_error_messages(root: &Value) -> Vec<String> {
    let mut messages = Vec::new();
    if let Some(errors) = root.get("errors").and_then(Value::as_array) {
        for err in errors {
            if let Some(msg) = err.get("message").and_then(Value::as_str) {
                let trimmed = msg.trim();
                if !trimmed.is_empty() {
                    messages.push(sanitize_gh_title(trimmed));
                }
            }
        }
    }
    if messages.is_empty() {
        if let Some(msg) = root.get("message").and_then(Value::as_str) {
            let trimmed = msg.trim();
            if !trimmed.is_empty() {
                messages.push(sanitize_gh_title(trimmed));
            }
        }
    }
    messages
}

/// Returns true when GraphQL errors indicate an older GitHub Enterprise Server
/// schema that does not define one of the requested fields.
pub(crate) fn is_missing_schema_field_error(errors: &[String]) -> bool {
    errors.iter().any(|msg| {
        let lower = msg.to_ascii_lowercase();
        lower.contains("doesn't exist on type")
            || lower.contains("does not exist on type")
            || lower.contains("cannot query field")
            || lower.contains("unknown field")
    })
}

pub(crate) type ParsedFeedbackPage = (Option<PullRequestFeedback>, Option<String>, Vec<String>);

/// Parses a GraphQL JSON response into `(PullRequestFeedback, next_cursor, error_messages)`.
pub(crate) fn parse_pr_feedback_response(
    number: u64,
    body: &str,
) -> Result<ParsedFeedbackPage, String> {
    let root: Value = serde_json::from_str(body.trim())
        .map_err(|e| format!("could not parse GitHub GraphQL PR feedback response: {e}"))?;
    let errors = extract_graphql_error_messages(&root);

    let Some(pr) = root
        .get("data")
        .and_then(|d| d.get("repository"))
        .and_then(|r| r.get("pullRequest"))
        .filter(|v| !v.is_null())
    else {
        return Ok((None, None, errors));
    };

    let mut redacted_secrets = 0usize;

    // 1. Review threads
    let threads_page = pr
        .get("reviewThreads")
        .map(parse_threads_connection)
        .unwrap_or_default();
    redacted_secrets += threads_page.redacted_secrets;

    // 2. Top-level comments
    let mut comments = Vec::new();
    let comments_conn = pr.get("comments");
    let comments_truncated = comments_conn
        .and_then(|c| c.get("pageInfo"))
        .and_then(|p| p.get("hasNextPage"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if let Some(nodes) = comments_conn
        .and_then(|c| c.get("nodes"))
        .and_then(Value::as_array)
    {
        for node in nodes.iter().take(MAX_PR_TOP_COMMENTS) {
            if node.is_null() {
                continue;
            }
            let (body, red) =
                sanitize_and_redact_text(&json_str(node, "body"), MAX_COMMENT_BODY_BYTES);
            redacted_secrets += red;
            comments.push(PrTopLevelComment {
                id: json_str(node, "id"),
                author: json_author(node),
                body,
                created_at: json_str(node, "createdAt"),
                url: json_str(node, "url"),
            });
        }
    }

    // 3. Reviews
    let mut reviews = Vec::new();
    let reviews_conn = pr.get("reviews");
    let reviews_truncated = reviews_conn
        .and_then(|c| c.get("pageInfo"))
        .and_then(|p| p.get("hasNextPage"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if let Some(nodes) = reviews_conn
        .and_then(|c| c.get("nodes"))
        .and_then(Value::as_array)
    {
        for node in nodes.iter().take(MAX_PR_REVIEWS) {
            if node.is_null() {
                continue;
            }
            let (body, red) =
                sanitize_and_redact_text(&json_str(node, "body"), MAX_COMMENT_BODY_BYTES);
            redacted_secrets += red;
            reviews.push(PrReviewSummary {
                id: json_str(node, "id"),
                author: json_author(node),
                state: json_str(node, "state"),
                body,
                submitted_at: json_str(node, "submittedAt"),
                url: json_str(node, "url"),
            });
        }
    }

    // 4. Per-check statusCheckRollup nodes
    let mut checks = Vec::new();
    let mut checks_truncated = false;
    let contexts_conn = pr
        .get("commits")
        .and_then(|c| c.get("nodes"))
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|n| n.get("commit"))
        .and_then(|c| c.get("statusCheckRollup"))
        .and_then(|r| r.get("contexts"));
    if let Some(ctx) = contexts_conn {
        checks_truncated = ctx
            .get("pageInfo")
            .and_then(|p| p.get("hasNextPage"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if let Some(nodes) = ctx.get("nodes").and_then(Value::as_array) {
            for node in nodes.iter().take(MAX_PR_CHECKS) {
                if node.is_null() {
                    continue;
                }
                let typename = json_str(node, "__typename");
                if typename == "StatusContext" || node.get("context").is_some() {
                    let state = json_str(node, "state");
                    checks.push(PrStatusCheck {
                        name: sanitize_gh_title(&json_str(node, "context")),
                        status: state.clone(),
                        conclusion: state,
                        details_url: json_str(node, "targetUrl"),
                        app_name: String::new(),
                    });
                } else {
                    let app_name = node
                        .get("checkSuite")
                        .and_then(|s| s.get("app"))
                        .and_then(|a| a.get("name"))
                        .and_then(Value::as_str)
                        .map(sanitize_gh_title)
                        .unwrap_or_default();
                    checks.push(PrStatusCheck {
                        name: sanitize_gh_title(&json_str(node, "name")),
                        status: json_str(node, "status"),
                        conclusion: json_str(node, "conclusion"),
                        details_url: json_str(node, "detailsUrl"),
                        app_name,
                    });
                }
            }
        }
    }

    let partial_data_notice = if errors.is_empty() {
        None
    } else {
        Some(bounded_error(format!(
            "GitHub returned partial PR feedback: {}",
            errors.join("; ")
        )))
    };

    let next_cursor = if threads_page.has_next_page {
        threads_page.end_cursor
    } else {
        None
    };

    let feedback = PullRequestFeedback {
        number,
        review_threads: threads_page.threads,
        threads_truncated: threads_page.has_next_page,
        comments,
        comments_truncated,
        reviews,
        reviews_truncated,
        checks,
        checks_truncated,
        redacted_secrets,
        partial_data_notice,
    };

    Ok((Some(feedback), next_cursor, errors))
}

fn run_graphql_body(
    remote: &GitHubRepoRef,
    query: &str,
    extra_vars: &[(&str, &str)],
) -> Result<String, String> {
    let out = capture_gh_graphql_with_vars(remote, query, extra_vars, PR_FEEDBACK_CALL_TIMEOUT)
        .map_err(|e| bounded_error(e.into_message()))?;
    let stdout = out.stdout_text();
    if out.success {
        return Ok(stdout);
    }
    // `gh api graphql` exits non-zero when GraphQL reports errors even though
    // stdout carries structured JSON (`data` / `errors`) that we can inspect
    // for partial data or GHES schema fallback.
    let has_body = serde_json::from_str::<Value>(stdout.trim()).is_ok_and(|v| {
        v.get("data").is_some() || v.get("errors").is_some() || v.get("message").is_some()
    });
    if has_body {
        return Ok(stdout);
    }
    Err(bounded_error(gh_api_error_message(&out)))
}

/// Core fetch orchestrator parameterized over the GraphQL transport so tests
/// can exercise pagination, GHES fallback, and partial-data handling without
/// spawning `gh`.
pub fn execute_pr_feedback_fetch<F>(
    number: u64,
    mut run_query: F,
) -> Result<PullRequestFeedback, String>
where
    F: FnMut(&str, &[(&str, &str)]) -> Result<String, String>,
{
    let full_query = build_pr_feedback_query(number, false);
    let raw = run_query(&full_query, &[])?;
    let (mut feedback_opt, mut next_cursor, errors) = parse_pr_feedback_response(number, &raw)?;
    let mut legacy = false;

    if feedback_opt.is_none() && is_missing_schema_field_error(&errors) {
        legacy = true;
        let legacy_query = build_pr_feedback_query(number, true);
        let legacy_raw = run_query(&legacy_query, &[])?;
        let (legacy_fb, legacy_cursor, legacy_errors) =
            parse_pr_feedback_response(number, &legacy_raw)?;
        feedback_opt = legacy_fb.map(|mut fb| {
            let reason = if legacy_errors.is_empty() {
                errors.join("; ")
            } else {
                format!("{}; {}", errors.join("; "), legacy_errors.join("; "))
            };
            fb.partial_data_notice = Some(bounded_error(format!(
                "Partial PR feedback (GitHub server omitted newer fields such as outdated/check details): {reason}"
            )));
            fb
        });
        next_cursor = legacy_cursor;
    }

    let Some(mut feedback) = feedback_opt else {
        if !errors.is_empty() {
            return Err(bounded_error(errors.join("; ")));
        }
        return Err(format!("Pull request #{number} was not found"));
    };

    // Paginate reviewThreads up to MAX_PR_FEEDBACK_THREAD_PAGES / MAX_PR_FEEDBACK_THREADS.
    let mut pages_fetched = 1usize;
    while let Some(cursor) = next_cursor.take() {
        if pages_fetched >= MAX_PR_FEEDBACK_THREAD_PAGES
            || feedback.review_threads.len() >= MAX_PR_FEEDBACK_THREADS
        {
            feedback.threads_truncated = true;
            break;
        }
        let page_query = build_pr_threads_page_query(number, legacy);
        match run_query(&page_query, &[("after", cursor.as_str())]) {
            Ok(page_raw) => {
                let root: Value = match serde_json::from_str(page_raw.trim()) {
                    Ok(v) => v,
                    Err(e) => {
                        feedback.threads_truncated = true;
                        let note = format!("Stopped loading additional review threads: {e}");
                        feedback.partial_data_notice = Some(match feedback.partial_data_notice {
                            Some(prev) => bounded_error(format!("{prev}; {note}")),
                            None => bounded_error(note),
                        });
                        break;
                    }
                };
                let page_errors = extract_graphql_error_messages(&root);
                if !page_errors.is_empty() {
                    let note = page_errors.join("; ");
                    feedback.partial_data_notice = Some(match feedback.partial_data_notice {
                        Some(prev) => bounded_error(format!("{prev}; {note}")),
                        None => bounded_error(format!(
                            "GitHub returned partial PR feedback on later thread page: {note}"
                        )),
                    });
                }
                let conn = root
                    .get("data")
                    .and_then(|d| d.get("repository"))
                    .and_then(|r| r.get("pullRequest"))
                    .and_then(|p| p.get("reviewThreads"));
                if let Some(conn) = conn {
                    let page = parse_threads_connection(conn);
                    feedback.redacted_secrets += page.redacted_secrets;
                    let remaining =
                        MAX_PR_FEEDBACK_THREADS.saturating_sub(feedback.review_threads.len());
                    let overflowed = page.threads.len() > remaining;
                    feedback
                        .review_threads
                        .extend(page.threads.into_iter().take(remaining));
                    pages_fetched += 1;
                    if page.has_next_page || overflowed {
                        if pages_fetched >= MAX_PR_FEEDBACK_THREAD_PAGES
                            || feedback.review_threads.len() >= MAX_PR_FEEDBACK_THREADS
                        {
                            feedback.threads_truncated = true;
                            next_cursor = None;
                        } else {
                            next_cursor = page.end_cursor;
                            feedback.threads_truncated = next_cursor.is_none();
                        }
                    } else {
                        feedback.threads_truncated = false;
                        next_cursor = None;
                    }
                } else {
                    feedback.threads_truncated = true;
                    break;
                }
            }
            Err(err) => {
                feedback.threads_truncated = true;
                let note = format!("Stopped loading additional review threads: {err}");
                feedback.partial_data_notice = Some(match feedback.partial_data_notice {
                    Some(prev) => bounded_error(format!("{prev}; {note}")),
                    None => bounded_error(note),
                });
                break;
            }
        }
    }

    Ok(feedback)
}

/// Reads PR review threads, top-level comments, reviews, and per-check statuses
/// via read-only `gh api graphql`.
pub fn fetch_pull_request_feedback(
    repo_path: &str,
    number: u64,
) -> Result<PullRequestFeedback, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let _repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;

    execute_pr_feedback_fetch(number, |query, extra_vars| {
        run_graphql_body(&remote, query, extra_vars)
    })
    .map_err(CommandError::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::gh_graphql_args_with_vars;

    #[test]
    fn graphql_args_use_raw_f_flags_and_pin_ghes_host() {
        let remote = GitHubRepoRef {
            host: "git.corp.example".to_string(),
            owner: "acme".to_string(),
            name: "waylode".to_string(),
        };
        let args = gh_graphql_args_with_vars(&remote, "query {}", &[("after", "cursor-123")]);
        assert!(!args.iter().any(|a| a == "-F"), "must never use -F flag");
        assert!(args.contains(&"owner=acme".to_string()));
        assert!(args.contains(&"name=waylode".to_string()));
        assert!(args.contains(&"after=cursor-123".to_string()));
        assert!(args
            .windows(2)
            .any(|w| w == ["--hostname", "git.corp.example"]));
    }

    #[test]
    fn parses_full_pr_feedback_and_redacts_secrets() {
        let fake_token = format!("ghp_{}", "a".repeat(36));
        let payload = serde_json::json!({
            "data": {
                "repository": {
                    "pullRequest": {
                        "reviewThreads": {
                            "pageInfo": { "hasNextPage": false, "endCursor": null },
                            "nodes": [
                                {
                                    "id": "PRRT_1",
                                    "path": "src/auth.ts",
                                    "line": 42,
                                    "originalLine": 42,
                                    "startLine": 40,
                                    "originalStartLine": 40,
                                    "diffSide": "RIGHT",
                                    "isResolved": false,
                                    "isOutdated": false,
                                    "comments": {
                                        "pageInfo": { "hasNextPage": false },
                                        "nodes": [
                                            {
                                                "id": "PRRC_1",
                                                "body": format!("Avoid hardcoding {fake_token} here"),
                                                "diffHunk": format!("@@ -39,4 +40,4 @@\n+const token = \"{fake_token}\";"),
                                                "createdAt": "2026-12-01T10:00:00Z",
                                                "url": "https://github.com/acme/repo/pull/7#discussion_r1",
                                                "author": { "login": "alice" }
                                            }
                                        ]
                                    }
                                },
                                {
                                    "id": "PRRT_2",
                                    "path": "src/legacy.ts",
                                    "line": null,
                                    "originalLine": 18,
                                    "startLine": null,
                                    "originalStartLine": null,
                                    "diffSide": "LEFT",
                                    "isResolved": true,
                                    "isOutdated": true,
                                    "comments": {
                                        "pageInfo": { "hasNextPage": false },
                                        "nodes": [
                                            {
                                                "id": "PRRC_2",
                                                "body": "Old comment on removed line",
                                                "diffHunk": "@@ -15,5 +15,2 @@\n-oldLine();",
                                                "createdAt": "2026-12-01T09:00:00Z",
                                                "url": "https://github.com/acme/repo/pull/7#discussion_r2",
                                                "author": { "login": "bob" }
                                            }
                                        ]
                                    }
                                }
                            ]
                        },
                        "comments": {
                            "pageInfo": { "hasNextPage": false },
                            "nodes": [
                                {
                                    "id": "IC_1",
                                    "body": "Looks good overall",
                                    "createdAt": "2026-12-01T11:00:00Z",
                                    "url": "https://github.com/acme/repo/pull/7#issuecomment-1",
                                    "author": { "login": "carol" }
                                }
                            ]
                        },
                        "reviews": {
                            "pageInfo": { "hasNextPage": false },
                            "nodes": [
                                {
                                    "id": "PRR_1",
                                    "state": "CHANGES_REQUESTED",
                                    "body": "Please fix token leak",
                                    "submittedAt": "2026-12-01T10:05:00Z",
                                    "url": "https://github.com/acme/repo/pull/7#pullrequestreview-1",
                                    "author": { "login": "alice" }
                                }
                            ]
                        },
                        "commits": {
                            "nodes": [
                                {
                                    "commit": {
                                        "statusCheckRollup": {
                                            "contexts": {
                                                "pageInfo": { "hasNextPage": false },
                                                "nodes": [
                                                    {
                                                        "__typename": "CheckRun",
                                                        "name": "cargo test",
                                                        "status": "COMPLETED",
                                                        "conclusion": "FAILURE",
                                                        "detailsUrl": "https://github.com/acme/repo/runs/1",
                                                        "checkSuite": { "app": { "name": "GitHub Actions" } }
                                                    },
                                                    {
                                                        "__typename": "StatusContext",
                                                        "context": "ci/lint",
                                                        "state": "SUCCESS",
                                                        "targetUrl": "https://ci.example/1"
                                                    }
                                                ]
                                            }
                                        }
                                    }
                                }
                            ]
                        }
                    }
                }
            }
        })
        .to_string();

        let fb = execute_pr_feedback_fetch(7, |_q, _vars| Ok(payload.clone())).unwrap();
        assert_eq!(fb.number, 7);
        assert_eq!(fb.review_threads.len(), 2);
        assert!(!fb.threads_truncated);
        assert!(fb.partial_data_notice.is_none());
        assert!(fb.redacted_secrets >= 2);
        assert!(!fb.review_threads[0].comments[0].body.contains(&fake_token));
        assert!(!fb.review_threads[0].comments[0]
            .diff_hunk
            .contains(&fake_token));
        assert_eq!(fb.review_threads[0].line, Some(42));
        assert_eq!(fb.review_threads[0].diff_side, "RIGHT");
        assert!(fb.review_threads[1].is_resolved);
        assert!(fb.review_threads[1].is_outdated);
        assert_eq!(fb.review_threads[1].line, None);
        assert_eq!(fb.review_threads[1].original_line, Some(18));
        assert_eq!(fb.comments.len(), 1);
        assert_eq!(fb.reviews.len(), 1);
        assert_eq!(fb.checks.len(), 2);
        assert_eq!(fb.checks[0].name, "cargo test");
        assert_eq!(fb.checks[0].conclusion, "FAILURE");
        assert_eq!(fb.checks[1].name, "ci/lint");
        assert_eq!(fb.checks[1].conclusion, "SUCCESS");
    }

    #[test]
    fn degrades_gracefully_on_ghes_missing_field_error() {
        let mut calls = 0usize;
        let fb = execute_pr_feedback_fetch(12, |query, _vars| {
            calls += 1;
            if calls == 1 {
                assert!(query.contains("isOutdated"));
                return Ok(serde_json::json!({
                    "data": null,
                    "errors": [{ "message": "Field 'isOutdated' doesn't exist on type 'PullRequestReviewThread'" }]
                })
                .to_string());
            }
            assert!(!query.contains("isOutdated"));
            Ok(serde_json::json!({
                "data": {
                    "repository": {
                        "pullRequest": {
                            "reviewThreads": {
                                "pageInfo": { "hasNextPage": false, "endCursor": null },
                                "nodes": [
                                    {
                                        "id": "PRRT_LEGACY",
                                        "path": "src/main.rs",
                                        "line": 10,
                                        "originalLine": 10,
                                        "isResolved": false,
                                        "comments": {
                                            "pageInfo": { "hasNextPage": false },
                                            "nodes": [
                                                {
                                                    "id": "PRRC_LEGACY",
                                                    "body": "Check error handling",
                                                    "diffHunk": "@@ -8,4 +8,4 @@",
                                                    "createdAt": "2026-12-01T10:00:00Z",
                                                    "url": "https://ghes.corp/acme/repo/pull/12#r1",
                                                    "author": { "login": "dana" }
                                                }
                                            ]
                                        }
                                    }
                                ]
                            },
                            "comments": { "pageInfo": { "hasNextPage": false }, "nodes": [] },
                            "reviews": { "pageInfo": { "hasNextPage": false }, "nodes": [] }
                        }
                    }
                }
            })
            .to_string())
        })
        .unwrap();

        assert_eq!(calls, 2);
        assert_eq!(fb.review_threads.len(), 1);
        assert_eq!(fb.review_threads[0].path, "src/main.rs");
        let notice = fb
            .partial_data_notice
            .expect("expected partial_data_notice");
        assert!(notice.contains("Partial PR feedback"));
        assert!(notice.contains("isOutdated"));
    }

    #[test]
    fn caps_thread_pagination_and_marks_truncated() {
        let mut calls = 0usize;
        let fb = execute_pr_feedback_fetch(99, |_query, vars| {
            calls += 1;
            if calls == 2 {
                assert_eq!(vars, &[("after", "CUR_1")]);
            }
            Ok(serde_json::json!({
                "data": {
                    "repository": {
                        "pullRequest": {
                            "reviewThreads": {
                                "pageInfo": { "hasNextPage": true, "endCursor": format!("CUR_{calls}") },
                                "nodes": [
                                    {
                                        "id": format!("PRRT_{calls}"),
                                        "path": "src/lib.rs",
                                        "line": calls as u64,
                                        "originalLine": calls as u64,
                                        "diffSide": "RIGHT",
                                        "isResolved": false,
                                        "isOutdated": false,
                                        "comments": { "pageInfo": { "hasNextPage": false }, "nodes": [] }
                                    }
                                ]
                            },
                            "comments": { "pageInfo": { "hasNextPage": false }, "nodes": [] },
                            "reviews": { "pageInfo": { "hasNextPage": false }, "nodes": [] }
                        }
                    }
                }
            })
            .to_string())
        })
        .unwrap();

        assert_eq!(calls, MAX_PR_FEEDBACK_THREAD_PAGES);
        assert_eq!(fb.review_threads.len(), 2);
        assert!(fb.threads_truncated);
    }
}
