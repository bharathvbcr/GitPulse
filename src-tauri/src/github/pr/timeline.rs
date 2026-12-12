//! Paginated pull request conversation timeline (`gh api graphql`).

use crate::engine::git_cli::validate_repo;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

use super::safe_http_url;
use crate::github::{
    api_host_flags, bounded_error, capture_gh_args, discover_github_remote, gh_unavailable_reason,
    probe_gh_cli, sanitize_gh_body, sanitize_gh_title, GitHubRepoRef, MAX_GH_ERROR_BYTES,
};

/// Cap on each pull request timeline item body returned to the WebView.
pub const PR_TIMELINE_BODY_BYTES: usize = 8 * 1024;
/// Default page size for pull request timeline queries.
pub const PR_TIMELINE_DEFAULT_PER_PAGE: u32 = 30;
/// Maximum page size allowed per GraphQL timeline request.
pub const PR_TIMELINE_MAX_PER_PAGE: u32 = 50;
/// Maximum length accepted for an opaque GraphQL pagination cursor.
const MAX_TIMELINE_CURSOR_BYTES: usize = 256;

/// One chronological conversation entry (comment or review) on a pull request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestTimelineItem {
    pub id: String,
    /// `"comment"` or `"review"`.
    pub kind: String,
    pub author: String,
    /// Review verdict (`APPROVED`, `CHANGES_REQUESTED`, `COMMENTED`, `DISMISSED`, `PENDING`)
    /// when `kind == "review"`; empty for `kind == "comment"`.
    pub state: String,
    pub body: String,
    pub body_truncated: bool,
    pub created_at: String,
    pub url: String,
    pub commit_oid: String,
    pub is_minimized: bool,
}

/// A pending reviewer requested on a pull request (user, team, or bot).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestReviewer {
    pub name: String,
    /// `"user"` | `"team"` | `"bot"`.
    pub kind: String,
}

/// One paginated slice of a pull request's conversation timeline.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestTimelinePage {
    pub number: u64,
    pub items: Vec<PullRequestTimelineItem>,
    pub requested_reviewers: Vec<PullRequestReviewer>,
    pub total_count: u64,
    pub has_next_page: bool,
    pub end_cursor: Option<String>,
}

const PR_TIMELINE_GRAPHQL_QUERY: &str = r#"query($owner: String!, $name: String!, $number: Int!, $first: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      reviewRequests(first: 50) {
        nodes {
          requestedReviewer {
            __typename
            ... on User { login }
            ... on Team { name slug }
            ... on Bot { login }
            ... on Mannequin { login }
          }
        }
      }
      timelineItems(first: $first, after: $after, itemTypes: [ISSUE_COMMENT, PULL_REQUEST_REVIEW]) {
        totalCount
        pageInfo {
          hasNextPage
          endCursor
        }
        nodes {
          __typename
          ... on IssueComment {
            id
            author { login }
            body
            createdAt
            url
            isMinimized
          }
          ... on PullRequestReview {
            id
            author { login }
            body
            state
            submittedAt
            createdAt
            url
            commit { oid }
          }
        }
      }
    }
  }
}"#;

/// Validates a GraphQL pagination cursor before placing it in argv.
fn validate_timeline_cursor(cursor: &str) -> Result<String, String> {
    let trimmed = cursor.trim();
    if trimmed.is_empty() {
        return Err("Timeline cursor must not be empty".into());
    }
    if trimmed.len() > MAX_TIMELINE_CURSOR_BYTES {
        return Err(format!(
            "Timeline cursor exceeds {MAX_TIMELINE_CURSOR_BYTES} bytes"
        ));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("Timeline cursor contains control characters".into());
    }
    Ok(trimmed.to_string())
}

/// Pure argv builder for `gh api graphql` fetching one page of a PR's timeline.
///
/// String inputs (`owner`, `name`, `query`, `after`) go via `-f` (never `-F`),
/// while validated integers (`number`, `first`) use `-F` so GraphQL receives
/// `Int!` values without any risk of `@file` interpolation.
pub fn pr_timeline_graphql_args(
    remote: &GitHubRepoRef,
    number: u64,
    cursor: Option<&str>,
    per_page: Option<u32>,
) -> Result<Vec<String>, String> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let first = per_page
        .unwrap_or(PR_TIMELINE_DEFAULT_PER_PAGE)
        .clamp(1, PR_TIMELINE_MAX_PER_PAGE);
    let mut args = vec![
        "api".to_string(),
        "graphql".to_string(),
        "-f".to_string(),
        format!("owner={}", remote.owner),
        "-f".to_string(),
        format!("name={}", remote.name),
        "-F".to_string(),
        format!("number={number}"),
        "-F".to_string(),
        format!("first={first}"),
        "-f".to_string(),
        format!("query={PR_TIMELINE_GRAPHQL_QUERY}"),
    ];
    if let Some(raw_cursor) = cursor {
        let valid = validate_timeline_cursor(raw_cursor)?;
        args.push("-f".to_string());
        args.push(format!("after={valid}"));
    }
    args.extend(api_host_flags(remote));
    Ok(args)
}

