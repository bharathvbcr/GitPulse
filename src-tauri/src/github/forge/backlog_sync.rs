//! Budgeted background PR backlog sync coordinator across GitHub, GitLab, and Bitbucket.
//!
//! Drains paginated open PR listings into [`PrBacklogStore`] while enforcing:
//! - Strict read-only operations (never executes merges, closes, or comments).
//! - Concurrency cap of 1 active background sync page request per forge host via
//!   [`RateGovernor::shared()`], so interactive user actions retain priority.
//! - Proactive quota budgeting and HTTP 429 pause-and-resume with persisted cursors.
//! - Incremental delta refreshes (`updatedAt` watermark on GitHub, `If-None-Match` ETag
//!   conditional requests on GitLab and Bitbucket) and full-reconciliation closed-PR eviction.

use super::backlog_cache::{CachedPullRequest, PrBacklogStore, PrBacklogSyncStatus};
use super::bitbucket::BitbucketProvider;
use super::gitlab::GitLabProvider;
use super::{ForgeKind, ForgePrPage, ForgePullRequest, ForgeQuotaSnapshot, ForgeRepoRef};
use crate::github::GitHubRepoRef;
use crate::ipc_error::CommandError;
use crate::workbench::rate_governor::RateGovernor;
use serde::Deserialize;
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Maximum pages drained in a single sync pass (200 * 50 = 10,000 open PRs).
const MAX_SYNC_PAGES: usize = 200;

/// Default minimum remaining quota reserved for interactive user actions.
const DEFAULT_QUOTA_SAFETY_FLOOR: u64 = 50;

/// GraphQL query for paginated open pull requests ordered by `UPDATED_AT DESC`,
/// including `totalCount`, `pageInfo`, and `rateLimit` for proactive budgeting.
const GITHUB_OPEN_PRS_GRAPHQL: &str = r#"query($owner: String!, $name: String!, $cursor: String) {
  repository(owner: $owner, name: $name) {
    pullRequests(states: OPEN, first: 50, after: $cursor, orderBy: { field: UPDATED_AT, direction: DESC }) {
      totalCount
      pageInfo {
        hasNextPage
        endCursor
      }
      nodes {
        number
        title
        state
        headRefName
        baseRefName
        url
        isDraft
        createdAt
        updatedAt
        reviewDecision
        isCrossRepository
        headRepositoryOwner { login }
        author { login }
        reviews(first: 1) {
          nodes { submittedAt }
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
  }
  rateLimit {
    remaining
    limit
    resetAt
  }
}"#;

/// Provider key in [`RateGovernor`] dedicated to background backlog sync for `host`.
pub fn forge_sync_provider_key(host: &str) -> String {
    format!("forge-sync:{}", host.trim().to_ascii_lowercase())
}

fn repo_dedup_key(repo: &ForgeRepoRef) -> String {
    format!(
        "{}:{}:{}",
        super::backlog_cache::forge_kind_key(repo.kind),
        repo.host.to_ascii_lowercase(),
        repo.full_path.to_ascii_lowercase()
    )
}

fn active_syncs() -> &'static Mutex<HashSet<String>> {
    static ACTIVE: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    ACTIVE.get_or_init(|| Mutex::new(HashSet::new()))
}

struct ActiveSyncGuard {
    key: String,
}

impl Drop for ActiveSyncGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = active_syncs().lock() {
            set.remove(&self.key);
        }
    }
}

fn try_claim_sync(repo: &ForgeRepoRef) -> Option<ActiveSyncGuard> {
    let key = repo_dedup_key(repo);
    let mut set = active_syncs().lock().ok()?;
    if set.contains(&key) {
        return None;
    }
    set.insert(key.clone());
    Some(ActiveSyncGuard { key })
}

/// Abstract page fetcher so multi-page reconciliation, delta stops, 304 checks,
/// and quota pause/resume are deterministically testable without network access.
pub trait PrPageFetcher: Send + Sync {
    fn fetch_page(
        &self,
        repo: &ForgeRepoRef,
        cursor: Option<&str>,
        if_none_match: Option<&str>,
    ) -> Result<ForgePrPage, CommandError>;
}

/// Live multi-forge page fetcher dispatching to GitHub GraphQL (`gh api graphql`),
/// GitLab REST v4 (`per_page=50`), and Bitbucket REST 2.0 (`pagelen=50`).
#[derive(Debug, Default, Clone, Copy)]
pub struct LiveForgePageFetcher;

