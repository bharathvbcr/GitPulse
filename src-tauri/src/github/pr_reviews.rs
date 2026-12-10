//! Live pull request inline review comments and server-synced pending reviews.
//!
//! Talks to GitHub through `gh api` (pinned to the repository's remote host
//! via [`super::api_host_flags`]) and stages every JSON request body in a
//! private temporary file removed on drop so payloads never travel on argv
//! and never linger on disk on error or gate refusal.
//!
//! GitHub permits at most one `PENDING` review per authenticated user on a
//! pull request. Before creating a new pending review, the backend queries
//! existing reviews so subsequent comments attach to the active pending
//! review via GraphQL `addPullRequestReviewThread` instead of failing with
//! HTTP 422.

use super::{
    api_host_flags, bounded_error, gh_unavailable_reason, probe_gh_cli, validate_gh_body,
    GitHubRepoRef, PrReviewVerdict,
};
use crate::engine::git_cli::validate_repo;
use crate::engine::process::run_command_in;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const API_READ_TIMEOUT: Duration = Duration::from_secs(45);
const API_WRITE_TIMEOUT: Duration = Duration::from_secs(90);

const ADD_PENDING_THREAD_MUTATION: &str = r#"mutation($reviewId: ID!, $path: String!, $line: Int!, $side: DiffSide!, $body: String!) {
  addPullRequestReviewThread(input: {
    pullRequestReviewId: $reviewId,
    path: $path,
    line: $line,
    side: $side,
    body: $body
  }) {
    thread {
      id
    }
  }
}"#;

/// One remote inline review comment on a pull request diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestReviewComment {
    pub id: u64,
    pub review_id: Option<u64>,
    pub in_reply_to_id: Option<u64>,
    pub path: String,
    pub line: Option<u64>,
    pub start_line: Option<u64>,
    /// `"LEFT"` (old/deleted side) or `"RIGHT"` (new/context side).
    pub side: String,
    pub body: String,
    pub author: String,
    pub created_at: String,
    pub updated_at: String,
    pub html_url: String,
    /// True when this comment belongs to the authenticated user's active
    /// `PENDING` review and has not yet been submitted to the PR timeline.
    pub is_pending: bool,
}

/// The authenticated user's active server-side `PENDING` review on a PR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingPullRequestReview {
    pub id: u64,
    pub node_id: String,
    pub author: String,
    pub body: String,
    pub commit_id: String,
    pub comment_count: usize,
}

/// Combined remote review state for a pull request's Files tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestReviewState {
    pub number: u64,
    pub comments: Vec<PullRequestReviewComment>,
    pub pending_review: Option<PendingPullRequestReview>,
}

/// Outcome of adding a comment to a pending review (creating one if none existed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingReviewMutationResult {
    pub review_id: u64,
    pub created_review: bool,
}

/// Private temporary file holding a JSON request payload for `gh api --input`.
///
/// Removed unconditionally on [`Drop`] so staged comment text never persists
/// across success, command failure, timeout, or command-gate refusal.
pub struct JsonPayloadFile {
    path: PathBuf,
}

static PAYLOAD_SEQ: AtomicU64 = AtomicU64::new(0);

impl JsonPayloadFile {
    /// Creates a new private JSON file in `dir` with `0o600` permissions on
    /// Unix and `create_new(true)` everywhere to prevent symlink races.
    pub fn create_in(dir: &Path, payload: &serde_json::Value) -> Result<Self, CommandError> {
        let bytes = serde_json::to_vec(payload)
            .map_err(|e| CommandError::plain(format!("Could not serialize GitHub payload: {e}")))?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = dir.join(format!(
            "waylode-gh-api-{}-{nanos:x}-{}.json",
            std::process::id(),
            PAYLOAD_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&path)
            .map_err(|e| CommandError::plain(format!("Could not stage GitHub payload: {e}")))?;
        // Guard owns the path immediately so a failed write still unlinks it.
        let guard = Self { path };
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(|e| CommandError::plain(format!("Could not stage GitHub payload: {e}")))?;
        Ok(guard)
    }

    /// Stages a JSON payload in the OS temporary directory.
    pub fn create(payload: &serde_json::Value) -> Result<Self, CommandError> {
        Self::create_in(&std::env::temp_dir(), payload)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for JsonPayloadFile {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                log::warn!(
                    target: "github",
                    "could not remove staged gh api payload: {error}"
                );
            }
        }
    }
}

