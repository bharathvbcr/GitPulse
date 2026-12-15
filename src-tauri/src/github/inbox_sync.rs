//! Host-pinned cursor-paginated `gh api graphql` and `gh search prs` sync for the PR Inbox.
//!
//! Strictly read-only: never mutates local git state or remote GitHub resources.
//! Honors GitHub rate-limit metadata (`rateLimit { remaining resetAt }`, HTTP 403/429)
//! and preserves cached SQLite rows whenever a repository cannot be refreshed.

use crate::github::inbox_cache::{now_epoch_ms, InboxPullRequest, PrInboxCache, PrInboxSnapshot};
use crate::github::{
    api_host_flags, capture_gh_args, discover_github_remote, gh_api_error_message,
    http_status_from_gh_text, sanitize_gh_title, GitHubRepoRef,
};
use crate::ipc_error::CommandError;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

const INBOX_PAGE_SIZE: usize = 50;
/// Upper bound per repository so a huge monorepo cannot loop forever.
const MAX_PAGES_PER_REPO: usize = 10;
const GRAPHQL_TIMEOUT: Duration = Duration::from_secs(30);
const SEARCH_TIMEOUT: Duration = Duration::from_secs(20);

const INBOX_PRS_QUERY: &str = r#"
query($owner: String!, $name: String!, $cursor: String) {
  viewer { login }
  rateLimit { remaining resetAt }
  repository(owner: $owner, name: $name) {
    pullRequests(states: [OPEN], first: 50, after: $cursor, orderBy: { field: UPDATED_AT, direction: DESC }) {
      pageInfo { hasNextPage endCursor }
      nodes {
        number
        title
        state
        url
        isDraft
        headRefName
        baseRefName
        headRefOid
        createdAt
        updatedAt
        reviewDecision
        additions
        deletions
        changedFiles
        author { login }
        reviewRequests(first: 20) {
          nodes {
            requestedReviewer {
              ... on User { login }
              ... on Team { slug }
            }
          }
        }
        assignees(first: 20) {
          nodes { login }
        }
        commits(last: 1) {
          nodes {
            commit {
              statusCheckRollup { state }
            }
          }
        }
      }
    }
    mergedStackPrs: pullRequests(states: [MERGED], first: 15, orderBy: { field: UPDATED_AT, direction: DESC }) {
      nodes {
        number
        title
        state
        url
        isDraft
        headRefName
        baseRefName
        headRefOid
        createdAt
        updatedAt
        reviewDecision
        additions
        deletions
        changedFiles
        author { login }
      }
    }
  }
}
"#;

/// Parsed single page from `INBOX_PRS_QUERY`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedInboxPage {
    pub viewer_login: String,
    pub pull_requests: Vec<InboxPullRequest>,
    pub merged_prs: Vec<InboxPullRequest>,
    pub has_next_page: bool,
    pub end_cursor: Option<String>,
    pub rate_limit_remaining: Option<i64>,
    pub rate_limit_reset_at: Option<String>,
}

/// Builds host-pinned `gh api graphql` argv for one paginated inbox query.
pub fn gh_inbox_graphql_args(remote: &GitHubRepoRef, cursor: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "api".to_string(),
        "graphql".to_string(),
        "-f".to_string(),
        format!("owner={}", remote.owner),
        "-f".to_string(),
        format!("name={}", remote.name),
        "-f".to_string(),
        format!("query={INBOX_PRS_QUERY}"),
    ];
    if let Some(c) = cursor {
        args.push("-f".to_string());
        args.push(format!("cursor={c}"));
    }
    args.extend(api_host_flags(remote));
    args
}

/// Builds host-pinned `gh search prs` argv for `@me` mentions across a GitHub host.
pub fn gh_search_mentions_args(host: &str) -> Vec<String> {
    let mut args = vec![
        "search".to_string(),
        "prs".to_string(),
        "--mentions".to_string(),
        "@me".to_string(),
        "--state".to_string(),
        "open".to_string(),
        "--limit".to_string(),
        "100".to_string(),
        "--json".to_string(),
        "number,repository".to_string(),
    ];
    if !host.is_empty() && !host.eq_ignore_ascii_case("github.com") {
        args.push("--hostname".to_string());
        args.push(host.to_string());
    }
    args
}