fn cap_timeline_body(raw: &str) -> (String, bool) {
    let clean = sanitize_gh_body(raw);
    if clean.len() <= PR_TIMELINE_BODY_BYTES {
        return (clean, false);
    }
    let mut cut = PR_TIMELINE_BODY_BYTES;
    while cut > 0 && !clean.is_char_boundary(cut) {
        cut -= 1;
    }
    (clean[..cut].to_string(), true)
}

/// Parses the GraphQL response from [`pr_timeline_graphql_args`].
pub fn parse_pr_timeline(number: u64, stdout: &[u8]) -> Result<PullRequestTimelinePage, String> {
    let root: Value = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse gh pull-request timeline: {e}"))?;

    let pr = root
        .pointer("/data/repository/pullRequest")
        .filter(|v| !v.is_null());

    let Some(pr) = pr else {
        if let Some(msg) = root
            .pointer("/errors/0/message")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            return Err(bounded_error(msg.to_string()));
        }
        return Err(format!(
            "Pull request #{number} was not found in timeline response"
        ));
    };

    let mut requested_reviewers = Vec::new();
    if let Some(nodes) = pr
        .pointer("/reviewRequests/nodes")
        .and_then(|v| v.as_array())
    {
        for node in nodes {
            let Some(reviewer) = node.get("requestedReviewer").and_then(|v| v.as_object()) else {
                continue;
            };
            let typename = reviewer
                .get("__typename")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            match typename {
                "Team" => {
                    let name = reviewer
                        .get("slug")
                        .or_else(|| reviewer.get("name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim();
                    if !name.is_empty() {
                        requested_reviewers.push(PullRequestReviewer {
                            name: sanitize_gh_title(name),
                            kind: "team".to_string(),
                        });
                    }
                }
                "Bot" => {
                    if let Some(login) = reviewer
                        .get("login")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        requested_reviewers.push(PullRequestReviewer {
                            name: sanitize_gh_title(login),
                            kind: "bot".to_string(),
                        });
                    }
                }
                _ => {
                    if let Some(login) = reviewer
                        .get("login")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        requested_reviewers.push(PullRequestReviewer {
                            name: sanitize_gh_title(login),
                            kind: "user".to_string(),
                        });
                    }
                }
            }
        }
    }

    let timeline = pr.get("timelineItems");
    let total_count = timeline
        .and_then(|t| t.get("totalCount"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let has_next_page = timeline
        .and_then(|t| t.pointer("/pageInfo/hasNextPage"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let end_cursor = timeline
        .and_then(|t| t.pointer("/pageInfo/endCursor"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from);

    let mut items = Vec::new();
    if let Some(nodes) = timeline
        .and_then(|t| t.get("nodes"))
        .and_then(|v| v.as_array())
    {
        for (idx, node) in nodes.iter().enumerate() {
            let Some(obj) = node.as_object() else {
                continue;
            };
            let typename = obj.get("__typename").and_then(|v| v.as_str()).unwrap_or("");
            let kind = match typename {
                "IssueComment" => "comment",
                "PullRequestReview" => "review",
                _ => continue,
            };
            let id = obj
                .get("id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| format!("{kind}-{number}-{idx}"));
            let author = node
                .pointer("/author/login")
                .and_then(|v| v.as_str())
                .map(sanitize_gh_title)
                .unwrap_or_default();
            let raw_body = obj.get("body").and_then(|v| v.as_str()).unwrap_or("");
            let (body, body_truncated) = cap_timeline_body(raw_body);
            let state = if kind == "review" {
                obj.get("state")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_ascii_uppercase()
            } else {
                String::new()
            };
            let created_at = obj
                .get("submittedAt")
                .or_else(|| obj.get("createdAt"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let url = obj
                .get("url")
                .and_then(|v| v.as_str())
                .map(safe_http_url)
                .unwrap_or_default();
            let commit_oid = node
                .pointer("/commit/oid")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let is_minimized = obj
                .get("isMinimized")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            items.push(PullRequestTimelineItem {
                id,
                kind: kind.to_string(),
                author,
                state,
                body,
                body_truncated,
                created_at,
                url,
                commit_oid,
                is_minimized,
            });
        }
    }

    Ok(PullRequestTimelinePage {
        number,
        items,
        requested_reviewers,
        total_count,
        has_next_page,
        end_cursor,
    })
}

/// Fetches one paginated slice of a pull request's conversation timeline via
/// `gh api graphql`. Read-only and bounded to prevent rate-limit spikes.
pub fn fetch_pull_request_timeline(
    repo_path: &str,
    number: u64,
    cursor: Option<&str>,
    per_page: Option<u32>,
) -> Result<PullRequestTimelinePage, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let _repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let args = pr_timeline_graphql_args(&remote, number, cursor, per_page)?;
    let output = capture_gh_args(&args, Duration::from_secs(45))?;
    if !output.success {
        let err = crate::engine::process::byte_tail(&output.stderr, MAX_GH_ERROR_BYTES);
        return Err(if err.is_empty() {
            format!("gh exited {}", output.status_code).into()
        } else {
            err.trim().to_string().into()
        });
    }
    parse_pr_timeline(number, &output.stdout).map_err(CommandError::from)
}