/// Validates a pull request number before any network or gate call.
pub fn validate_pr_number(number: u64) -> Result<(), CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    Ok(())
}

/// Validates a review id before any network or gate call.
pub fn validate_review_id(review_id: u64) -> Result<(), CommandError> {
    if review_id == 0 {
        return Err("Invalid pull request review id".into());
    }
    Ok(())
}

/// Validates a full Git commit SHA (SHA-1 40 hex or SHA-256 64 hex).
pub fn validate_commit_oid(commit_id: &str) -> Result<(), CommandError> {
    if !matches!(commit_id.len(), 40 | 64) || !commit_id.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("Comment needs the full head commit SHA the pull request was loaded at".into());
    }
    Ok(())
}

/// Validates a repository-relative diff file path.
pub fn validate_diff_path(path: &str) -> Result<(), CommandError> {
    if path.trim().is_empty() {
        return Err("Diff file path is required".into());
    }
    if path.chars().any(|c| c.is_control()) {
        return Err("Diff file path must not contain control characters".into());
    }
    Ok(())
}

/// Validates a 1-indexed diff line number.
pub fn validate_diff_line(line: u64) -> Result<(), CommandError> {
    if line == 0 {
        return Err("Diff line number must be at least 1".into());
    }
    Ok(())
}

/// Normalizes and validates a GitHub diff side (`"LEFT"` or `"RIGHT"`).
pub fn validate_diff_side(side: &str) -> Result<&'static str, CommandError> {
    match side {
        "LEFT" => Ok("LEFT"),
        "RIGHT" => Ok("RIGHT"),
        _ => Err("Diff side must be LEFT or RIGHT".into()),
    }
}

/// Validates a required inline comment body.
pub fn validate_comment_body(body: &str) -> Result<(), CommandError> {
    if body.trim().is_empty() {
        return Err("Comment body cannot be empty".into());
    }
    validate_gh_body("Comment", body).map_err(CommandError::from)
}

/// Validates an inline line-comment request before staging or gating.
pub fn validate_line_comment(
    number: u64,
    commit_id: &str,
    path: &str,
    line: u64,
    side: &str,
    body: &str,
) -> Result<&'static str, CommandError> {
    validate_pr_number(number)?;
    validate_commit_oid(commit_id)?;
    validate_diff_path(path)?;
    validate_diff_line(line)?;
    let normalized_side = validate_diff_side(side)?;
    validate_comment_body(body)?;
    Ok(normalized_side)
}

fn rest_endpoint(remote: &GitHubRepoRef, tail: &str) -> String {
    format!("repos/{}/{}/{tail}", remote.owner, remote.name)
}

/// Builds a host-pinned `gh api` GET argv (without `"gh"`).
pub fn pr_review_comments_get_args(remote: &GitHubRepoRef, number: u64) -> Vec<String> {
    let mut args = vec![
        "api".to_string(),
        rest_endpoint(remote, &format!("pulls/{number}/comments?per_page=100")),
    ];
    args.extend(api_host_flags(remote));
    args
}

/// Builds a host-pinned `gh api` GET argv for listing PR reviews (without `"gh"`).
pub fn pr_reviews_get_args(remote: &GitHubRepoRef, number: u64) -> Vec<String> {
    let mut args = vec![
        "api".to_string(),
        rest_endpoint(remote, &format!("pulls/{number}/reviews?per_page=100")),
    ];
    args.extend(api_host_flags(remote));
    args
}

/// Builds a host-pinned `gh api` GET argv for comments on one review (without `"gh"`).
pub fn pr_review_specific_comments_get_args(
    remote: &GitHubRepoRef,
    number: u64,
    review_id: u64,
) -> Vec<String> {
    let mut args = vec![
        "api".to_string(),
        rest_endpoint(
            remote,
            &format!("pulls/{number}/reviews/{review_id}/comments?per_page=100"),
        ),
    ];
    args.extend(api_host_flags(remote));
    args
}

/// Exact argv (program name included) for posting a single inline PR comment.
pub fn post_single_comment_argv(
    remote: &GitHubRepoRef,
    number: u64,
    payload_path: &Path,
) -> Vec<String> {
    let mut args = vec![
        "gh".to_string(),
        "api".to_string(),
        "--method".to_string(),
        "POST".to_string(),
        rest_endpoint(remote, &format!("pulls/{number}/comments")),
        "--input".to_string(),
        payload_path.to_string_lossy().into_owned(),
    ];
    args.extend(api_host_flags(remote));
    args
}

