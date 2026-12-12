//! Pull request detail, diff, discussion threads, timeline, and paginated file
//! inspection boundary.
//!
//! Extracted from `github/mod.rs` so PR-visibility features evolve behind a
//! dedicated module boundary instead of contending on the top-level GitHub
//! integration file.

pub mod files;
pub mod threads;
pub mod timeline;
pub use files::{
    extract_file_patch_from_reader, fetch_pull_request_file_patch, fetch_pull_request_files,
    parse_pr_files_page, pr_files_endpoint, PullRequestFileEntry, PullRequestFilePatch,
    PullRequestFilesPage, MAX_GITHUB_PR_FILES, MAX_PR_FILES_PER_PAGE, MAX_PR_FILE_PATCH_BYTES,
};
pub use threads::{
    build_pr_submit_review_payload, fetch_pull_request_threads, parse_pr_threads,
    pr_submit_review_argv, pr_threads_graphql_query, run_pr_submit_review, PrInlineReviewComment,
    PrSubmitReviewInput, PullRequestComment, PullRequestReviewSummary, PullRequestReviewThread,
    PullRequestThreads,
};
pub use timeline::{
    fetch_pull_request_timeline, parse_pr_timeline, pr_timeline_graphql_args, PullRequestReviewer,
    PullRequestTimelineItem, PullRequestTimelinePage, PR_TIMELINE_BODY_BYTES,
    PR_TIMELINE_DEFAULT_PER_PAGE, PR_TIMELINE_MAX_PER_PAGE,
};

use crate::engine::git_cli::validate_repo;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

use super::outcome::{self, RunOutcome};
use super::{
    check_state_is_pending, discover_github_remote, gh_unavailable_reason, probe_gh_cli, run_gh,
    sanitize_gh_body, sanitize_gh_title, summarize_checks, GhAuthor,
};

pub(crate) fn safe_http_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        trimmed.to_string()
    } else {
        String::new()
    }
}

/// One structured CI check run or commit status parsed from `statusCheckRollup`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestCheck {
    pub name: String,
    pub workflow_name: String,
    pub status: String,
    pub conclusion: String,
    pub outcome: RunOutcome,
    pub url: String,
    pub run_id: Option<u64>,
    pub job_id: Option<u64>,
    pub started_at: String,
    pub completed_at: String,
}

/// Extracts `(run_id, job_id)` from a GitHub Actions details URL such as
/// `https://github.com/owner/repo/actions/runs/12345/job/67890` (including
/// GHES hosts). Zero or non-numeric segments are ignored so fabricated ids
/// never reach `gh run view`.
pub fn parse_actions_ids_from_url(url: &str) -> (Option<u64>, Option<u64>) {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return (None, None);
    }
    let without_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let segments: Vec<&str> = without_query.split('/').collect();
    let mut run_id: Option<u64> = None;
    let mut job_id: Option<u64> = None;
    for (idx, seg) in segments.iter().enumerate() {
        if *seg == "runs" && idx > 0 && segments[idx - 1] == "actions" {
            if let Some(raw) = segments.get(idx + 1) {
                if let Ok(id) = raw.parse::<u64>() {
                    if id > 0 {
                        run_id = Some(id);
                    }
                }
            }
        } else if (*seg == "job" || *seg == "jobs") && run_id.is_some() {
            if let Some(raw) = segments.get(idx + 1) {
                if let Ok(id) = raw.parse::<u64>() {
                    if id > 0 {
                        job_id = Some(id);
                    }
                }
            }
        }
    }
    (run_id, job_id)
}