impl PrPageFetcher for LiveForgePageFetcher {
    fn fetch_page(
        &self,
        repo: &ForgeRepoRef,
        cursor: Option<&str>,
        if_none_match: Option<&str>,
    ) -> Result<ForgePrPage, CommandError> {
        match repo.kind {
            ForgeKind::GitHub => fetch_github_pr_page(repo, cursor),
            ForgeKind::GitLab => GitLabProvider::new().fetch_pr_page(repo, cursor, if_none_match),
            ForgeKind::Bitbucket => {
                BitbucketProvider::new().fetch_pr_page(repo, cursor, if_none_match)
            }
        }
    }
}

/// Triggers a non-blocking background sync worker for `repo` if one is not already active.
/// Returns the current persisted [`PrBacklogSyncStatus`] immediately.
pub fn trigger_background_sync(
    repo: ForgeRepoRef,
    force_full: bool,
) -> Result<PrBacklogSyncStatus, CommandError> {
    let mut store = PrBacklogStore::open_default()?;
    let current = store.load_checkpoint(&repo)?.status;

    let Some(guard) = try_claim_sync(&repo) else {
        return Ok(current);
    };

    let syncing_status = store.update_sync_status(&repo, "syncing", None, None, None, None)?;
    drop(store);

    let bg_repo = repo.clone();
    let spawn_result = std::thread::Builder::new()
        .name("waylode-pr-backlog-sync".to_string())
        .spawn(move || {
            let _guard = guard;
            let Ok(mut bg_store) = PrBacklogStore::open_default() else {
                return;
            };
            let now_epoch = unix_now_secs();
            let now_iso = format_unix_rfc3339(now_epoch);
            let _ = sync_repo_with_fetcher(
                &mut bg_store,
                RateGovernor::shared(),
                &LiveForgePageFetcher,
                &bg_repo,
                force_full,
                DEFAULT_QUOTA_SAFETY_FLOOR,
                now_epoch,
                &now_iso,
            );
        });

    if let Err(err) = spawn_result {
        let mut store = PrBacklogStore::open_default()?;
        let msg = format!("Could not start background PR sync thread: {err}");
        let _ = store.update_sync_status(&repo, "error", None, None, None, Some(&msg));
        return Err(CommandError::from(msg));
    }

    Ok(syncing_status)
}