/// Exact argv (program name included) for creating a new `PENDING` review.
pub fn start_pending_review_argv(
    remote: &GitHubRepoRef,
    number: u64,
    payload_path: &Path,
) -> Vec<String> {
    let mut args = vec![
        "gh".to_string(),
        "api".to_string(),
        "--method".to_string(),
        "POST".to_string(),
        rest_endpoint(remote, &format!("pulls/{number}/reviews")),
        "--input".to_string(),
        payload_path.to_string_lossy().into_owned(),
    ];
    args.extend(api_host_flags(remote));
    args
}

/// Exact argv (program name included) for appending a comment thread to an
/// existing `PENDING` review via GraphQL `addPullRequestReviewThread`.
pub fn add_pending_review_thread_argv(remote: &GitHubRepoRef, payload_path: &Path) -> Vec<String> {
    let mut args = vec![
        "gh".to_string(),
        "api".to_string(),
        "graphql".to_string(),
        "--input".to_string(),
        payload_path.to_string_lossy().into_owned(),
    ];
    args.extend(api_host_flags(remote));
    args
}

/// Exact argv (program name included) for submitting a `PENDING` review.
pub fn submit_pending_review_argv(
    remote: &GitHubRepoRef,
    number: u64,
    review_id: u64,
    payload_path: &Path,
) -> Vec<String> {
    let mut args = vec![
        "gh".to_string(),
        "api".to_string(),
        "--method".to_string(),
        "POST".to_string(),
        rest_endpoint(remote, &format!("pulls/{number}/reviews/{review_id}/events")),
        "--input".to_string(),
        payload_path.to_string_lossy().into_owned(),
    ];
    args.extend(api_host_flags(remote));
    args
}

/// Exact argv (program name included) for discarding a `PENDING` review.
pub fn discard_pending_review_argv(
    remote: &GitHubRepoRef,
    number: u64,
    review_id: u64,
) -> Vec<String> {
    let mut args = vec![
        "gh".to_string(),
        "api".to_string(),
        "--method".to_string(),
        "DELETE".to_string(),
        rest_endpoint(remote, &format!("pulls/{number}/reviews/{review_id}")),
    ];
    args.extend(api_host_flags(remote));
    args
}

/// JSON payload for `POST /repos/{owner}/{repo}/pulls/{number}/comments`.
pub fn single_comment_payload(
    commit_id: &str,
    path: &str,
    line: u64,
    side: &str,
    body: &str,
) -> serde_json::Value {
    serde_json::json!({
        "body": body,
        "commit_id": commit_id,
        "path": path,
        "line": line,
        "side": side,
    })
}

/// JSON payload for `POST /repos/{owner}/{repo}/pulls/{number}/reviews` with
/// no `event` field so GitHub opens a server-side `PENDING` review.
pub fn start_pending_review_payload(
    commit_id: &str,
    path: &str,
    line: u64,
    side: &str,
    body: &str,
) -> serde_json::Value {
    serde_json::json!({
        "commit_id": commit_id,
        "comments": [
            {
                "path": path,
                "line": line,
                "side": side,
                "body": body,
            }
        ],
    })
}

/// JSON payload for `gh api graphql` `addPullRequestReviewThread`.
pub fn add_pending_thread_payload(
    review_node_id: &str,
    path: &str,
    line: u64,
    side: &str,
    body: &str,
) -> serde_json::Value {
    serde_json::json!({
        "query": ADD_PENDING_THREAD_MUTATION,
        "variables": {
            "reviewId": review_node_id,
            "path": path,
            "line": line,
            "side": side,
            "body": body,
        },
    })
}

/// JSON payload for `POST /repos/{owner}/{repo}/pulls/{number}/reviews/{review_id}/events`.
pub fn submit_pending_review_payload(verdict: PrReviewVerdict, body: &str) -> serde_json::Value {
    let event = match verdict {
        PrReviewVerdict::Approve => "APPROVE",
        PrReviewVerdict::RequestChanges => "REQUEST_CHANGES",
        PrReviewVerdict::Comment => "COMMENT",
    };
    if body.trim().is_empty() {
        serde_json::json!({ "event": event })
    } else {
        serde_json::json!({ "event": event, "body": body })
    }
}