/// Parses structured check entries from `gh pr view --json statusCheckRollup`.
///
/// Handles both GraphQL `CheckRun` nodes (`name`, `workflowName`, `status`,
/// `conclusion`, `detailsUrl`) and `StatusContext` nodes (`context`, `state`,
/// `targetUrl`). Outcome classification is delegated to [`outcome::classify`]
/// so the frontend never duplicates status/conclusion tables.
pub fn parse_checks(value: &Option<Value>) -> Vec<PullRequestCheck> {
    let Some(v) = value else {
        return Vec::new();
    };
    let items: Vec<&Value> = match v {
        Value::Array(arr) => arr.iter().collect(),
        Value::Null => return Vec::new(),
        other => vec![other],
    };
    let mut out = Vec::with_capacity(items.len());
    for check in items {
        let Some(obj) = check.as_object() else {
            continue;
        };
        let raw_name = obj
            .get("name")
            .or_else(|| obj.get("context"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let name = sanitize_gh_title(raw_name);
        let name = if name.is_empty() {
            "Unnamed check".to_string()
        } else {
            name
        };
        let workflow_name = obj
            .get("workflowName")
            .and_then(|v| v.as_str())
            .map(sanitize_gh_title)
            .unwrap_or_default();
        let url = obj
            .get("detailsUrl")
            .or_else(|| obj.get("targetUrl"))
            .and_then(|v| v.as_str())
            .map(safe_http_url)
            .unwrap_or_default();
        let started_at = obj
            .get("startedAt")
            .or_else(|| obj.get("createdAt"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let completed_at = obj
            .get("completedAt")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let (status, conclusion, outcome) = if let Some(state_raw) = obj
            .get("state")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            let upper = state_raw.trim().to_ascii_uppercase();
            if check_state_is_pending(&upper) {
                (
                    upper.to_ascii_lowercase(),
                    String::new(),
                    RunOutcome::InFlight,
                )
            } else {
                let lower = upper.to_ascii_lowercase();
                let mapped = if lower == "error" {
                    "failure"
                } else {
                    lower.as_str()
                };
                let outcome = outcome::classify("completed", mapped);
                ("completed".to_string(), lower, outcome)
            }
        } else {
            let status = obj
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let conclusion = obj
                .get("conclusion")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let effective_status = if status.is_empty() && !conclusion.is_empty() {
                "completed".to_string()
            } else {
                status
            };
            let outcome = outcome::classify(&effective_status, &conclusion);
            (effective_status, conclusion, outcome)
        };

        let (run_id, job_id) = parse_actions_ids_from_url(&url);
        out.push(PullRequestCheck {
            name,
            workflow_name,
            status,
            conclusion,
            outcome,
            url,
            run_id,
            job_id,
            started_at,
            completed_at,
        });
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestDetail {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub url: String,
    pub is_draft: bool,
    pub author: String,
    pub head_ref: String,
    pub base_ref: String,
    /// The head commit as gh saw it. A merge passes it back as
    /// `--match-head-commit`, so a push after the reader looked refuses the
    /// merge instead of merging commits nobody reviewed here.
    pub head_oid: String,
    pub body: String,
    /// True when `body` was cut at [`PR_BODY_DISPLAY_BYTES`].
    pub body_truncated: bool,
    pub additions: u64,
    pub deletions: u64,
    pub changed_files: u64,
    /// GitHub's MERGEABLE / CONFLICTING / UNKNOWN.
    pub mergeable: String,
    /// GitHub's mergeStateStatus (CLEAN, BLOCKED, BEHIND, DIRTY, ...).
    pub merge_state: String,
    pub review_decision: String,
    pub ci_status: String,
    /// Structured check runs and status contexts parsed from `statusCheckRollup`.
    pub checks: Vec<PullRequestCheck>,
}

/// How much of a pull request's description the detail view carries.
pub const PR_BODY_DISPLAY_BYTES: usize = 16 * 1024;

#[derive(Debug, Deserialize)]
struct GhPullRequestDetail {
    number: u64,
    title: String,
    state: String,
    url: String,
    #[serde(rename = "isDraft", default)]
    is_draft: bool,
    author: Option<GhAuthor>,
    #[serde(rename = "headRefName", default)]
    head_ref_name: String,
    #[serde(rename = "baseRefName", default)]
    base_ref_name: String,
    #[serde(rename = "headRefOid", default)]
    head_ref_oid: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    additions: u64,
    #[serde(default)]
    deletions: u64,
    #[serde(rename = "changedFiles", default)]
    changed_files: u64,
    #[serde(default)]
    mergeable: String,
    #[serde(rename = "mergeStateStatus", default)]
    merge_state_status: String,
    #[serde(rename = "reviewDecision")]
    review_decision: Option<String>,
    #[serde(rename = "statusCheckRollup")]
    status_check_rollup: Option<Value>,
}

/// The `gh pr view` arguments for one pull request. Every field name is from
/// `gh pr view --json` with no value (gh 2.102.0), which prints the valid set;
/// `scripts/gh-json-fields-contract.test.ts` pins both directions.
pub(crate) fn pr_view_leading_args(number: &str) -> Vec<&str> {
    vec![
        "pr",
        "view",
        number,
        "--json",
        "number,title,state,url,isDraft,author,headRefName,baseRefName,headRefOid,body,additions,deletions,changedFiles,mergeable,mergeStateStatus,reviewDecision,statusCheckRollup",
    ]
}

pub(crate) fn parse_pr_view(stdout: &[u8]) -> Result<PullRequestDetail, String> {
    let pr: GhPullRequestDetail = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse gh pull-request detail: {e}"))?;
    let clean_body = sanitize_gh_body(&pr.body);
    let body_truncated = clean_body.len() > PR_BODY_DISPLAY_BYTES;
    let body = if body_truncated {
        let mut cut = PR_BODY_DISPLAY_BYTES;
        while !clean_body.is_char_boundary(cut) {
            cut -= 1;
        }
        clean_body[..cut].to_string()
    } else {
        clean_body
    };
    let checks = parse_checks(&pr.status_check_rollup);
    Ok(PullRequestDetail {
        number: pr.number,
        title: sanitize_gh_title(&pr.title),
        state: pr.state,
        url: pr.url,
        is_draft: pr.is_draft,
        author: pr.author.map(|a| a.login).unwrap_or_default(),
        head_ref: pr.head_ref_name,
        base_ref: pr.base_ref_name,
        head_oid: pr.head_ref_oid,
        body,
        body_truncated,
        additions: pr.additions,
        deletions: pr.deletions,
        changed_files: pr.changed_files,
        mergeable: pr.mergeable,
        merge_state: pr.merge_state_status,
        review_decision: pr.review_decision.unwrap_or_default(),
        ci_status: summarize_checks(&pr.status_check_rollup),
        checks,
    })
}

/// Reads one pull request with `gh pr view`. Read-only, like the listings.
pub fn view_pull_request(repo_path: &str, number: u64) -> Result<PullRequestDetail, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let number = number.to_string();
    let stdout = run_gh(
        &remote,
        &pr_view_leading_args(&number),
        Duration::from_secs(45),
        Some(&repo),
    )?;
    parse_pr_view(&stdout).map_err(CommandError::from)
}

/// Cap on inline pull request unified-diff payloads returned to the WebView.
pub const MAX_PR_DIFF_BYTES: usize = 512 * 1024;

/// Unified diff payload for one pull request (`gh pr diff`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestDiff {
    pub number: u64,
    pub patch: String,
    pub truncated: bool,
    pub total_bytes: usize,
}

/// Pure argv builder for `gh pr diff <number> --color=never`.
pub fn pr_diff_leading_args(number: &str) -> [&str; 4] {
    ["pr", "diff", number, "--color=never"]
}

/// Parses and safely bounds raw `gh pr diff` output on a UTF-8 line boundary.
pub fn parse_pr_diff(number: u64, raw: &str) -> PullRequestDiff {
    let total_bytes = raw.len();
    if total_bytes <= MAX_PR_DIFF_BYTES {
        return PullRequestDiff {
            number,
            patch: raw.to_string(),
            truncated: false,
            total_bytes,
        };
    }
    let mut end = MAX_PR_DIFF_BYTES;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    let line_cut = raw[..end].rfind('\n').filter(|pos| *pos > 0).unwrap_or(end);
    PullRequestDiff {
        number,
        patch: raw[..line_cut].to_string(),
        truncated: true,
        total_bytes,
    }
}

/// Fetches the unified diff for one pull request via `gh pr diff`. Read-only.
pub fn fetch_pull_request_diff(
    repo_path: &str,
    number: u64,
) -> Result<PullRequestDiff, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let num_str = number.to_string();
    let stdout = run_gh(
        &remote,
        &pr_diff_leading_args(&num_str),
        Duration::from_secs(45),
        Some(&repo),
    )?;
    let patch = String::from_utf8_lossy(&stdout);
    Ok(parse_pr_diff(number, &patch))
}