/// Runs a budgeted sync pass synchronously using the supplied store, governor, and fetcher.
///
/// Used both by the background worker thread and by hermetic unit tests.
#[allow(clippy::too_many_arguments)]
pub fn sync_repo_with_fetcher<F: PrPageFetcher>(
    store: &mut PrBacklogStore,
    governor: &RateGovernor,
    fetcher: &F,
    repo: &ForgeRepoRef,
    force_full: bool,
    safety_floor: u64,
    now_epoch: u64,
    now_rfc3339: &str,
) -> Result<PrBacklogSyncStatus, CommandError> {
    let provider_key = forge_sync_provider_key(&repo.host);
    // Bound background sync concurrency to 1 active page request per forge host
    // so interactive user actions retain priority.
    governor.set_provider_cap(&provider_key, 1);

    let checkpoint = store.load_checkpoint(repo)?;
    let resuming_cursor = if !force_full && !checkpoint.status.complete {
        checkpoint.cursor.clone()
    } else {
        None
    };

    let mut is_full_reconciliation = force_full || !checkpoint.status.complete;
    let sync_generation = if resuming_cursor.is_some() && checkpoint.sync_generation > 0 {
        checkpoint.sync_generation
    } else {
        checkpoint.sync_generation.saturating_add(1)
    };
    let previous_watermark = checkpoint
        .last_updated_watermark
        .clone()
        .unwrap_or_default();
    let previous_synced_count = checkpoint.status.synced_count;
    let mut cursor = resuming_cursor;
    let mut etag_for_first_page = if !force_full && cursor.is_none() {
        checkpoint.etag.clone()
    } else {
        None
    };

    let mut latest_total = checkpoint.status.total_count;
    let mut latest_etag = checkpoint.etag.clone();
    let mut latest_quota_rem = checkpoint.status.quota_remaining;
    let mut latest_quota_limit = checkpoint.status.quota_limit;

    for _page_idx in 0..MAX_SYNC_PAGES {
        // 1. Respect active 429 backoff without looping.
        if let Some(backoff) = governor.backoff_remaining(&provider_key) {
            let resume_at = now_epoch.saturating_add(backoff.as_secs().max(1));
            return store.update_sync_status(
                repo,
                "paused_quota",
                Some(resume_at),
                latest_quota_rem,
                latest_quota_limit,
                Some("Rate limit backoff active; sync paused cleanly."),
            );
        }

        // 2. Check proactive quota budget before every remote call.
        if let Err(pause) = governor.check_quota_budget(&provider_key, safety_floor, now_epoch) {
            return store.update_sync_status(
                repo,
                "paused_quota",
                Some(pause.resume_at_epoch),
                Some(pause.remaining),
                Some(pause.limit),
                Some("Remaining API quota below safety threshold; sync paused."),
            );
        }

        // 3. Acquire per-host background sync concurrency permit (cap = 1).
        let permit = match governor.acquire_within(&provider_key, Duration::from_millis(250)) {
            Ok(p) => p,
            Err(wait) => {
                let resume_at = now_epoch.saturating_add(wait.retry_after.as_secs().max(1));
                return store.update_sync_status(
                    repo,
                    "paused_quota",
                    Some(resume_at),
                    latest_quota_rem,
                    latest_quota_limit,
                    Some(&wait.to_string()),
                );
            }
        };

        let page_result =
            fetcher.fetch_page(repo, cursor.as_deref(), etag_for_first_page.as_deref());
        drop(permit);
        etag_for_first_page = None;

        let page = match page_result {
            Ok(p) => {
                governor.record_success(&provider_key);
                p
            }
            Err(err) => {
                let msg = err.message().to_string();
                if let Some(hint) = detect_forge_rate_limit(&msg, now_epoch) {
                    let delay = governor.record_rate_limit(
                        &provider_key,
                        if hint.is_zero() { None } else { Some(hint) },
                    );
                    let resume_at = now_epoch.saturating_add(delay.as_secs().max(1));
                    return store.update_sync_status(
                        repo,
                        "paused_quota",
                        Some(resume_at),
                        latest_quota_rem,
                        latest_quota_limit,
                        Some(&msg),
                    );
                }
                let _ = store.update_sync_status(
                    repo,
                    "error",
                    None,
                    latest_quota_rem,
                    latest_quota_limit,
                    Some(&msg),
                );
                return Err(err);
            }
        };

        if let Some(ref quota) = page.quota {
            governor.record_quota_at(
                &provider_key,
                quota.remaining,
                quota.limit,
                quota.reset_epoch,
                now_epoch,
            );
            latest_quota_rem = Some(quota.remaining);
            latest_quota_limit = Some(quota.limit);
        }
        if page.total_count.is_some() {
            latest_total = page.total_count;
        }
        if page.etag.is_some() {
            latest_etag = page.etag.clone();
        }

        // Conditional HTTP 304 Not Modified: nothing changed, zero extra pages needed.
        if page.not_modified {
            return store.finish_delta_refresh(
                repo,
                latest_etag.as_deref(),
                latest_total,
                now_rfc3339,
                latest_quota_rem,
                latest_quota_limit,
            );
        }

        let all_older_or_equal_watermark = !previous_watermark.is_empty()
            && !page.items.is_empty()
            && page
                .items
                .iter()
                .all(|item| item.pr.updated_at <= previous_watermark);

        // If a delta refresh detects that total_count changed (PRs opened/closed/merged),
        // upgrade to full reconciliation so closed/merged PRs are evicted cleanly at the end.
        if !is_full_reconciliation {
            if let Some(remote_total) = page.total_count {
                if remote_total != previous_synced_count {
                    is_full_reconciliation = true;
                }
            }
        }

        store.upsert_page(
            repo,
            &page.items,
            sync_generation,
            page.next_cursor.as_deref(),
            latest_etag.as_deref(),
            latest_total,
            latest_quota_rem,
            latest_quota_limit,
        )?;

        // Delta early-stop when total count is unchanged and we've reached the watermark.
        if !is_full_reconciliation && (all_older_or_equal_watermark || page.next_cursor.is_none()) {
            return store.finish_delta_refresh(
                repo,
                latest_etag.as_deref(),
                latest_total,
                now_rfc3339,
                latest_quota_rem,
                latest_quota_limit,
            );
        }

        match page.next_cursor {
            Some(next) if !next.is_empty() => {
                cursor = Some(next);
            }
            _ => {
                if is_full_reconciliation {
                    return store.finish_full_reconciliation(
                        repo,
                        sync_generation,
                        latest_total,
                        latest_etag.as_deref(),
                        now_rfc3339,
                        latest_quota_rem,
                        latest_quota_limit,
                    );
                }
                return store.finish_delta_refresh(
                    repo,
                    latest_etag.as_deref(),
                    latest_total,
                    now_rfc3339,
                    latest_quota_rem,
                    latest_quota_limit,
                );
            }
        }
    }

    // Reached MAX_SYNC_PAGES cap: preserve synced rows and pause cleanly.
    store.update_sync_status(
        repo,
        "idle",
        None,
        latest_quota_rem,
        latest_quota_limit,
        None,
    )
}