#[derive(Debug, Deserialize)]
struct GhUser {
    #[serde(default)]
    login: String,
}

#[derive(Debug, Deserialize)]
struct GhReviewCommentWire {
    id: u64,
    #[serde(default)]
    pull_request_review_id: Option<u64>,
    #[serde(default)]
    in_reply_to_id: Option<u64>,
    #[serde(default)]
    path: String,
    #[serde(default)]
    line: Option<u64>,
    #[serde(default)]
    original_line: Option<u64>,
    #[serde(default)]
    start_line: Option<u64>,
    #[serde(default)]
    original_start_line: Option<u64>,
    #[serde(default)]
    side: Option<String>,
    #[serde(default)]
    body: String,
    #[serde(default)]
    user: Option<GhUser>,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    html_url: String,
}

impl GhReviewCommentWire {
    fn into_comment(self, is_pending: bool) -> PullRequestReviewComment {
        let side = match self.side.as_deref() {
            Some("LEFT") => "LEFT".to_string(),
            _ => "RIGHT".to_string(),
        };
        PullRequestReviewComment {
            id: self.id,
            review_id: self.pull_request_review_id,
            in_reply_to_id: self.in_reply_to_id,
            path: self.path,
            line: self.line.or(self.original_line),
            start_line: self.start_line.or(self.original_start_line),
            side,
            body: self.body,
            author: self
                .user
                .map(|u| u.login)
                .filter(|login| !login.is_empty())
                .unwrap_or_else(|| "unknown".to_string()),
            created_at: self.created_at,
            updated_at: self.updated_at,
            html_url: self.html_url,
            is_pending,
        }
    }
}

#[derive(Debug, Deserialize)]
struct GhReviewWire {
    id: u64,
    #[serde(default)]
    node_id: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    commit_id: Option<String>,
    #[serde(default)]
    user: Option<GhUser>,
}

/// Parses one comment object returned by `POST /pulls/{number}/comments`.
pub fn parse_single_comment(raw: &[u8]) -> Result<PullRequestReviewComment, CommandError> {
    let wire: GhReviewCommentWire = serde_json::from_slice(raw)
        .map_err(|e| CommandError::plain(format!("Could not parse GitHub comment response: {e}")))?;
    Ok(wire.into_comment(false))
}

/// Parses a list of review comments returned by GitHub REST API.
pub fn parse_review_comments(
    raw: &[u8],
    is_pending: bool,
) -> Result<Vec<PullRequestReviewComment>, CommandError> {
    let items: Vec<GhReviewCommentWire> = serde_json::from_slice(raw)
        .map_err(|e| CommandError::plain(format!("Could not parse GitHub review comments: {e}")))?;
    Ok(items
        .into_iter()
        .map(|item| item.into_comment(is_pending))
        .collect())
}

/// Parses the reviews list and returns the authenticated user's active
/// `PENDING` review if one exists.
pub fn parse_pending_review(raw: &[u8]) -> Result<Option<PendingPullRequestReview>, CommandError> {
    let reviews: Vec<GhReviewWire> = serde_json::from_slice(raw)
        .map_err(|e| CommandError::plain(format!("Could not parse GitHub reviews: {e}")))?;
    Ok(reviews
        .into_iter()
        .find(|r| r.state.eq_ignore_ascii_case("PENDING"))
        .map(|r| PendingPullRequestReview {
            id: r.id,
            node_id: r.node_id,
            author: r
                .user
                .map(|u| u.login)
                .filter(|login| !login.is_empty())
                .unwrap_or_else(|| "you".to_string()),
            body: r.body.unwrap_or_default(),
            commit_id: r.commit_id.unwrap_or_default(),
            comment_count: 0,
        }))
}

/// Parses the review ID from a `POST /pulls/{number}/reviews` response.
pub fn parse_created_review_id(raw: &[u8]) -> Result<u64, CommandError> {
    let review: GhReviewWire = serde_json::from_slice(raw)
        .map_err(|e| CommandError::plain(format!("Could not parse GitHub review response: {e}")))?;
    if review.id == 0 {
        return Err("GitHub returned an invalid review id".into());
    }
    Ok(review.id)
}

