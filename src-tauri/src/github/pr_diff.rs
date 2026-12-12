//! Pull-request unified diff loading via `gh pr diff`.
//!
//! Extracted from `github/mod.rs` so paginated diff branches can evolve
//! independently of list, detail, checks, and thread handlers.

use std::time::Duration;

use crate::engine::git_cli::validate_repo;
use crate::ipc_error::CommandError;

use super::{discover_github_remote, gh_unavailable_reason, probe_gh_cli, run_gh, PullRequestDiff};

/// Cap on inline pull request unified-diff payloads returned to the WebView.
pub const MAX_PR_DIFF_BYTES: usize = 512 * 1024;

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