/// Parses one GraphQL JSON response page from `INBOX_PRS_QUERY`.
pub fn parse_graphql_inbox_page(
    stdout: &str,
    repo_path: &str,
    repo_slug: &str,
    synced_at_ms: i64,
) -> Result<ParsedInboxPage, String> {
    let value: Value =
        serde_json::from_str(stdout).map_err(|e| format!("invalid GraphQL JSON: {e}"))?;

    if let Some(errors) = value.get("errors").and_then(Value::as_array) {
        if !errors.is_empty() {
            let msg = errors
                .iter()
                .filter_map(|e| e.get("message").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("; ");
            if value.get("data").is_none() || value["data"].is_null() {
                return Err(if msg.is_empty() {
                    "GitHub GraphQL query returned errors".to_string()
                } else {
                    msg
                });
            }
        }
    }

    let data = value
        .get("data")
        .ok_or_else(|| "GraphQL response missing data".to_string())?;
    let viewer_login = data
        .pointer("/viewer/login")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let rate_limit_remaining = data.pointer("/rateLimit/remaining").and_then(Value::as_i64);
    let rate_limit_reset_at = data
        .pointer("/rateLimit/resetAt")
        .and_then(Value::as_str)
        .map(str::to_string);

    let pr_conn = data
        .pointer("/repository/pullRequests")
        .ok_or_else(|| "GraphQL response missing repository.pullRequests".to_string())?;

    let has_next_page = pr_conn
        .pointer("/pageInfo/hasNextPage")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let end_cursor = pr_conn
        .pointer("/pageInfo/endCursor")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let mut pull_requests = Vec::new();
    if let Some(nodes) = pr_conn.get("nodes").and_then(Value::as_array) {
        for node in nodes {
            if let Some(pr) = parse_pr_node(node, repo_path, repo_slug, synced_at_ms) {
                pull_requests.push(pr);
            }
        }
    }

    let mut merged_prs = Vec::new();
    if let Some(nodes) = data
        .pointer("/repository/mergedStackPrs/nodes")
        .and_then(Value::as_array)
    {
        for node in nodes {
            if let Some(pr) = parse_pr_node(node, repo_path, repo_slug, synced_at_ms) {
                merged_prs.push(pr);
            }
        }
    }

    Ok(ParsedInboxPage {
        viewer_login,
        pull_requests,
        merged_prs,
        has_next_page,
        end_cursor,
        rate_limit_remaining,
        rate_limit_reset_at,
    })
}

fn parse_pr_node(
    node: &Value,
    repo_path: &str,
    repo_slug: &str,
    synced_at_ms: i64,
) -> Option<InboxPullRequest> {
    let number = node.get("number").and_then(Value::as_u64)?;
    let title = sanitize_gh_title(node.get("title").and_then(Value::as_str).unwrap_or(""));
    let state = node
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("OPEN")
        .to_string();
    let url = node
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let is_draft = node
        .get("isDraft")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let head_ref = node
        .get("headRefName")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let base_ref = node
        .get("baseRefName")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let head_oid = node
        .get("headRefOid")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let created_at = node
        .get("createdAt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let updated_at = node
        .get("updatedAt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let review_decision = node
        .get("reviewDecision")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let author = node
        .pointer("/author/login")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let requested_reviewers: Vec<String> = node
        .pointer("/reviewRequests/nodes")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let rev = item.get("requestedReviewer")?;
                    rev.get("login")
                        .or_else(|| rev.get("slug"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default();

    let assignees: Vec<String> = node
        .pointer("/assignees/nodes")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    item.get("login")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default();

    let ci_status = node
        .pointer("/commits/nodes/0/commit/statusCheckRollup/state")
        .and_then(Value::as_str)
        .map(normalize_rollup_state)
        .unwrap_or_else(|| "none".to_string());

    let additions = node.get("additions").and_then(Value::as_u64).unwrap_or(0);
    let deletions = node.get("deletions").and_then(Value::as_u64).unwrap_or(0);
    let changed_files = node
        .get("changedFiles")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    Some(InboxPullRequest {
        repo_path: repo_path.to_string(),
        repo_slug: repo_slug.to_string(),
        number,
        title,
        state,
        author,
        requested_reviewers,
        assignees,
        mentions_me: false,
        base_ref,
        head_ref,
        head_oid,
        url,
        is_draft,
        review_decision,
        ci_status,
        additions,
        deletions,
        changed_files,
        created_at,
        updated_at,
        synced_at_ms,
    })
}

fn normalize_rollup_state(raw: &str) -> String {
    match raw.trim().to_ascii_uppercase().as_str() {
        "SUCCESS" => "success".to_string(),
        "FAILURE" | "ERROR" => "failure".to_string(),
        "PENDING" | "EXPECTED" => "pending".to_string(),
        _ => "none".to_string(),
    }
}

#[derive(Debug, Deserialize)]
struct GhSearchPrItem {
    number: u64,
    repository: Option<GhSearchRepo>,
}

#[derive(Debug, Deserialize)]
struct GhSearchRepo {
    #[serde(rename = "nameWithOwner", default)]
    name_with_owner: String,
}

/// Parses `gh search prs --mentions @me --json number,repository` output into `(repo_slug, number)` pairs.
pub fn parse_search_mentions_json(stdout: &str) -> Result<Vec<(String, u64)>, String> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let items: Vec<GhSearchPrItem> =
        serde_json::from_str(trimmed).map_err(|e| format!("invalid search prs JSON: {e}"))?;
    Ok(items
        .into_iter()
        .filter_map(|item| {
            let slug = item.repository?.name_with_owner;
            if slug.is_empty() || item.number == 0 {
                None
            } else {
                Some((slug, item.number))
            }
        })
        .collect())
}

/// Loads the warm cached PR Inbox snapshot from SQLite without touching the network.
pub fn load_cached_inbox(repo_paths: &[String]) -> Result<PrInboxSnapshot, CommandError> {
    let cache = PrInboxCache::open_default()?;
    cache.load_snapshot(repo_paths)
}

/// Synchronizes all configured repositories via host-pinned cursor-paginated `gh api graphql`
/// and `gh search prs`, updating the local SQLite cache and returning the merged snapshot.
pub fn sync_inbox_workspaces(repo_paths: &[String]) -> Result<PrInboxSnapshot, CommandError> {
    let mut cache = PrInboxCache::open_default()?;
    let synced_at = now_epoch_ms();
    let mut hosts_seen: HashSet<String> = HashSet::new();

    for repo_path in repo_paths {
        let remote = match discover_github_remote(repo_path) {
            Ok(Some(r)) => r,
            Ok(None) => continue,
            Err(e) => {
                let _ = cache.record_sync_error(repo_path, "", e.message(), None, None);
                continue;
            }
        };
        let slug = remote.slug();
        hosts_seen.insert(remote.host.clone());

        // Collect persisted stack parent branches so recently merged parents stay visible
        // for stack recovery even after they leave the OPEN PR list.
        let tracked_branches: HashSet<String> = cache
            .list_stack_links(Some(repo_path))
            .unwrap_or_default()
            .into_iter()
            .flat_map(|l| [l.branch, l.parent_branch])
            .collect();

        match fetch_repo_prs_paginated(repo_path, &remote, synced_at, &tracked_branches) {
            Ok((viewer_login, prs, remaining, reset_at)) => {
                cache.replace_repo_prs(
                    repo_path,
                    &slug,
                    &viewer_login,
                    &prs,
                    remaining,
                    reset_at.as_deref(),
                    synced_at,
                )?;
            }
            Err((err_msg, remaining, reset_at)) => {
                // Never wipe cached rows on transient network or rate-limit errors.
                let _ = cache.record_sync_error(
                    repo_path,
                    &slug,
                    &err_msg,
                    remaining,
                    reset_at.as_deref(),
                );
            }
        }
    }

    // Best-effort `gh search prs --mentions @me` per unique GitHub host.
    let mut all_mentions = Vec::new();
    for host in &hosts_seen {
        let args = gh_search_mentions_args(host);
        if let Ok(out) = capture_gh_args(&args, SEARCH_TIMEOUT) {
            if out.success {
                if let Ok(parsed) = parse_search_mentions_json(&out.stdout_text()) {
                    all_mentions.extend(parsed);
                }
            }
        }
    }
    if !all_mentions.is_empty() {
        let _ = cache.mark_mentions(&all_mentions);
    }

    cache.load_snapshot(repo_paths)
}

fn fetch_repo_prs_paginated(
    repo_path: &str,
    remote: &GitHubRepoRef,
    synced_at_ms: i64,
    tracked_branches: &HashSet<String>,
) -> Result<
    (String, Vec<InboxPullRequest>, Option<i64>, Option<String>),
    (String, Option<i64>, Option<String>),
> {
    let slug = remote.slug();
    let mut cursor: Option<String> = None;
    let mut all_prs: Vec<InboxPullRequest> = Vec::new();
    let mut merged_by_head: HashMap<String, InboxPullRequest> = HashMap::new();
    let mut viewer_login = String::new();
    let mut rate_remaining: Option<i64> = None;
    let mut rate_reset: Option<String> = None;

    for _page in 0..MAX_PAGES_PER_REPO {
        let args = gh_inbox_graphql_args(remote, cursor.as_deref());
        let out = capture_gh_args(&args, GRAPHQL_TIMEOUT)
            .map_err(|e| (e.message().to_string(), rate_remaining, rate_reset.clone()))?;
        if !out.success {
            let stderr_text = out.stderr_text();
            let stdout_text = out.stdout_text();
            let status = http_status_from_gh_text(&stderr_text)
                .or_else(|| http_status_from_gh_text(&stdout_text));
            let is_rate_limited = matches!(status, Some(403 | 429))
                || stderr_text.to_ascii_lowercase().contains("rate limit");
            let msg = if is_rate_limited {
                "GitHub API rate limit reached — showing cached pull requests".to_string()
            } else {
                gh_api_error_message(&out)
            };
            return Err((
                msg,
                if is_rate_limited {
                    Some(0)
                } else {
                    rate_remaining
                },
                rate_reset,
            ));
        }

        let parsed = parse_graphql_inbox_page(&out.stdout_text(), repo_path, &slug, synced_at_ms)
            .map_err(|e| (e, rate_remaining, rate_reset.clone()))?;
        if viewer_login.is_empty() && !parsed.viewer_login.is_empty() {
            viewer_login = parsed.viewer_login;
        }
        if parsed.rate_limit_remaining.is_some() {
            rate_remaining = parsed.rate_limit_remaining;
        }
        if parsed.rate_limit_reset_at.is_some() {
            rate_reset = parsed.rate_limit_reset_at;
        }
        all_prs.extend(parsed.pull_requests);
        for m in parsed.merged_prs {
            merged_by_head.entry(m.head_ref.clone()).or_insert(m);
        }

        // Honor GitHub rate-limit budget: stop paginating if nearly exhausted.
        if rate_remaining.is_some_and(|rem| rem <= 5) {
            break;
        }
        if !parsed.has_next_page {
            break;
        }
        cursor = parsed.end_cursor;
        if cursor.is_none() {
            break;
        }
    }

    // Retain recently merged PRs that are referenced as a base_ref of any open PR or tracked stack branch.
    let referenced_bases: HashSet<String> = all_prs.iter().map(|p| p.base_ref.clone()).collect();
    for (head, merged_pr) in merged_by_head {
        if referenced_bases.contains(&head) || tracked_branches.contains(&head) {
            all_prs.push(merged_pr);
        }
    }

    let _ = INBOX_PAGE_SIZE;
    Ok((viewer_login, all_prs, rate_remaining, rate_reset))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graphql_inbox_args_are_host_pinned_and_pass_cursor() {
        let remote = GitHubRepoRef {
            host: "github.acme.internal".into(),
            owner: "platform".into(),
            name: "waylode".into(),
        };
        let args = gh_inbox_graphql_args(&remote, Some("Y3Vyc29yOjUw"));
        assert_eq!(&args[..2], ["api", "graphql"]);
        assert!(args.contains(&"owner=platform".to_string()));
        assert!(args.contains(&"name=waylode".to_string()));
        assert!(args.contains(&"cursor=Y3Vyc29yOjUw".to_string()));
        assert!(args.contains(&"--hostname".to_string()));
        assert!(args.contains(&"github.acme.internal".to_string()));

        let search_args = gh_search_mentions_args("github.acme.internal");
        assert_eq!(&search_args[..4], ["search", "prs", "--mentions", "@me"]);
        assert!(search_args.contains(&"github.acme.internal".to_string()));
    }

    #[test]
    fn parses_paginated_graphql_inbox_pages_beyond_50_prs() {
        let mut nodes = Vec::new();
        for n in 1..=65 {
            nodes.push(serde_json::json!({
                "number": n,
                "title": format!("feat: PR #{n}"),
                "state": "OPEN",
                "url": format!("https://github.com/org/core/pull/{n}"),
                "isDraft": n % 10 == 0,
                "headRefName": format!("feat/pr-{n}"),
                "baseRefName": "main",
                "headRefOid": format!("{n:040x}"),
                "createdAt": "2026-12-14T10:00:00Z",
                "updatedAt": "2026-12-15T10:00:00Z",
                "reviewDecision": "REVIEW_REQUIRED",
                "additions": 10,
                "deletions": 2,
                "changedFiles": 1,
                "author": { "login": "elena" },
                "reviewRequests": { "nodes": [{ "requestedReviewer": { "login": "me" } }] },
                "assignees": { "nodes": [{ "login": "me" }] },
                "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "SUCCESS" } } }] }
            }));
        }

        let page1_json = serde_json::json!({
            "data": {
                "viewer": { "login": "me" },
                "rateLimit": { "remaining": 4950, "resetAt": "2026-12-15T13:00:00Z" },
                "repository": {
                    "pullRequests": {
                        "pageInfo": { "hasNextPage": true, "endCursor": "cursor-page-1" },
                        "nodes": &nodes[..50]
                    },
                    "mergedStackPrs": { "nodes": [] }
                }
            }
        })
        .to_string();

        let page2_json = serde_json::json!({
            "data": {
                "viewer": { "login": "me" },
                "rateLimit": { "remaining": 4949, "resetAt": "2026-12-15T13:00:00Z" },
                "repository": {
                    "pullRequests": {
                        "pageInfo": { "hasNextPage": false, "endCursor": null },
                        "nodes": &nodes[50..]
                    },
                    "mergedStackPrs": { "nodes": [] }
                }
            }
        })
        .to_string();

        let p1 = parse_graphql_inbox_page(&page1_json, "/repos/core", "org/core", 1000).unwrap();
        let p2 = parse_graphql_inbox_page(&page2_json, "/repos/core", "org/core", 1000).unwrap();
        assert_eq!(p1.pull_requests.len(), 50);
        assert!(p1.has_next_page);
        assert_eq!(p1.end_cursor.as_deref(), Some("cursor-page-1"));
        assert_eq!(p2.pull_requests.len(), 15);
        assert!(!p2.has_next_page);
        assert_eq!(p1.pull_requests.len() + p2.pull_requests.len(), 65);
        assert_eq!(p1.viewer_login, "me");
        assert_eq!(p1.rate_limit_remaining, Some(4950));
        assert_eq!(p1.pull_requests[0].requested_reviewers, vec!["me"]);
        assert_eq!(p1.pull_requests[0].ci_status, "success");
    }

    #[test]
    fn parses_search_mentions_json() {
        let json = r#"[
            {"number": 413, "repository": {"nameWithOwner": "org/waylode-core"}},
            {"number": 189, "repository": {"nameWithOwner": "org/manvi-agent"}}
        ]"#;
        let parsed = parse_search_mentions_json(json).unwrap();
        assert_eq!(
            parsed,
            vec![
                ("org/waylode-core".to_string(), 413),
                ("org/manvi-agent".to_string(), 189),
            ]
        );
    }

    #[test]
    fn benchmark_10_trials_inbox_hydration_sync_parsing_and_stack_recovery() {
        use crate::engine::stacked_pr::{plan_drifted_stack_recovery, StackRecoveryPlan};
        use crate::github::inbox_cache::{InboxPullRequest, PersistedStackLink, PrInboxCache};
        use std::collections::HashMap;
        use std::time::Instant;

        fn median_and_iqr_ms(samples: &mut [f64]) -> (f64, f64, f64, f64) {
            samples.sort_by(|a, b| a.total_cmp(b));
            let n = samples.len();
            let median = if n % 2 == 0 {
                (samples[n / 2 - 1] + samples[n / 2]) / 2.0
            } else {
                samples[n / 2]
            };
            let q1 = samples[n / 4];
            let q3 = samples[(3 * n) / 4];
            (median, q3 - q1, samples[0], samples[n - 1])
        }

        // 1. Seed 5 repositories x 20 PRs (100 PRs) + stack links into SQLite cache
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("bench_inbox.v1.sqlite");
        let mut cache = PrInboxCache::open_at(&db_path).unwrap();
        let repo_paths: Vec<String> = (1..=5).map(|i| format!("/bench/repo-{i}")).collect();
        for (idx, rp) in repo_paths.iter().enumerate() {
            let slug = format!("org/repo-{}", idx + 1);
            let prs: Vec<InboxPullRequest> = (1..=20)
                .map(|n| InboxPullRequest {
                    repo_path: rp.clone(),
                    repo_slug: slug.clone(),
                    number: n,
                    title: format!("feat: change #{n} in {slug}"),
                    url: format!("https://github.com/{slug}/pull/{n}"),
                    state: "OPEN".to_string(),
                    is_draft: n % 7 == 0,
                    author: "alice".to_string(),
                    head_ref: format!("feat/change-{n}"),
                    base_ref: if n == 2 {
                        "feat/change-1".to_string()
                    } else if n == 3 {
                        "feat/change-2".to_string()
                    } else {
                        "main".to_string()
                    },
                    head_oid: format!("{n:040x}"),
                    review_decision: "REVIEW_REQUIRED".to_string(),
                    requested_reviewers: vec!["me".to_string()],
                    assignees: vec!["alice".to_string()],
                    mentions_me: n % 5 == 0,
                    ci_status: "success".to_string(),
                    created_at: "2026-12-15T10:00:00Z".to_string(),
                    updated_at: "2026-12-15T12:00:00Z".to_string(),
                    additions: 42,
                    deletions: 7,
                    changed_files: 3,
                    synced_at_ms: 1_700_000_010_000,
                })
                .collect();
            cache
                .replace_repo_prs(rp, &slug, "me", &prs, Some(4900), None, 1_700_000_010_000)
                .unwrap();
            cache
                .upsert_stack_link(rp, "feat/change-2", "feat/change-1", None, Some(2))
                .unwrap();
            cache
                .upsert_stack_link(rp, "feat/change-3", "feat/change-2", None, Some(3))
                .unwrap();
        }
        drop(cache);

        let mut hydration_ms = Vec::with_capacity(10);
        for _ in 0..10 {
            let t0 = Instant::now();
            let c = PrInboxCache::open_at(&db_path).unwrap();
            let snap = c.load_snapshot(&repo_paths).unwrap();
            let dt = t0.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(snap.pull_requests.len(), 100);
            assert_eq!(snap.stack_links.len(), 10);
            hydration_ms.push(dt);
        }

        // 2. Paginated GraphQL inbox sync parsing (50 + 15 = 65 PRs across 2 pages)
        let page1_nodes: Vec<serde_json::Value> = (1..=50)
            .map(|n| {
                serde_json::json!({
                    "number": n,
                    "title": format!("PR #{n}"),
                    "url": format!("https://github.com/org/core/pull/{n}"),
                    "state": "OPEN",
                    "isDraft": false,
                    "updatedAt": "2026-12-15T12:00:00Z",
                    "headRefName": format!("feat/b-{n}"),
                    "baseRefName": "main",
                    "headRefOid": format!("{n:040x}"),
                    "reviewDecision": "REVIEW_REQUIRED",
                    "author": { "login": "alice" },
                    "assignees": { "nodes": [{ "login": "bob" }] },
                    "reviewRequests": { "nodes": [{ "requestedReviewer": { "login": "me" } }] },
                    "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "SUCCESS" } } }] }
                })
            })
            .collect();
        let page2_nodes: Vec<serde_json::Value> = (51..=65)
            .map(|n| {
                serde_json::json!({
                    "number": n,
                    "title": format!("PR #{n}"),
                    "url": format!("https://github.com/org/core/pull/{n}"),
                    "state": "OPEN",
                    "isDraft": n % 3 == 0,
                    "updatedAt": "2026-12-15T12:00:00Z",
                    "headRefName": format!("feat/b-{n}"),
                    "baseRefName": "main",
                    "headRefOid": format!("{n:040x}"),
                    "reviewDecision": "APPROVED",
                    "author": { "login": "me" },
                    "assignees": { "nodes": [] },
                    "reviewRequests": { "nodes": [] },
                    "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "PENDING" } } }] }
                })
            })
            .collect();
        let p1_raw = serde_json::json!({
            "data": {
                "viewer": { "login": "me" },
                "rateLimit": { "remaining": 4950, "resetAt": "2026-12-15T13:00:00Z" },
                "repository": {
                    "pullRequests": {
                        "pageInfo": { "hasNextPage": true, "endCursor": "c50" },
                        "nodes": page1_nodes
                    }
                }
            }
        })
        .to_string();
        let p2_raw = serde_json::json!({
            "data": {
                "viewer": { "login": "me" },
                "rateLimit": { "remaining": 4949, "resetAt": "2026-12-15T13:00:00Z" },
                "repository": {
                    "pullRequests": {
                        "pageInfo": { "hasNextPage": false, "endCursor": null },
                        "nodes": page2_nodes
                    }
                }
            }
        })
        .to_string();

        let mut parse_ms = Vec::with_capacity(10);
        for _ in 0..10 {
            let t0 = Instant::now();
            let p1 =
                parse_graphql_inbox_page(&p1_raw, "/bench/repo-1", "org/core", 1_700_000_010_000)
                    .unwrap();
            let p2 =
                parse_graphql_inbox_page(&p2_raw, "/bench/repo-1", "org/core", 1_700_000_010_000)
                    .unwrap();
            let dt = t0.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(p1.pull_requests.len() + p2.pull_requests.len(), 65);
            parse_ms.push(dt);
        }

        // 3. Drifted-stack recovery planning (upstream squash-merge + 2 child PRs)
        let stack_links = vec![
            PersistedStackLink {
                repo_path: "/bench/repo-1".to_string(),
                branch: "feat/auth-core".to_string(),
                parent_branch: "main".to_string(),
                pr_number: Some(412),
                base_oid: None,
                updated_at_ms: 1_700_000_000_000,
            },
            PersistedStackLink {
                repo_path: "/bench/repo-1".to_string(),
                branch: "feat/auth-refresh".to_string(),
                parent_branch: "feat/auth-core".to_string(),
                pr_number: Some(413),
                base_oid: None,
                updated_at_ms: 1_700_000_000_000,
            },
            PersistedStackLink {
                repo_path: "/bench/repo-1".to_string(),
                branch: "feat/auth-webhook".to_string(),
                parent_branch: "feat/auth-refresh".to_string(),
                pr_number: Some(414),
                base_oid: None,
                updated_at_ms: 1_700_000_000_000,
            },
        ];
        let cached_prs = vec![
            InboxPullRequest {
                repo_path: "/bench/repo-1".to_string(),
                repo_slug: "org/core".to_string(),
                number: 413,
                title: "feat: refresh token".to_string(),
                url: "https://github.com/org/core/pull/413".to_string(),
                state: "OPEN".to_string(),
                is_draft: false,
                author: "alice".to_string(),
                head_ref: "feat/auth-refresh".to_string(),
                base_ref: "feat/auth-core".to_string(),
                head_oid: "a".repeat(40),
                review_decision: "REVIEW_REQUIRED".to_string(),
                requested_reviewers: vec!["me".to_string()],
                assignees: vec![],
                mentions_me: false,
                ci_status: "success".to_string(),
                created_at: "2026-12-15T10:00:00Z".to_string(),
                updated_at: "2026-12-15T12:00:00Z".to_string(),
                additions: 100,
                deletions: 20,
                changed_files: 4,
                synced_at_ms: 1_700_000_010_000,
            },
            InboxPullRequest {
                repo_path: "/bench/repo-1".to_string(),
                repo_slug: "org/core".to_string(),
                number: 414,
                title: "feat: webhook signing".to_string(),
                url: "https://github.com/org/core/pull/414".to_string(),
                state: "OPEN".to_string(),
                is_draft: false,
                author: "alice".to_string(),
                head_ref: "feat/auth-webhook".to_string(),
                base_ref: "feat/auth-refresh".to_string(),
                head_oid: "b".repeat(40),
                review_decision: "REVIEW_REQUIRED".to_string(),
                requested_reviewers: vec!["me".to_string()],
                assignees: vec![],
                mentions_me: false,
                ci_status: "pending".to_string(),
                created_at: "2026-12-15T10:00:00Z".to_string(),
                updated_at: "2026-12-15T12:00:00Z".to_string(),
                additions: 60,
                deletions: 5,
                changed_files: 2,
                synced_at_ms: 1_700_000_010_000,
            },
        ];
        let mut remote_oids = HashMap::new();
        remote_oids.insert("feat/auth-refresh".to_string(), "a".repeat(40));
        remote_oids.insert("feat/auth-webhook".to_string(), "b".repeat(40));

        let mut recovery_ms = Vec::with_capacity(10);
        for _ in 0..10 {
            let t0 = Instant::now();
            let plan: StackRecoveryPlan = plan_drifted_stack_recovery(
                "/bench/repo-1",
                "origin",
                "main",
                "feat/auth-core",
                &stack_links,
                &cached_prs,
                &remote_oids,
            )
            .unwrap();
            let dt = t0.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(plan.restack_steps.len(), 2);
            assert_eq!(plan.retarget_actions.len(), 1);
            assert_eq!(plan.push_plan.len(), 2);
            recovery_ms.push(dt);
        }

        let (hyd_med, hyd_iqr, hyd_min, hyd_max) = median_and_iqr_ms(&mut hydration_ms);
        let (prs_med, prs_iqr, prs_min, prs_max) = median_and_iqr_ms(&mut parse_ms);
        let (rec_med, rec_iqr, rec_min, rec_max) = median_and_iqr_ms(&mut recovery_ms);

        eprintln!(
            "BENCH_RESULTS hydration_5repos_100prs_ms: median={hyd_med:.3} iqr={hyd_iqr:.3} min={hyd_min:.3} max={hyd_max:.3}"
        );
        eprintln!(
            "BENCH_RESULTS graphql_sync_parse_65prs_ms: median={prs_med:.3} iqr={prs_iqr:.3} min={prs_min:.3} max={prs_max:.3}"
        );
        eprintln!(
            "BENCH_RESULTS drifted_stack_recovery_plan_ms: median={rec_med:.3} iqr={rec_iqr:.3} min={rec_min:.3} max={rec_max:.3}"
        );

        assert!(
            hyd_med < 150.0,
            "SQLite warm cache hydration median ({hyd_med:.2}ms) exceeded 150ms budget"
        );
    }
}