/// Checks a GraphQL response for top-level `errors` entries so mutations do
/// not silently succeed when GitHub rejects a thread addition.
pub fn verify_graphql_response(raw: &[u8]) -> Result<(), CommandError> {
    let value: serde_json::Value = serde_json::from_slice(raw)
        .map_err(|e| CommandError::plain(format!("Could not parse GitHub GraphQL response: {e}")))?;
    if let Some(errors) = value.get("errors").and_then(|e| e.as_array()) {
        if !errors.is_empty() {
            let messages: Vec<&str> = errors
                .iter()
                .filter_map(|err| err.get("message").and_then(|m| m.as_str()))
                .collect();
            let detail = if messages.is_empty() {
                "GraphQL mutation returned errors".to_string()
            } else {
                messages.join("; ")
            };
            return Err(bounded_error(detail).into());
        }
    }
    Ok(())
}

/// Merges submitted comments with comments belonging to an active pending
/// review, deduplicating by comment ID and preserving pending status.
pub fn merge_review_comments(
    submitted: Vec<PullRequestReviewComment>,
    pending: Vec<PullRequestReviewComment>,
) -> Vec<PullRequestReviewComment> {
    let pending_ids: HashSet<u64> = pending.iter().map(|c| c.id).collect();
    let mut merged: Vec<PullRequestReviewComment> = submitted
        .into_iter()
        .filter(|c| !pending_ids.contains(&c.id))
        .collect();
    merged.extend(pending);
    merged.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));
    merged
}

type GhApiRunner<'a> = &'a dyn Fn(&[String], Duration) -> Result<Vec<u8>, CommandError>;

fn run_gh_read(repo: &Path, args: &[String], timeout: Duration) -> Result<Vec<u8>, CommandError> {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run_command_in("gh", &refs, timeout, Some(repo))
        .map_err(|e| e.wrap(|e| bounded_error(e.to_string())))
}

/// Runs an argv built by one of the `*_argv` helpers (program name included).
/// The caller must pass the exact argv that `guard(&repo_path, &refs)?` judged.
pub fn run_gh_api_mutation(repo_path: &str, argv: &[String]) -> Result<Vec<u8>, CommandError> {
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
    run_command_in("gh", &refs, API_WRITE_TIMEOUT, Some(&repo))
        .map_err(|e| e.wrap(|e| bounded_error(e.to_string())))
}

/// Detects an existing `PENDING` review on `number` for the signed-in user.
pub fn detect_pending_review_with(
    remote: &GitHubRepoRef,
    number: u64,
    run: GhApiRunner<'_>,
) -> Result<Option<PendingPullRequestReview>, CommandError> {
    validate_pr_number(number)?;
    let args = pr_reviews_get_args(remote, number);
    let stdout = run(&args, API_READ_TIMEOUT)?;
    parse_pending_review(&stdout)
}

/// Detects an existing `PENDING` review on `number` for the signed-in user.
pub fn detect_pending_review(
    repo_path: &str,
    remote: &GitHubRepoRef,
    number: u64,
) -> Result<Option<PendingPullRequestReview>, CommandError> {
    let repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    detect_pending_review_with(remote, number, &|args, timeout| {
        run_gh_read(&repo, args, timeout)
    })
}

/// Loads submitted inline comments and any active `PENDING` review (including
/// its draft inline comments) using a supplied runner.
pub fn fetch_pull_request_review_state_with(
    remote: &GitHubRepoRef,
    number: u64,
    run: GhApiRunner<'_>,
) -> Result<PullRequestReviewState, CommandError> {
    validate_pr_number(number)?;
    let comments_args = pr_review_comments_get_args(remote, number);
    let comments_raw = run(&comments_args, API_READ_TIMEOUT)?;
    let submitted = parse_review_comments(&comments_raw, false)?;

    let mut pending_review = detect_pending_review_with(remote, number, run)?;
    let pending_comments = if let Some(ref mut pending) = pending_review {
        let pending_args = pr_review_specific_comments_get_args(remote, number, pending.id);
        let pending_raw = run(&pending_args, API_READ_TIMEOUT)?;
        let parsed = parse_review_comments(&pending_raw, true)?;
        pending.comment_count = parsed.len();
        parsed
    } else {
        Vec::new()
    };

    Ok(PullRequestReviewState {
        number,
        comments: merge_review_comments(submitted, pending_comments),
        pending_review,
    })
}