fn detect_forge_rate_limit(message: &str, now_epoch: u64) -> Option<Duration> {
    if let Some(d) = RateGovernor::detect_rate_limit_signal(message) {
        return Some(d);
    }
    let lower = message.to_ascii_lowercase();
    if lower.contains("secondary rate limit")
        || lower.contains("abuse detection")
        || lower.contains("api rate limit exceeded")
    {
        if let Some(secs) = crate::github::rate_limit_wait_secs_pub(message, now_epoch) {
            return Some(Duration::from_secs(secs));
        }
        return Some(Duration::from_secs(60));
    }
    None
}

/// Fetches one page of open GitHub PRs via `gh api graphql`.
pub fn fetch_github_pr_page(
    repo: &ForgeRepoRef,
    cursor: Option<&str>,
) -> Result<ForgePrPage, CommandError> {
    let gh_remote = GitHubRepoRef {
        host: repo.host.clone(),
        owner: repo.owner.clone(),
        name: repo.name.clone(),
    };
    let output = crate::github::capture_gh_graphql_page(
        &gh_remote,
        GITHUB_OPEN_PRS_GRAPHQL,
        cursor,
        Duration::from_secs(30),
    )?;
    if output.status_code != 0 {
        let msg = crate::github::gh_api_error_message_pub(&output);
        return Err(CommandError::from(msg));
    }
    parse_github_graphql_pr_page(output.stdout_text().as_bytes())
}

#[derive(Debug, Deserialize)]
struct GqlResponse {
    data: Option<GqlData>,
    #[serde(default)]
    errors: Vec<GqlError>,
}

#[derive(Debug, Deserialize)]
struct GqlError {
    #[serde(default)]
    message: String,
}

#[derive(Debug, Deserialize)]
struct GqlData {
    repository: Option<GqlRepository>,
    #[serde(rename = "rateLimit")]
    rate_limit: Option<GqlRateLimit>,
}

#[derive(Debug, Deserialize)]
struct GqlRateLimit {
    remaining: u64,
    limit: u64,
    #[serde(rename = "resetAt", default)]
    reset_at: String,
}

#[derive(Debug, Deserialize)]
struct GqlRepository {
    #[serde(rename = "pullRequests")]
    pull_requests: Option<GqlPrConnection>,
}

#[derive(Debug, Deserialize)]
struct GqlPrConnection {
    #[serde(rename = "totalCount", default)]
    total_count: u64,
    #[serde(rename = "pageInfo")]
    page_info: GqlPageInfo,
    #[serde(default)]
    nodes: Vec<Option<GqlPrNode>>,
}

#[derive(Debug, Deserialize)]
struct GqlPageInfo {
    #[serde(rename = "hasNextPage", default)]
    has_next_page: bool,
    #[serde(rename = "endCursor")]
    end_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GqlLogin {
    #[serde(default)]
    login: String,
}

#[derive(Debug, Deserialize)]
struct GqlReviewNode {
    #[serde(rename = "submittedAt", default)]
    submitted_at: String,
}

#[derive(Debug, Deserialize)]
struct GqlReviewsConn {
    #[serde(default)]
    nodes: Vec<Option<GqlReviewNode>>,
}

#[derive(Debug, Deserialize)]
struct GqlRollup {
    #[serde(default)]
    state: String,
}

#[derive(Debug, Deserialize)]
struct GqlCommit {
    #[serde(rename = "statusCheckRollup")]
    status_check_rollup: Option<GqlRollup>,
}

#[derive(Debug, Deserialize)]
struct GqlCommitNode {
    commit: Option<GqlCommit>,
}

#[derive(Debug, Deserialize)]
struct GqlCommitsConn {
    #[serde(default)]
    nodes: Vec<Option<GqlCommitNode>>,
}

#[derive(Debug, Deserialize)]
struct GqlPrNode {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(rename = "headRefName", default)]
    head_ref_name: String,
    #[serde(rename = "baseRefName", default)]
    base_ref_name: String,
    #[serde(default)]
    url: String,
    #[serde(rename = "isDraft", default)]
    is_draft: bool,
    #[serde(rename = "createdAt", default)]
    created_at: String,
    #[serde(rename = "updatedAt", default)]
    updated_at: String,
    #[serde(rename = "reviewDecision")]
    review_decision: Option<String>,
    #[serde(rename = "isCrossRepository", default)]
    is_cross_repository: bool,
    #[serde(rename = "headRepositoryOwner")]
    head_repository_owner: Option<GqlLogin>,
    author: Option<GqlLogin>,
    reviews: Option<GqlReviewsConn>,
    commits: Option<GqlCommitsConn>,
}

