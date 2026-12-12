//! Pull request discussion threads (`gh api graphql`) and inline review
//! publishing (`POST repos/{owner}/{repo}/pulls/{number}/reviews`).

use crate::engine::git_cli::validate_repo;
use crate::engine::process::run_command_in_with_stdin;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

use super::{safe_http_url, PR_BODY_DISPLAY_BYTES};
use crate::github::{
    api_host_flags, bounded_error, capture_gh_graphql, discover_github_remote,
    gh_api_error_message, gh_unavailable_reason, probe_gh_cli, sanitize_gh_body,
    validate_gh_body, GitHubRepoRef, PrReviewVerdict,
};

/// One issue comment or inline review thread comment on a pull request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestComment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub created_at: String,
    pub url: String,
}

/// One submitted top-level pull request review summary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestReviewSummary {
    pub id: String,
    pub author: String,
    pub state: String,
    pub body: String,
    pub submitted_at: String,
    pub url: String,
}

/// One inline review thread anchored to a file and line in a pull request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestReviewThread {
    pub id: String,
    pub path: String,
    pub line: Option<u64>,
    pub original_line: Option<u64>,
    /// GitHub diff side: `LEFT` or `RIGHT`.
    pub side: String,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub comments: Vec<PullRequestComment>,
}

/// Full discussion payload for one pull request, lazily loaded via `gh api graphql`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestThreads {
    pub number: u64,
    pub comments: Vec<PullRequestComment>,
    pub reviews: Vec<PullRequestReviewSummary>,
    pub review_threads: Vec<PullRequestReviewThread>,
    pub truncated: bool,
}

fn truncate_display_body(raw: &str) -> String {
    let clean = sanitize_gh_body(raw);
    if clean.len() <= PR_BODY_DISPLAY_BYTES {
        return clean;
    }
    let mut cut = PR_BODY_DISPLAY_BYTES;
    while !clean.is_char_boundary(cut) {
        cut -= 1;
    }
    clean[..cut].to_string()
}

/// GraphQL query for PR issue comments, top-level reviews, and inline review threads.
/// `number` is a validated `u64`, so interpolating it directly is injection-safe and
/// lets us call `capture_gh_graphql` (which pins `owner`, `name`, and `api_host_flags`).
pub fn pr_threads_graphql_query(number: u64) -> String {
    format!(
        "query($owner: String!, $name: String!) {{\n\
  repository(owner: $owner, name: $name) {{\n\
    pullRequest(number: {number}) {{\n\
      comments(first: 100) {{\n\
        pageInfo {{ hasNextPage }}\n\
        nodes {{ id author {{ login }} body createdAt url }}\n\
      }}\n\
      reviews(first: 100) {{\n\
        pageInfo {{ hasNextPage }}\n\
        nodes {{ id author {{ login }} state body submittedAt url }}\n\
      }}\n\
      reviewThreads(first: 100) {{\n\
        pageInfo {{ hasNextPage }}\n\
        nodes {{\n\
          id\n\
          isResolved\n\
          isOutdated\n\
          path\n\
          line\n\
          originalLine\n\
          diffSide\n\
          comments(first: 50) {{\n\
            pageInfo {{ hasNextPage }}\n\
            nodes {{ id author {{ login }} body createdAt url }}\n\
          }}\n\
        }}\n\
      }}\n\
    }}\n\
  }}\n\
}}"
    )
}

fn parse_graphql_comment(node: &Value) -> Option<PullRequestComment> {
    let obj = node.as_object()?;
    let id = obj
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let author = obj
        .get("author")
        .and_then(|a| a.get("login"))
        .and_then(|v| v.as_str())
        .unwrap_or("ghost")
        .to_string();
    let body = obj
        .get("body")
        .and_then(|v| v.as_str())
        .map(truncate_display_body)
        .unwrap_or_default();
    let created_at = obj
        .get("createdAt")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let url = obj
        .get("url")
        .and_then(|v| v.as_str())
        .map(safe_http_url)
        .unwrap_or_default();
    Some(PullRequestComment {
        id,
        author,
        body,
        created_at,
        url,
    })
}

