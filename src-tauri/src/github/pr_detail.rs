//! Single pull-request detail loading via `gh pr view`.
//!
//! Extracted from `github/mod.rs` so detail and Markdown enhancements evolve
//! independently of list, checks, threads, and diff handlers.

use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

use crate::engine::git_cli::validate_repo;
use crate::ipc_error::CommandError;

use super::pr_checks::summarize_checks;
use super::{
    discover_github_remote, gh_unavailable_reason, probe_gh_cli, run_gh, sanitize_gh_body,
    sanitize_gh_title, GhAuthor, PullRequestDetail,
};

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
pub(super) fn pr_view_leading_args(number: &str) -> Vec<&str> {
    vec![
        "pr",
        "view",
        number,
        "--json",
        "number,title,state,url,isDraft,author,headRefName,baseRefName,headRefOid,body,additions,deletions,changedFiles,mergeable,mergeStateStatus,reviewDecision,statusCheckRollup",
    ]
}

/// Parses `gh pr view --json` output into [`PullRequestDetail`], capping body
/// text on a UTF-8 character boundary.
pub(super) fn parse_pr_view(stdout: &[u8]) -> Result<PullRequestDetail, String> {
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