pub fn parse_github_graphql_pr_page(bytes: &[u8]) -> Result<ForgePrPage, CommandError> {
    let parsed: GqlResponse = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitHub GraphQL PR response: {e}")))?;
    if !parsed.errors.is_empty() && parsed.data.is_none() {
        let joined = parsed
            .errors
            .iter()
            .map(|e| e.message.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        return Err(CommandError::from(format!(
            "GitHub GraphQL error: {joined}"
        )));
    }
    let data = parsed
        .data
        .ok_or_else(|| CommandError::from("GitHub GraphQL response missing data"))?;
    let quota = data.rate_limit.map(|rl| ForgeQuotaSnapshot {
        remaining: rl.remaining,
        limit: rl.limit,
        reset_epoch: parse_rfc3339_utc_epoch(&rl.reset_at),
    });
    let conn = data
        .repository
        .and_then(|r| r.pull_requests)
        .ok_or_else(|| {
            CommandError::from("GitHub GraphQL response missing repository.pullRequests")
        })?;

    let mut items = Vec::with_capacity(conn.nodes.len());
    for node in conn.nodes.into_iter().flatten() {
        let first_review_at = node
            .reviews
            .and_then(|r| r.nodes.into_iter().flatten().next())
            .map(|rev| rev.submitted_at)
            .unwrap_or_default();
        let ci_status = node
            .commits
            .and_then(|c| c.nodes.into_iter().flatten().next())
            .and_then(|n| n.commit)
            .and_then(|c| c.status_check_rollup)
            .map(|r| normalize_gql_rollup_state(&r.state))
            .unwrap_or_default();
        let author = node.author.map(|a| a.login).unwrap_or_default();
        let head_owner = node
            .head_repository_owner
            .map(|o| o.login)
            .unwrap_or_else(|| author.clone());
        items.push(CachedPullRequest {
            pr: ForgePullRequest {
                number: node.number,
                title: node.title,
                state: node.state,
                head_ref: node.head_ref_name,
                base_ref: node.base_ref_name,
                url: node.url,
                is_draft: node.is_draft,
                ci_status,
                created_at: node.created_at,
                updated_at: node.updated_at,
                author,
            },
            review_decision: node.review_decision.unwrap_or_default(),
            first_review_at,
            is_cross_repository: node.is_cross_repository,
            head_owner,
        });
    }

    let next_cursor = if conn.page_info.has_next_page {
        conn.page_info.end_cursor.filter(|c| !c.is_empty())
    } else {
        None
    };

    Ok(ForgePrPage {
        items,
        next_cursor,
        total_count: Some(conn.total_count),
        etag: None,
        not_modified: false,
        quota,
    })
}

fn normalize_gql_rollup_state(state: &str) -> String {
    match state.trim().to_ascii_uppercase().as_str() {
        "SUCCESS" => "success".to_string(),
        "FAILURE" | "ERROR" => "failure".to_string(),
        "PENDING" | "EXPECTED" => "pending".to_string(),
        _ => String::new(),
    }
}

/// Parses a UTC RFC 3339 timestamp (`YYYY-MM-DDTHH:MM:SSZ`) into Unix epoch seconds.
pub fn parse_rfc3339_utc_epoch(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.len() < 20 || !s.ends_with('Z') {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: i64 = s.get(5..7)?.parse().ok()?;
    let day: i64 = s.get(8..10)?.parse().ok()?;
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    let minute: i64 = s.get(14..16)?.parse().ok()?;
    let second: i64 = s.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + hour * 3_600 + minute * 60 + second;
    u64::try_from(secs).ok()
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + if m <= 2 { 1 } else { 0 }, m, d)
}

pub fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn format_unix_rfc3339(epoch_secs: u64) -> String {
    let days = (epoch_secs / 86_400) as i64;
    let rem = epoch_secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::forge::backlog_cache::PrBacklogQuery;
    use crate::workbench::rate_governor::RateGovernorConfig;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn test_repo(kind: ForgeKind) -> ForgeRepoRef {
        ForgeRepoRef {
            kind,
            host: match kind {
                ForgeKind::GitHub => "github.com".to_string(),
                ForgeKind::GitLab => "gitlab.com".to_string(),
                ForgeKind::Bitbucket => "bitbucket.org".to_string(),
            },
            owner: "acme".to_string(),
            name: "core".to_string(),
            full_path: "acme/core".to_string(),
        }
    }

    fn make_pr(number: u64, updated_at: &str) -> CachedPullRequest {
        CachedPullRequest {
            pr: ForgePullRequest {
                number,
                title: format!("PR #{number}"),
                state: "OPEN".to_string(),
                head_ref: format!("feat/pr-{number}"),
                base_ref: "main".to_string(),
                url: format!("https://github.com/acme/core/pull/{number}"),
                is_draft: number % 10 == 0,
                ci_status: if number % 15 == 0 {
                    "failure".to_string()
                } else {
                    "success".to_string()
                },
                created_at: "2026-12-01T00:00:00Z".to_string(),
                updated_at: updated_at.to_string(),
                author: "ada".to_string(),
            },
            review_decision: String::new(),
            first_review_at: String::new(),
            is_cross_repository: false,
            head_owner: "ada".to_string(),
        }
    }

    struct MockPaginatedFetcher {
        pages: Vec<ForgePrPage>,
        calls: AtomicUsize,
    }

    impl PrPageFetcher for MockPaginatedFetcher {
        fn fetch_page(
            &self,
            _repo: &ForgeRepoRef,
            cursor: Option<&str>,
            _if_none_match: Option<&str>,
        ) -> Result<ForgePrPage, CommandError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let idx = cursor.and_then(|c| c.parse::<usize>().ok()).unwrap_or(0);
            self.pages
                .get(idx)
                .cloned()
                .ok_or_else(|| CommandError::from("missing mock page"))
        }
    }

    #[test]
    fn syncs_533_prs_across_11_pages_and_evicts_closed_prs_on_reconciliation() {
        let mut store = PrBacklogStore::open_in_memory().unwrap();
        let gov = RateGovernor::new(RateGovernorConfig::default());
        let repo = test_repo(ForgeKind::GitHub);

        // Build 11 pages totaling 533 open PRs.
        let mut pages = Vec::new();
        for page_idx in 0..11usize {
            let start = page_idx * 50 + 1;
            let end = ((page_idx + 1) * 50).min(533);
            let items: Vec<CachedPullRequest> = (start..=end)
                .map(|n| make_pr(n as u64, "2026-12-10T10:00:00Z"))
                .collect();
            let next_cursor = if end < 533 {
                Some((page_idx + 1).to_string())
            } else {
                None
            };
            pages.push(ForgePrPage {
                items,
                next_cursor,
                total_count: Some(533),
                etag: None,
                not_modified: false,
                quota: Some(ForgeQuotaSnapshot {
                    remaining: 4_950 - page_idx as u64,
                    limit: 5_000,
                    reset_epoch: Some(2_000_000_000),
                }),
            });
        }

        let fetcher = MockPaginatedFetcher {
            pages,
            calls: AtomicUsize::new(0),
        };

        let status = sync_repo_with_fetcher(
            &mut store,
            &gov,
            &fetcher,
            &repo,
            false,
            50,
            1_700_000_000,
            "2026-12-11T08:00:00Z",
        )
        .unwrap();

        assert_eq!(fetcher.calls.load(Ordering::SeqCst), 11);
        assert_eq!(status.synced_count, 533);
        assert_eq!(status.total_count, Some(533));
        assert!(status.complete);
        assert_eq!(status.status, "idle");
        assert_eq!(status.quota_remaining, Some(4_940));

        // Delta re-sync on unchanged backlog stops after 1 page!
        let delta_calls_before = fetcher.calls.load(Ordering::SeqCst);
        let delta_status = sync_repo_with_fetcher(
            &mut store,
            &gov,
            &fetcher,
            &repo,
            false,
            50,
            1_700_000_120,
            "2026-12-11T08:02:00Z",
        )
        .unwrap();
        assert_eq!(fetcher.calls.load(Ordering::SeqCst) - delta_calls_before, 1);
        assert_eq!(delta_status.synced_count, 533);

        // Now simulate 531 open PRs (PR #532 and #533 were closed/merged).
        // Delta sees total_count changed (531 != 533) -> upgrades to full reconciliation and evicts #532 and #533!
        let mut shrunk_pages = Vec::new();
        for page_idx in 0..11usize {
            let start = page_idx * 50 + 1;
            let end = ((page_idx + 1) * 50).min(531);
            let items: Vec<CachedPullRequest> = (start..=end)
                .map(|n| make_pr(n as u64, "2026-12-10T10:00:00Z"))
                .collect();
            let next_cursor = if end < 531 {
                Some((page_idx + 1).to_string())
            } else {
                None
            };
            shrunk_pages.push(ForgePrPage {
                items,
                next_cursor,
                total_count: Some(531),
                etag: None,
                not_modified: false,
                quota: Some(ForgeQuotaSnapshot {
                    remaining: 4_900,
                    limit: 5_000,
                    reset_epoch: Some(2_000_000_000),
                }),
            });
        }
        let shrunk_fetcher = MockPaginatedFetcher {
            pages: shrunk_pages,
            calls: AtomicUsize::new(0),
        };
        let after = sync_repo_with_fetcher(
            &mut store,
            &gov,
            &shrunk_fetcher,
            &repo,
            false,
            50,
            1_700_000_240,
            "2026-12-11T08:04:00Z",
        )
        .unwrap();
        assert_eq!(after.synced_count, 531);
        assert_eq!(after.total_count, Some(531));
        let search_533 = store
            .query_prs(
                &repo,
                &PrBacklogQuery {
                    search: "#533".to_string(),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(search_533.matching_count, 0);
    }

    #[test]
    fn pauses_when_quota_drops_below_threshold_and_resumes_from_saved_cursor() {
        let mut store = PrBacklogStore::open_in_memory().unwrap();
        let gov = RateGovernor::new(RateGovernorConfig::default());
        let repo = test_repo(ForgeKind::GitHub);

        // Page 0 reports low remaining quota (20 <= safety floor 50), so sync must pause
        // BEFORE requesting Page 1, preserving Page 0's rows and cursor.
        let pages = vec![
            ForgePrPage {
                items: vec![
                    make_pr(1, "2026-12-10T10:00:00Z"),
                    make_pr(2, "2026-12-10T09:00:00Z"),
                ],
                next_cursor: Some("1".to_string()),
                total_count: Some(4),
                etag: None,
                not_modified: false,
                quota: Some(ForgeQuotaSnapshot {
                    remaining: 20,
                    limit: 5_000,
                    reset_epoch: Some(1_700_000_600),
                }),
            },
            ForgePrPage {
                items: vec![
                    make_pr(3, "2026-12-10T08:00:00Z"),
                    make_pr(4, "2026-12-10T07:00:00Z"),
                ],
                next_cursor: None,
                total_count: Some(4),
                etag: None,
                not_modified: false,
                quota: Some(ForgeQuotaSnapshot {
                    remaining: 4_999,
                    limit: 5_000,
                    reset_epoch: Some(1_700_004_200),
                }),
            },
        ];
        let fetcher = MockPaginatedFetcher {
            pages,
            calls: AtomicUsize::new(0),
        };

        let paused = sync_repo_with_fetcher(
            &mut store,
            &gov,
            &fetcher,
            &repo,
            false,
            50,
            1_700_000_000,
            "2026-12-11T08:00:00Z",
        )
        .unwrap();

        assert_eq!(fetcher.calls.load(Ordering::SeqCst), 1);
        assert_eq!(paused.status, "paused_quota");
        assert_eq!(paused.synced_count, 2);
        assert_eq!(paused.total_count, Some(4));
        assert_eq!(paused.resume_at_epoch, Some(1_700_000_600));
        assert!(!paused.complete);

        // Once clock advances past reset_epoch, sync resumes from cursor "1" and completes.
        let resumed = sync_repo_with_fetcher(
            &mut store,
            &gov,
            &fetcher,
            &repo,
            false,
            50,
            1_700_000_605,
            "2026-12-11T08:10:05Z",
        )
        .unwrap();
        assert_eq!(fetcher.calls.load(Ordering::SeqCst), 2);
        assert_eq!(resumed.status, "idle");
        assert_eq!(resumed.synced_count, 4);
        assert!(resumed.complete);
    }

    #[test]
    fn conditional_304_on_gitlab_skips_redundant_pagination() {
        struct EtagFetcher {
            calls: AtomicUsize,
        }
        impl PrPageFetcher for EtagFetcher {
            fn fetch_page(
                &self,
                _repo: &ForgeRepoRef,
                _cursor: Option<&str>,
                if_none_match: Option<&str>,
            ) -> Result<ForgePrPage, CommandError> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                if if_none_match == Some("\"gl-v1\"") {
                    return Ok(ForgePrPage {
                        items: Vec::new(),
                        next_cursor: None,
                        total_count: Some(2),
                        etag: Some("\"gl-v1\"".to_string()),
                        not_modified: true,
                        quota: Some(ForgeQuotaSnapshot {
                            remaining: 1_998,
                            limit: 2_000,
                            reset_epoch: Some(1_700_003_600),
                        }),
                    });
                }
                Ok(ForgePrPage {
                    items: vec![
                        make_pr(10, "2026-12-10T10:00:00Z"),
                        make_pr(11, "2026-12-10T09:00:00Z"),
                    ],
                    next_cursor: None,
                    total_count: Some(2),
                    etag: Some("\"gl-v1\"".to_string()),
                    not_modified: false,
                    quota: Some(ForgeQuotaSnapshot {
                        remaining: 1_999,
                        limit: 2_000,
                        reset_epoch: Some(1_700_003_600),
                    }),
                })
            }
        }

        let mut store = PrBacklogStore::open_in_memory().unwrap();
        let gov = RateGovernor::new(RateGovernorConfig::default());
        let repo = test_repo(ForgeKind::GitLab);
        let fetcher = EtagFetcher {
            calls: AtomicUsize::new(0),
        };

        let first = sync_repo_with_fetcher(
            &mut store,
            &gov,
            &fetcher,
            &repo,
            false,
            50,
            1_700_000_000,
            "2026-12-11T08:00:00Z",
        )
        .unwrap();
        assert_eq!(first.synced_count, 2);
        assert!(first.complete);

        let second = sync_repo_with_fetcher(
            &mut store,
            &gov,
            &fetcher,
            &repo,
            false,
            50,
            1_700_000_120,
            "2026-12-11T08:02:00Z",
        )
        .unwrap();
        assert_eq!(fetcher.calls.load(Ordering::SeqCst), 2);
        assert_eq!(second.synced_count, 2);
        assert_eq!(
            second.last_synced_at.as_deref(),
            Some("2026-12-11T08:02:00Z")
        );
    }

    #[test]
    fn parses_github_graphql_pr_page_and_rate_limit() {
        let json = br#"{
          "data": {
            "repository": {
              "pullRequests": {
                "totalCount": 533,
                "pageInfo": { "hasNextPage": true, "endCursor": "Y3Vyc29yOjUw" },
                "nodes": [{
                  "number": 1842,
                  "title": "Implement cursor-based pagination",
                  "state": "OPEN",
                  "headRefName": "feat/forge-pagination",
                  "baseRefName": "main",
                  "url": "https://github.com/acme/core/pull/1842",
                  "isDraft": false,
                  "createdAt": "2026-12-09T10:00:00Z",
                  "updatedAt": "2026-12-11T07:00:00Z",
                  "reviewDecision": "REVIEW_REQUIRED",
                  "isCrossRepository": false,
                  "headRepositoryOwner": { "login": "ada" },
                  "author": { "login": "ada" },
                  "reviews": { "nodes": [] },
                  "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "SUCCESS" } } }] }
                }]
              }
            },
            "rateLimit": {
              "remaining": 4910,
              "limit": 5000,
              "resetAt": "2026-12-11T09:00:00Z"
            }
          }
        }"#;
        let page = parse_github_graphql_pr_page(json).unwrap();
        assert_eq!(page.total_count, Some(533));
        assert_eq!(page.next_cursor.as_deref(), Some("Y3Vyc29yOjUw"));
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].pr.number, 1842);
        assert_eq!(page.items[0].pr.ci_status, "success");
        let quota = page.quota.expect("rateLimit parsed");
        assert_eq!(quota.remaining, 4910);
        assert_eq!(quota.limit, 5000);
        assert!(quota.reset_epoch.is_some());
    }
}
