//! Pull-request listing and review-timing extraction via `gh pr list`.
//!
//! Extracted from `github/mod.rs` so pagination and listing extensions can land
//! without contending on the monolithic GitHub module.

use std::time::Duration;

use serde::Deserialize;

use crate::ipc_error::CommandError;

use super::pr_checks::summarize_checks;
use super::{run_gh, sanitize_gh_title, GitHubRepoRef, PullRequestInfo};

/// Display cap for open pull requests fetched in a single listing pass.
pub const PR_DISPLAY_LIMIT: usize = 50;

#[derive(Debug, Deserialize)]
pub(super) struct GhPullRequest {
    number: u64,
    title: String,
    state: String,
    #[serde(rename = "headRefName")]
    head_ref_name: String,
    #[serde(rename = "baseRefName")]
    base_ref_name: String,
    url: String,
    #[serde(rename = "isDraft", default)]
    is_draft: bool,
    #[serde(rename = "statusCheckRollup")]
    status_check_rollup: Option<serde_json::Value>,
    #[serde(rename = "isCrossRepository", default)]
    is_cross_repository: bool,
    #[serde(rename = "headRepositoryOwner", default)]
    head_repository_owner: Option<GhOwner>,
    #[serde(rename = "createdAt", default)]
    created_at: Option<String>,
    #[serde(rename = "updatedAt", default)]
    updated_at: Option<String>,
    #[serde(rename = "reviewDecision", default)]
    review_decision: Option<String>,
    #[serde(default)]
    reviews: Option<Vec<GhReview>>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GhOwner {
    #[serde(default)]
    login: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct GhReview {
    #[serde(rename = "submittedAt", default)]
    pub(super) submitted_at: Option<String>,
    #[serde(default)]
    pub(super) state: Option<String>,
}

/// Earliest submitted review timestamp, or empty when there is none.
///
/// RFC 3339 timestamps from one source sort correctly as strings, so this
/// avoids pulling in date parsing for a comparison. PENDING reviews are
/// excluded: they have not been submitted, and counting one as a review would
/// report a PR as reviewed when nobody has looked at it.
pub(super) fn earliest_review(reviews: &Option<Vec<GhReview>>) -> String {
    let Some(reviews) = reviews else {
        return String::new();
    };
    reviews
        .iter()
        .filter(|review| {
            !review
                .state
                .as_deref()
                .is_some_and(|state| state.eq_ignore_ascii_case("PENDING"))
        })
        .filter_map(|review| review.submitted_at.as_deref())
        .filter(|submitted| !submitted.is_empty())
        .min()
        .unwrap_or_default()
        .to_string()
}

/// Fetches open pull requests for a repository via `gh pr list`.
pub fn list_pull_requests(
    remote: &GitHubRepoRef,
) -> Result<(Vec<PullRequestInfo>, bool), CommandError> {
    let fetch_limit = (PR_DISPLAY_LIMIT + 1).to_string();
    let stdout = run_gh(
        remote,
        &[
            "pr",
            "list",
            "--state",
            "open",
            "--limit",
            &fetch_limit,
            "--json",
            // Every name here is verified against `gh pr list --json` with no
            // arguments, which prints the valid set. A field gh does not know
            // fails the WHOLE listing, not just that column.
            "number,title,state,headRefName,baseRefName,url,isDraft,statusCheckRollup,createdAt,updatedAt,reviewDecision,reviews,isCrossRepository,headRepositoryOwner",
        ],
        Duration::from_secs(45),
        None,
    )?;
    parse_pr_list(&stdout, PR_DISPLAY_LIMIT).map_err(CommandError::from)
}

/// Parses `gh pr list --json` output into bounded [`PullRequestInfo`] rows and
/// a truncation flag.
pub(super) fn parse_pr_list(
    stdout: &[u8],
    display_limit: usize,
) -> Result<(Vec<PullRequestInfo>, bool), String> {
    let mut prs: Vec<GhPullRequest> = serde_json::from_slice(stdout)
        .map_err(|e| format!("could not parse gh pull-request output: {e}"))?;
    let truncated = prs.len() > display_limit;
    prs.truncate(display_limit);
    let prs = prs
        .into_iter()
        .map(|pr| PullRequestInfo {
            number: pr.number,
            title: sanitize_gh_title(&pr.title),
            state: pr.state,
            head_ref: pr.head_ref_name,
            base_ref: pr.base_ref_name,
            url: pr.url,
            is_draft: pr.is_draft,
            ci_status: summarize_checks(&pr.status_check_rollup),
            first_review_at: earliest_review(&pr.reviews),
            created_at: pr.created_at.unwrap_or_default(),
            updated_at: pr.updated_at.unwrap_or_default(),
            review_decision: pr.review_decision.unwrap_or_default(),
            is_cross_repository: pr.is_cross_repository,
            head_owner: pr
                .head_repository_owner
                .map(|o| o.login)
                .unwrap_or_default(),
        })
        .collect();
    Ok((prs, truncated))
}