pub fn parse_pr_threads(number: u64, raw: &str) -> Result<PullRequestThreads, String> {
    let root: Value = serde_json::from_str(raw.trim())
        .map_err(|e| format!("could not parse gh pull-request discussion: {e}"))?;
    if let Some(errors) = root.get("errors").and_then(|v| v.as_array()) {
        if !errors.is_empty() {
            let msg = errors
                .iter()
                .filter_map(|e| e.get("message").and_then(|m| m.as_str()))
                .collect::<Vec<_>>()
                .join("; ");
            if !msg.is_empty() {
                return Err(bounded_error(msg));
            }
        }
    }
    let pr = root
        .get("data")
        .and_then(|d| d.get("repository"))
        .and_then(|r| r.get("pullRequest"))
        .and_then(|p| p.as_object())
        .ok_or_else(|| format!("Pull request #{number} was not found"))?;

    let mut truncated = false;
    let comments_conn = pr.get("comments");
    if comments_conn
        .and_then(|c| c.get("pageInfo"))
        .and_then(|p| p.get("hasNextPage"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        truncated = true;
    }
    let comments = comments_conn
        .and_then(|c| c.get("nodes"))
        .and_then(|n| n.as_array())
        .map(|arr| arr.iter().filter_map(parse_graphql_comment).collect())
        .unwrap_or_default();

    let reviews_conn = pr.get("reviews");
    if reviews_conn
        .and_then(|c| c.get("pageInfo"))
        .and_then(|p| p.get("hasNextPage"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        truncated = true;
    }
    let reviews = reviews_conn
        .and_then(|c| c.get("nodes"))
        .and_then(|n| n.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|node| {
                    let obj = node.as_object()?;
                    Some(PullRequestReviewSummary {
                        id: obj
                            .get("id")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string(),
                        author: obj
                            .get("author")
                            .and_then(|a| a.get("login"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("ghost")
                            .to_string(),
                        state: obj
                            .get("state")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string(),
                        body: obj
                            .get("body")
                            .and_then(|v| v.as_str())
                            .map(truncate_display_body)
                            .unwrap_or_default(),
                        submitted_at: obj
                            .get("submittedAt")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string(),
                        url: obj
                            .get("url")
                            .and_then(|v| v.as_str())
                            .map(safe_http_url)
                            .unwrap_or_default(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let threads_conn = pr.get("reviewThreads");
    if threads_conn
        .and_then(|c| c.get("pageInfo"))
        .and_then(|p| p.get("hasNextPage"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        truncated = true;
    }
    let review_threads = threads_conn
        .and_then(|c| c.get("nodes"))
        .and_then(|n| n.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|node| {
                    let obj = node.as_object()?;
                    let thread_comments_conn = obj.get("comments");
                    if thread_comments_conn
                        .and_then(|c| c.get("pageInfo"))
                        .and_then(|p| p.get("hasNextPage"))
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                    {
                        truncated = true;
                    }
                    let thread_comments: Vec<PullRequestComment> = thread_comments_conn
                        .and_then(|c| c.get("nodes"))
                        .and_then(|n| n.as_array())
                        .map(|list| list.iter().filter_map(parse_graphql_comment).collect())
                        .unwrap_or_default();
                    let raw_side = obj
                        .get("diffSide")
                        .and_then(|v| v.as_str())
                        .unwrap_or("RIGHT");
                    let side = if raw_side.eq_ignore_ascii_case("LEFT") {
                        "LEFT".to_string()
                    } else {
                        "RIGHT".to_string()
                    };
                    Some(PullRequestReviewThread {
                        id: obj
                            .get("id")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string(),
                        path: obj
                            .get("path")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string(),
                        line: obj.get("line").and_then(|v| v.as_u64()),
                        original_line: obj.get("originalLine").and_then(|v| v.as_u64()),
                        side,
                        is_resolved: obj
                            .get("isResolved")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false),
                        is_outdated: obj
                            .get("isOutdated")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false),
                        comments: thread_comments,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(PullRequestThreads {
        number,
        comments,
        reviews,
        review_threads,
        truncated,
    })
}

/// Fetches issue comments, reviews, and inline review threads via `gh api graphql`. Read-only.
pub fn fetch_pull_request_threads(
    repo_path: &str,
    number: u64,
) -> Result<PullRequestThreads, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let _repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let query = pr_threads_graphql_query(number);
    let out = capture_gh_graphql(&remote, &query, Duration::from_secs(45))
        .map_err(|e| e.wrap(|m| bounded_error(m.to_string())))?;
    let stdout = out.stdout_text();
    if !out.success {
        let has_body = serde_json::from_str::<Value>(stdout.trim())
            .is_ok_and(|v| v.get("data").is_some() || v.get("errors").is_some());
        if !has_body {
            return Err(bounded_error(gh_api_error_message(&out)).into());
        }
    }
    parse_pr_threads(number, &stdout).map_err(CommandError::from)
}

/// One inline review comment anchored to a file, line, and GitHub diff side (`LEFT` or `RIGHT`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrInlineReviewComment {
    pub path: String,
    pub line: u64,
    pub side: String,
    pub body: String,
}

/// Input payload for `cmd_github_pr_submit_review` (`POST repos/{owner}/{repo}/pulls/{number}/reviews`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrSubmitReviewInput {
    pub number: u64,
    pub verdict: PrReviewVerdict,
    pub body: String,
    pub head_oid: String,
    pub comments: Vec<PrInlineReviewComment>,
}

/// Exact `gh api` argv for publishing a pull request review with inline comments.
/// Uses `api_host_flags(remote)` and never passes `--repo`.
pub fn pr_submit_review_argv(
    remote: &GitHubRepoRef,
    number: u64,
) -> Result<Vec<String>, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let endpoint = format!(
        "repos/{}/{}/pulls/{number}/reviews",
        remote.owner, remote.name
    );
    let mut args = vec![
        "gh".to_string(),
        "api".to_string(),
        "--method".to_string(),
        "POST".to_string(),
        endpoint,
        "-H".to_string(),
        "Accept: application/vnd.github+json".to_string(),
        "-H".to_string(),
        "X-GitHub-Api-Version: 2022-11-28".to_string(),
        "--input".to_string(),
        "-".to_string(),
    ];
    args.extend(api_host_flags(remote));
    Ok(args)
}

/// Validates and serializes the JSON request body for `POST /pulls/{number}/reviews`,
/// pinning `commit_id` to `head_oid` so stale line anchors fail safely.
pub fn build_pr_submit_review_payload(
    input: &PrSubmitReviewInput,
) -> Result<Vec<u8>, CommandError> {
    if input.number == 0 {
        return Err("Invalid pull request number".into());
    }
    if !matches!(input.head_oid.len(), 40 | 64)
        || !input.head_oid.chars().all(|c| c.is_ascii_hexdigit())
    {
        return Err(
            "Inline review submission needs the head commit the pull request was reviewed at"
                .into(),
        );
    }
    validate_gh_body("Review", &input.body)?;
    if !matches!(input.verdict, PrReviewVerdict::Approve)
        && input.body.trim().is_empty()
        && input.comments.is_empty()
    {
        return Err(
            "A review that comments or requests changes needs a summary or at least one inline comment"
                .into(),
        );
    }
    let mut validated_comments = Vec::with_capacity(input.comments.len());
    for comment in &input.comments {
        let path = comment.path.trim();
        if path.is_empty() {
            return Err("Inline comment path must not be empty".into());
        }
        if comment.line == 0 {
            return Err(
                format!("Inline comment on `{path}` must specify a line number > 0").into(),
            );
        }
        let side = match comment.side.as_str() {
            "LEFT" => "LEFT",
            "RIGHT" => "RIGHT",
            other => {
                return Err(
                    format!("Inline comment side must be LEFT or RIGHT (got `{other}`)").into(),
                )
            }
        };
        if comment.body.trim().is_empty() {
            return Err(format!(
                "Inline comment on `{path}:{}` must not be empty",
                comment.line
            )
            .into());
        }
        validate_gh_body("Inline review comment", &comment.body)?;
        validated_comments.push(serde_json::json!({
            "path": path,
            "line": comment.line,
            "side": side,
            "body": comment.body,
        }));
    }
    let event = match input.verdict {
        PrReviewVerdict::Approve => "APPROVE",
        PrReviewVerdict::RequestChanges => "REQUEST_CHANGES",
        PrReviewVerdict::Comment => "COMMENT",
    };
    let mut payload = serde_json::json!({
        "commit_id": input.head_oid,
        "event": event,
        "body": input.body,
    });
    if !validated_comments.is_empty() {
        payload["comments"] = Value::Array(validated_comments);
    }
    serde_json::to_vec(&payload)
        .map_err(|e| CommandError::from(format!("Could not serialize review payload: {e}")))
}

/// Runs the exact `gh api` argv that [`pr_submit_review_argv`] built and the policy gate judged.
pub fn run_pr_submit_review(
    repo_path: &str,
    argv: &[String],
    payload: &[u8],
) -> Result<String, CommandError> {
    let repo = validate_repo(repo_path)?;
    if argv.first().map(String::as_str) != Some("gh")
        || argv.get(1).map(String::as_str) != Some("api")
        || argv.get(2).map(String::as_str) != Some("--method")
        || argv.get(3).map(String::as_str) != Some("POST")
    {
        return Err("Not a pull-request review API command".into());
    }
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let refs: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
    let stdout =
        run_command_in_with_stdin("gh", &refs, Duration::from_secs(120), Some(&repo), payload)
            .map_err(|e| e.wrap(|m| bounded_error(m.to_string())))?;
    let text = String::from_utf8_lossy(&stdout);
    if let Ok(val) = serde_json::from_str::<Value>(text.trim()) {
        if let Some(url) = val.get("html_url").and_then(|v| v.as_str()) {
            if !url.is_empty() {
                return Ok(format!("Published review: {url}"));
            }
        }
    }
    Ok("Review published.".to_string())
}