/// Fetches remote PR inline comments and active pending review state. Read-only.
pub fn fetch_pull_request_review_state(
    repo_path: &str,
    number: u64,
) -> Result<PullRequestReviewState, CommandError> {
    validate_pr_number(number)?;
    let repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = super::discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    fetch_pull_request_review_state_with(&remote, number, &|args, timeout| {
        run_gh_read(&repo, args, timeout)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn github_com_remote() -> GitHubRepoRef {
        GitHubRepoRef {
            host: "github.com".to_string(),
            owner: "acme".to_string(),
            name: "gitpulse".to_string(),
        }
    }

    fn ghe_remote() -> GitHubRepoRef {
        GitHubRepoRef {
            host: "git.corp.example".to_string(),
            owner: "acme".to_string(),
            name: "gitpulse".to_string(),
        }
    }

    #[test]
    fn api_argvs_pin_ghe_hostname_and_omit_for_github_com() {
        let payload = Path::new("/tmp/payload.json");
        let com = github_com_remote();
        let ghe = ghe_remote();

        let post_com = post_single_comment_argv(&com, 42, payload);
        assert_eq!(
            post_com,
            vec![
                "gh",
                "api",
                "--method",
                "POST",
                "repos/acme/gitpulse/pulls/42/comments",
                "--input",
                "/tmp/payload.json",
            ]
        );

        let post_ghe = post_single_comment_argv(&ghe, 42, payload);
        assert!(post_ghe.ends_with(&["--hostname".to_string(), "git.corp.example".to_string()]));

        let start_ghe = start_pending_review_argv(&ghe, 42, payload);
        assert!(start_ghe.contains(&"repos/acme/gitpulse/pulls/42/reviews".to_string()));
        assert!(start_ghe.ends_with(&["--hostname".to_string(), "git.corp.example".to_string()]));

        let thread_ghe = add_pending_review_thread_argv(&ghe, payload);
        assert_eq!(thread_ghe[0..4], ["gh", "api", "graphql", "--input"]);
        assert!(thread_ghe.ends_with(&["--hostname".to_string(), "git.corp.example".to_string()]));

        let submit_ghe = submit_pending_review_argv(&ghe, 42, 99, payload);
        assert!(submit_ghe.contains(&"repos/acme/gitpulse/pulls/42/reviews/99/events".to_string()));
        assert!(submit_ghe.ends_with(&["--hostname".to_string(), "git.corp.example".to_string()]));

        let discard_ghe = discard_pending_review_argv(&ghe, 42, 99);
        assert_eq!(
            discard_ghe,
            vec![
                "gh",
                "api",
                "--method",
                "DELETE",
                "repos/acme/gitpulse/pulls/42/reviews/99",
                "--hostname",
                "git.corp.example",
            ]
        );
    }

    #[test]
    fn json_payload_file_is_private_and_cleaned_up_on_drop() {
        let dir = tempfile::TempDir::new().unwrap();
        let payload = single_comment_payload(&"a".repeat(40), "src/main.rs", 12, "RIGHT", "nit");
        let staged_path: PathBuf;
        {
            let file = JsonPayloadFile::create_in(dir.path(), &payload).unwrap();
            staged_path = file.path().to_path_buf();
            assert!(staged_path.exists());

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&staged_path).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600);
            }

            let read_back: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&staged_path).unwrap()).unwrap();
            assert_eq!(read_back["path"], "src/main.rs");
            assert_eq!(read_back["line"], 12);
            assert_eq!(read_back["side"], "RIGHT");
            assert_eq!(read_back["body"], "nit");
        }
        assert!(!staged_path.exists(), "temp payload file must be removed on drop");
    }

    #[test]
    fn line_comment_validation_rejects_bad_inputs() {
        let sha = "a".repeat(40);
        assert!(validate_line_comment(0, &sha, "a.rs", 1, "RIGHT", "hi").is_err());
        assert!(validate_line_comment(1, "short", "a.rs", 1, "RIGHT", "hi").is_err());
        assert!(validate_line_comment(1, &sha, "", 1, "RIGHT", "hi").is_err());
        assert!(validate_line_comment(1, &sha, "a\0.rs", 1, "RIGHT", "hi").is_err());
        assert!(validate_line_comment(1, &sha, "a.rs", 0, "RIGHT", "hi").is_err());
        assert!(validate_line_comment(1, &sha, "a.rs", 1, "BOTH", "hi").is_err());
        assert!(validate_line_comment(1, &sha, "a.rs", 1, "RIGHT", "   ").is_err());
        assert!(validate_line_comment(1, &sha, "a.rs", 1, "LEFT", "looks good").is_ok());
    }

    #[test]
    fn start_pending_review_payload_omits_event_and_submit_maps_verdict() {
        let start = start_pending_review_payload(&"b".repeat(40), "src/lib.rs", 5, "LEFT", "check");
        assert!(start.get("event").is_none());
        assert_eq!(start["comments"][0]["side"], "LEFT");

        let approve_empty = submit_pending_review_payload(PrReviewVerdict::Approve, "   ");
        assert_eq!(approve_empty, serde_json::json!({ "event": "APPROVE" }));

        let req_changes =
            submit_pending_review_payload(PrReviewVerdict::RequestChanges, "Fix edge case");
        assert_eq!(
            req_changes,
            serde_json::json!({ "event": "REQUEST_CHANGES", "body": "Fix edge case" })
        );
    }

    #[test]
    fn fetch_review_state_merges_submitted_and_pending_comments_without_duplicates() {
        let remote = github_com_remote();
        let calls: RefCell<Vec<Vec<String>>> = RefCell::new(Vec::new());

        let state = fetch_pull_request_review_state_with(&remote, 7, &|args, _timeout| {
            calls.borrow_mut().push(args.to_vec());
            let endpoint = args.get(1).map(String::as_str).unwrap_or("");
            if endpoint.contains("/pulls/7/comments") {
                Ok(serde_json::to_vec(&serde_json::json!([
                    {
                        "id": 101,
                        "pull_request_review_id": 500,
                        "path": "src/auth.ts",
                        "line": 11,
                        "side": "RIGHT",
                        "body": "Submitted feedback",
                        "user": { "login": "alice" },
                        "created_at": "2026-12-01T10:00:00Z",
                        "updated_at": "2026-12-01T10:00:00Z",
                        "html_url": "https://github.com/acme/gitpulse/pull/7#discussion_r101"
                    }
                ]))
                .unwrap())
            } else if endpoint.contains("/pulls/7/reviews/777/comments") {
                Ok(serde_json::to_vec(&serde_json::json!([
                    {
                        "id": 202,
                        "pull_request_review_id": 777,
                        "path": "src/auth.ts",
                        "original_line": 12,
                        "side": "RIGHT",
                        "body": "Draft pending note",
                        "user": { "login": "bob" },
                        "created_at": "2026-12-01T11:00:00Z",
                        "updated_at": "2026-12-01T11:00:00Z",
                        "html_url": "https://github.com/acme/gitpulse/pull/7#discussion_r202"
                    }
                ]))
                .unwrap())
            } else if endpoint.contains("/pulls/7/reviews") {
                Ok(serde_json::to_vec(&serde_json::json!([
                    {
                        "id": 500,
                        "node_id": "PRR_500",
                        "state": "COMMENTED",
                        "user": { "login": "alice" }
                    },
                    {
                        "id": 777,
                        "node_id": "PRR_777",
                        "state": "PENDING",
                        "body": "WIP summary",
                        "commit_id": "c".repeat(40),
                        "user": { "login": "bob" }
                    }
                ]))
                .unwrap())
            } else {
                Err(CommandError::plain(format!("unexpected endpoint {endpoint}")))
            }
        })
        .unwrap();

        assert_eq!(calls.borrow().len(), 3);
        let pending = state.pending_review.expect("pending review detected");
        assert_eq!(pending.id, 777);
        assert_eq!(pending.node_id, "PRR_777");
        assert_eq!(pending.comment_count, 1);
        assert_eq!(state.comments.len(), 2);
        assert!(!state.comments[0].is_pending);
        assert_eq!(state.comments[0].author, "alice");
        assert!(state.comments[1].is_pending);
        assert_eq!(state.comments[1].line, Some(12));
    }

    #[test]
    fn verify_graphql_response_surfaces_errors() {
        let ok = br#"{"data":{"addPullRequestReviewThread":{"thread":{"id":"PRRT_1"}}}}"#;
        assert!(verify_graphql_response(ok).is_ok());

        let err = br#"{"errors":[{"message":"Line could not be resolved"}]}"#;
        let msg = verify_graphql_response(err).unwrap_err().into_message();
        assert!(msg.contains("Line could not be resolved"));
    }
}
