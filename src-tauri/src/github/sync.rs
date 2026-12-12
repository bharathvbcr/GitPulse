//! Persistent SQLite + conditional ETag GitHub sync coordinator.
//!
//! Serves persisted SQLite snapshots immediately on cold start or repeat reads,
//! performs conditional (`If-None-Match` / `If-Modified-Since`) revalidation in
//! the background, notifies callers when HTTP 200 yields fresher data, falls
//! back to the `gh` CLI when direct HTTP auth or proxy configuration requires
//! it, and honors [`RateGovernor::shared()`] cooldowns by continuing to serve
//! cached snapshots with staleness metadata.

use crate::github::cache::{now_ms, repo_cache_key, GitHubSyncCache};
use crate::github::http_client::{
    fetch_issues_conditional, fetch_pr_detail_conditional, fetch_pr_diff_conditional,
    fetch_prs_conditional, fetch_releases_conditional, fetch_workflow_runs_conditional,
    parse_rest_issue_list, parse_rest_pr_detail, parse_rest_pr_diff, parse_rest_pr_list,
    parse_rest_release_list, parse_rest_workflow_runs, rate_provider_key, ConditionalResponse,
    HttpFetchError,
};
use crate::github::{
    discover_github_remote, fetch_pull_request_diff, load_github_context, view_pull_request,
    GitHubContext, GitHubRepoRef, PullRequestDetail, PullRequestDiff,
};
use crate::ipc_error::CommandError;
use crate::workbench::rate_governor::RateGovernor;
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

type ContextUpdateCallback = Box<dyn Fn(GitHubContext) + Send + 'static>;
type PrDetailUpdateCallback = Box<dyn Fn(PullRequestDetail) + Send + 'static>;
type PrDiffUpdateCallback = Box<dyn Fn(PullRequestDiff) + Send + 'static>;

fn inflight_revalidations() -> &'static Mutex<HashSet<String>> {
    static SET: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashSet::new()))
}

struct InflightGuard {
    key: String,
}

impl InflightGuard {
    fn try_enter(key: String) -> Option<Self> {
        let mut guard = inflight_revalidations().lock().ok()?;
        if guard.insert(key.clone()) {
            Some(Self { key })
        } else {
            None
        }
    }
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = inflight_revalidations().lock() {
            guard.remove(&self.key);
        }
    }
}

fn endpoint_key(remote: &GitHubRepoRef, suffix: &str) -> String {
    format!("{}:{suffix}", repo_cache_key(remote))
}

fn attach_cache_metadata(
    mut ctx: GitHubContext,
    fetched_at_ms: u64,
    governor: &RateGovernor,
) -> GitHubContext {
    ctx.cached_at_ms = Some(fetched_at_ms);
    let provider = rate_provider_key(&ctx.host);
    if let Some(remaining) = governor.backoff_remaining(&provider) {
        ctx.stale = Some(true);
        ctx.rate_limit_retry_after_ms =
            Some(u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX));
    }
    ctx
}

fn is_cacheable_context(ctx: &GitHubContext) -> bool {
    ctx.available
        && ctx.error.is_none()
        && ctx.prs_error.is_none()
        && ctx.issues_error.is_none()
        && ctx.runs_error.is_none()
        && ctx.releases_error.is_none()
        && ctx.warnings.is_empty()
}

/// Attempts conditional HTTP refresh of the four sections of [`GitHubContext`].
/// Returns:
/// - `Ok(Some(updated))` when at least one section returned HTTP 200 (modified)
/// - `Ok(None)` when all sections returned HTTP 304 Not Modified
/// - `Err(HttpFetchError)` when rate-limited or fallback to `gh` is required.
fn refresh_context_conditional_http(
    cache: &GitHubSyncCache,
    remote: &GitHubRepoRef,
    baseline: Option<&GitHubContext>,
) -> Result<Option<GitHubContext>, HttpFetchError> {
    let ts = now_ms();

    let pr_key = endpoint_key(remote, "prs");
    let issue_key = endpoint_key(remote, "issues");
    let release_key = endpoint_key(remote, "releases");
    let run_key = endpoint_key(remote, "runs");

    let pr_val = cache.get_validator(&pr_key).ok().flatten();
    let issue_val = cache.get_validator(&issue_key).ok().flatten();
    let release_val = cache.get_validator(&release_key).ok().flatten();
    let run_val = cache.get_validator(&run_key).ok().flatten();

    let (pr_res, issue_res, release_res, run_res) = std::thread::scope(|s| {
        let h_pr = s.spawn(|| fetch_prs_conditional(remote, pr_val.as_ref()));
        let h_issue = s.spawn(|| fetch_issues_conditional(remote, issue_val.as_ref()));
        let h_release = s.spawn(|| fetch_releases_conditional(remote, release_val.as_ref()));
        let h_run = s.spawn(|| fetch_workflow_runs_conditional(remote, run_val.as_ref()));
        (
            h_pr.join()
                .unwrap_or_else(|_| Err(HttpFetchError::RequestFailed("thread panic".into()))),
            h_issue
                .join()
                .unwrap_or_else(|_| Err(HttpFetchError::RequestFailed("thread panic".into()))),
            h_release
                .join()
                .unwrap_or_else(|_| Err(HttpFetchError::RequestFailed("thread panic".into()))),
            h_run
                .join()
                .unwrap_or_else(|_| Err(HttpFetchError::RequestFailed("thread panic".into()))),
        )
    });

    // If any section hit a rate limit or requires fallback to `gh`, bubble that up.
    for res in [&pr_res, &issue_res, &release_res, &run_res] {
        if let Err(err @ (HttpFetchError::RateLimited { .. } | HttpFetchError::FallbackToGh(_))) =
            res
        {
            return Err(err.clone());
        }
    }

    let mut any_modified = false;
    let mut next = baseline.cloned().unwrap_or_else(|| GitHubContext {
        available: true,
        cli_present: true,
        host: remote.host.clone(),
        owner: remote.owner.clone(),
        repo: remote.name.clone(),
        html_url: remote.html_url(),
        pull_requests: Vec::new(),
        prs_truncated: false,
        prs_error: None,
        issues: Vec::new(),
        issues_truncated: false,
        issues_error: None,
        workflow_runs: Vec::new(),
        runs_error: None,
        runs_truncated: false,
        releases: Vec::new(),
        releases_truncated: false,
        releases_error: None,
        error: None,
        warnings: Vec::new(),
        stale: None,
        cached_at_ms: Some(ts),
        rate_limit_retry_after_ms: None,
    });

    // Clear stale markers on a fresh validation pass.
    next.stale = None;
    next.rate_limit_retry_after_ms = None;
    next.error = None;
    next.warnings.clear();

    let mut first_etag: Option<String> = None;

    match pr_res {
        Ok(ConditionalResponse::Modified {
            body,
            etag,
            last_modified,
        }) => {
            if let Ok((mut prs, truncated)) = parse_rest_pr_list(&body) {
                // Preserve CI / review_decision enrichment from baseline when updated_at matches.
                if let Some(prev) = baseline {
                    for pr in &mut prs {
                        if let Some(old) = prev.pull_requests.iter().find(|p| p.number == pr.number)
                        {
                            if old.updated_at == pr.updated_at {
                                if pr.ci_status == "unknown" && !old.ci_status.is_empty() {
                                    pr.ci_status = old.ci_status.clone();
                                }
                                if pr.review_decision.is_empty() && !old.review_decision.is_empty()
                                {
                                    pr.review_decision = old.review_decision.clone();
                                }
                                if pr.first_review_at.is_empty() && !old.first_review_at.is_empty()
                                {
                                    pr.first_review_at = old.first_review_at.clone();
                                }
                            }
                        }
                    }
                }
                next.pull_requests = prs;
                next.prs_truncated = truncated;
                next.prs_error = None;
                any_modified = true;
                if first_etag.is_none() {
                    first_etag = etag.clone();
                }
                let _ = cache.put_validator(&pr_key, etag.as_deref(), last_modified.as_deref(), ts);
            }
        }
        Ok(ConditionalResponse::NotModified) => {}
        Err(HttpFetchError::RequestFailed(msg)) => {
            if baseline.is_none() {
                next.prs_error = Some(msg.clone());
                next.warnings.push(format!("Pull requests: {msg}"));
            }
        }
        Err(_) => {}
    }

    match issue_res {
        Ok(ConditionalResponse::Modified {
            body,
            etag,
            last_modified,
        }) => {
            if let Ok((issues, truncated)) = parse_rest_issue_list(&body) {
                next.issues = issues;
                next.issues_truncated = truncated;
                next.issues_error = None;
                any_modified = true;
                let _ =
                    cache.put_validator(&issue_key, etag.as_deref(), last_modified.as_deref(), ts);
            }
        }
        Ok(ConditionalResponse::NotModified) => {}
        Err(HttpFetchError::RequestFailed(msg)) => {
            if baseline.is_none() {
                next.issues_error = Some(msg.clone());
                next.warnings.push(format!("Issues: {msg}"));
            }
        }
        Err(_) => {}
    }

    match release_res {
        Ok(ConditionalResponse::Modified {
            body,
            etag,
            last_modified,
        }) => {
            if let Ok((releases, truncated)) = parse_rest_release_list(&body) {
                next.releases = releases;
                next.releases_truncated = truncated;
                next.releases_error = None;
                any_modified = true;
                let _ = cache.put_validator(
                    &release_key,
                    etag.as_deref(),
                    last_modified.as_deref(),
                    ts,
                );
            }
        }
        Ok(ConditionalResponse::NotModified) => {}
        Err(HttpFetchError::RequestFailed(msg)) => {
            if baseline.is_none() {
                next.releases_error = Some(msg.clone());
                next.warnings.push(format!("Releases: {msg}"));
            }
        }
        Err(_) => {}
    }

    match run_res {
        Ok(ConditionalResponse::Modified {
            body,
            etag,
            last_modified,
        }) => {
            if let Ok((runs, truncated)) = parse_rest_workflow_runs(&body) {
                next.workflow_runs = runs;
                next.runs_truncated = truncated;
                next.runs_error = None;
                any_modified = true;
                let _ =
                    cache.put_validator(&run_key, etag.as_deref(), last_modified.as_deref(), ts);
            }
        }
        Ok(ConditionalResponse::NotModified) => {}
        Err(HttpFetchError::RequestFailed(msg)) => {
            if baseline.is_none() {
                next.runs_error = Some(msg.clone());
                next.warnings.push(format!("Workflow runs: {msg}"));
            }
        }
        Err(_) => {}
    }

    if !any_modified {
        let _ = cache.touch_repo_context(remote, ts);
        return Ok(None);
    }

    next.cached_at_ms = Some(ts);
    if is_cacheable_context(&next) {
        let _ = cache.put_repo_context(remote, &next, first_etag.as_deref(), None, ts);
    }
    Ok(Some(next))
}

/// Loads [`GitHubContext`] with SQLite-first immediate serving and background
/// conditional `If-None-Match` revalidation.
///
/// - When a cached SQLite snapshot exists, returns it immediately (decorated
///   with staleness metadata if `RateGovernor` is in cooldown) and spawns a
///   background conditional check that invokes `on_update` if HTTP 200 returns
///   changed data.
/// - On a cold cache miss, performs a synchronous fetch (conditional HTTP first,
///   falling back to `gh` CLI), persists clean results to SQLite, and returns.
pub fn load_github_context_with_sync(
    repo_path: &str,
    on_update: Option<ContextUpdateCallback>,
) -> GitHubContext {
    let Ok(Some(remote)) = discover_github_remote(repo_path) else {
        return load_github_context(repo_path);
    };

    let governor = RateGovernor::shared();
    let provider = rate_provider_key(&remote.host);

    if let Ok(cache) = GitHubSyncCache::open_default() {
        if let Ok(Some(cached)) = cache.get_repo_context(&remote) {
            let immediate =
                attach_cache_metadata(cached.context.clone(), cached.fetched_at_ms, governor);

            // Only revalidate in the background if not in rate-limit cooldown.
            if governor.backoff_remaining(&provider).is_none() {
                let bg_repo_path = repo_path.to_string();
                let bg_remote = remote.clone();
                let bg_baseline = cached.context;
                spawn_context_revalidation(bg_repo_path, bg_remote, Some(bg_baseline), on_update);
            }
            return immediate;
        }
    }

    // Cold cache miss: try direct conditional HTTP first, falling back to `gh`.
    if let Ok(cache) = GitHubSyncCache::open_default() {
        match refresh_context_conditional_http(&cache, &remote, None) {
            Ok(Some(ctx)) if is_cacheable_context(&ctx) => return ctx,
            Err(HttpFetchError::RateLimited {
                retry_after,
                message,
            }) => {
                return GitHubContext {
                    available: false,
                    cli_present: true,
                    host: remote.host.clone(),
                    owner: remote.owner.clone(),
                    repo: remote.name.clone(),
                    html_url: remote.html_url(),
                    pull_requests: Vec::new(),
                    prs_truncated: false,
                    prs_error: None,
                    issues: Vec::new(),
                    issues_truncated: false,
                    issues_error: None,
                    workflow_runs: Vec::new(),
                    runs_error: None,
                    runs_truncated: false,
                    releases: Vec::new(),
                    releases_truncated: false,
                    releases_error: None,
                    error: Some(message),
                    warnings: Vec::new(),
                    stale: Some(true),
                    cached_at_ms: None,
                    rate_limit_retry_after_ms: Some(
                        u64::try_from(retry_after.as_millis()).unwrap_or(u64::MAX),
                    ),
                };
            }
            _ => {}
        }
    }

    // Fallback to existing `gh` CLI path and persist clean snapshot to SQLite.
    let fresh = load_github_context(repo_path);
    if is_cacheable_context(&fresh) {
        if let Ok(cache) = GitHubSyncCache::open_default() {
            let _ = cache.put_repo_context(&remote, &fresh, None, None, now_ms());
        }
    }
    fresh
}

fn spawn_context_revalidation(
    repo_path: String,
    remote: GitHubRepoRef,
    baseline: Option<GitHubContext>,
    on_update: Option<ContextUpdateCallback>,
) {
    let key = format!("ctx:{}", repo_cache_key(&remote));
    let Some(guard) = InflightGuard::try_enter(key) else {
        return;
    };

    std::thread::spawn(move || {
        let _guard = guard;
        let Ok(cache) = GitHubSyncCache::open_default() else {
            return;
        };
        let baseline = baseline.or_else(|| {
            cache
                .get_repo_context(&remote)
                .ok()
                .flatten()
                .map(|c| c.context)
        });

        match refresh_context_conditional_http(&cache, &remote, baseline.as_ref()) {
            Ok(Some(updated)) => {
                if let Some(cb) = on_update {
                    cb(updated);
                }
            }
            Ok(None) => {
                // HTTP 304 Not Modified: cached snapshot is still current.
            }
            Err(HttpFetchError::RateLimited { .. }) => {
                // RateGovernor cooldown is now active; emit stale update if we have a baseline.
                if let (Some(base), Some(cb)) = (baseline, on_update) {
                    let cached_at = cache
                        .get_repo_context(&remote)
                        .ok()
                        .flatten()
                        .map_or_else(now_ms, |c| c.fetched_at_ms);
                    cb(attach_cache_metadata(
                        base,
                        cached_at,
                        RateGovernor::shared(),
                    ));
                }
            }
            Err(HttpFetchError::FallbackToGh(_)) => {
                // Fall back to `gh` CLI when direct HTTP auth or proxy requires it.
                let fresh = load_github_context(&repo_path);
                if is_cacheable_context(&fresh) {
                    let _ = cache.put_repo_context(&remote, &fresh, None, None, now_ms());
                    if let Some(cb) = on_update {
                        cb(fresh);
                    }
                }
            }
            Err(HttpFetchError::RequestFailed(err)) => {
                log::debug!("GitHub background context revalidation failed: {err}");
                if let (Some(mut base), Some(cb)) = (baseline, on_update) {
                    let cached_at = cache
                        .get_repo_context(&remote)
                        .ok()
                        .flatten()
                        .map_or_else(now_ms, |c| c.fetched_at_ms);
                    base.stale = Some(true);
                    base.cached_at_ms = Some(cached_at);
                    cb(base);
                }
            }
        }
    });
}

/// Loads [`PullRequestDetail`] with SQLite-first immediate serving and
/// background conditional `If-None-Match` revalidation.
pub fn view_pull_request_with_sync(
    repo_path: &str,
    number: u64,
    on_update: Option<PrDetailUpdateCallback>,
) -> Result<PullRequestDetail, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let Some(remote) = discover_github_remote(repo_path)? else {
        return Err("No GitHub remote configured".into());
    };

    let governor = RateGovernor::shared();
    let provider = rate_provider_key(&remote.host);

    if let Ok(cache) = GitHubSyncCache::open_default() {
        if let Ok(Some(cached)) = cache.get_pr_detail(&remote, number) {
            if governor.backoff_remaining(&provider).is_none() {
                spawn_pr_detail_revalidation(
                    repo_path.to_string(),
                    remote.clone(),
                    number,
                    Some(cached.detail.clone()),
                    on_update,
                );
            }
            return Ok(cached.detail);
        }
    }

    // Cold cache miss: try conditional HTTP first, fall back to `gh pr view`.
    if let Ok(cache) = GitHubSyncCache::open_default() {
        let key = endpoint_key(&remote, &format!("pr:{number}"));
        let validator = cache.get_validator(&key).ok().flatten();
        match fetch_pr_detail_conditional(&remote, number, validator.as_ref()) {
            Ok(ConditionalResponse::Modified {
                body,
                etag,
                last_modified,
            }) => {
                if let Ok(detail) = parse_rest_pr_detail(&body, None) {
                    let ts = now_ms();
                    let _ = cache.put_pr_detail(
                        &remote,
                        &detail,
                        etag.as_deref(),
                        last_modified.as_deref(),
                        ts,
                    );
                    let _ =
                        cache.put_validator(&key, etag.as_deref(), last_modified.as_deref(), ts);
                    return Ok(detail);
                }
            }
            Err(HttpFetchError::RateLimited { message, .. }) => {
                return Err(CommandError::from(message));
            }
            _ => {}
        }
    }

    let fresh = view_pull_request(repo_path, number)?;
    if let Ok(cache) = GitHubSyncCache::open_default() {
        let _ = cache.put_pr_detail(&remote, &fresh, None, None, now_ms());
    }
    Ok(fresh)
}

fn spawn_pr_detail_revalidation(
    repo_path: String,
    remote: GitHubRepoRef,
    number: u64,
    prior: Option<PullRequestDetail>,
    on_update: Option<PrDetailUpdateCallback>,
) {
    let inflight_key = format!("pr:{}:{number}", repo_cache_key(&remote));
    let Some(guard) = InflightGuard::try_enter(inflight_key) else {
        return;
    };

    std::thread::spawn(move || {
        let _guard = guard;
        let Ok(cache) = GitHubSyncCache::open_default() else {
            return;
        };
        let key = endpoint_key(&remote, &format!("pr:{number}"));
        let validator = cache.get_validator(&key).ok().flatten();

        match fetch_pr_detail_conditional(&remote, number, validator.as_ref()) {
            Ok(ConditionalResponse::NotModified) => {
                let _ = cache.touch_pr_detail(&remote, number, now_ms());
            }
            Ok(ConditionalResponse::Modified {
                body,
                etag,
                last_modified,
            }) => {
                if let Ok(detail) = parse_rest_pr_detail(&body, prior.as_ref()) {
                    let ts = now_ms();
                    let _ = cache.put_pr_detail(
                        &remote,
                        &detail,
                        etag.as_deref(),
                        last_modified.as_deref(),
                        ts,
                    );
                    let _ =
                        cache.put_validator(&key, etag.as_deref(), last_modified.as_deref(), ts);
                    if let Some(cb) = on_update {
                        cb(detail);
                    }
                }
            }
            Err(HttpFetchError::FallbackToGh(_)) => {
                if let Ok(fresh) = view_pull_request(&repo_path, number) {
                    let _ = cache.put_pr_detail(&remote, &fresh, None, None, now_ms());
                    if let Some(cb) = on_update {
                        cb(fresh);
                    }
                }
            }
            Err(_) => {}
        }
    });
}

/// Loads [`PullRequestDiff`] with SQLite-first (`head_oid`-keyed) immediate
/// serving and background conditional `If-None-Match` revalidation.
pub fn fetch_pull_request_diff_with_sync(
    repo_path: &str,
    number: u64,
    on_update: Option<PrDiffUpdateCallback>,
) -> Result<PullRequestDiff, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let Some(remote) = discover_github_remote(repo_path)? else {
        return Err("No GitHub remote configured".into());
    };

    let governor = RateGovernor::shared();
    let provider = rate_provider_key(&remote.host);
    let ts = now_ms();

    let known_head_oid = GitHubSyncCache::open_default()
        .ok()
        .and_then(|c| c.get_pr_detail(&remote, number).ok().flatten())
        .map(|d| d.head_oid);

    if let Ok(cache) = GitHubSyncCache::open_default() {
        if let Ok(Some(cached)) = cache.get_pr_diff(&remote, number, known_head_oid.as_deref(), ts)
        {
            if governor.backoff_remaining(&provider).is_none() {
                spawn_pr_diff_revalidation(
                    repo_path.to_string(),
                    remote.clone(),
                    number,
                    known_head_oid.unwrap_or_else(|| cached.head_oid.clone()),
                    on_update,
                );
            }
            return Ok(cached.diff);
        }
    }

    let head_oid = known_head_oid.unwrap_or_else(|| "latest".to_string());

    // Cold cache miss: try conditional HTTP first, fall back to `gh pr diff`.
    if let Ok(cache) = GitHubSyncCache::open_default() {
        let key = endpoint_key(&remote, &format!("pr-diff:{number}"));
        let validator = cache.get_validator(&key).ok().flatten();
        match fetch_pr_diff_conditional(&remote, number, validator.as_ref()) {
            Ok(ConditionalResponse::Modified {
                body,
                etag,
                last_modified,
            }) => {
                let diff = parse_rest_pr_diff(number, &body);
                let now = now_ms();
                let _ = cache.put_pr_diff(
                    &remote,
                    &head_oid,
                    &diff,
                    etag.as_deref(),
                    last_modified.as_deref(),
                    now,
                );
                let _ = cache.put_validator(&key, etag.as_deref(), last_modified.as_deref(), now);
                return Ok(diff);
            }
            Err(HttpFetchError::RateLimited { message, .. }) => {
                return Err(CommandError::from(message));
            }
            _ => {}
        }
    }

    let fresh = fetch_pull_request_diff(repo_path, number)?;
    if let Ok(cache) = GitHubSyncCache::open_default() {
        let _ = cache.put_pr_diff(&remote, &head_oid, &fresh, None, None, now_ms());
    }
    Ok(fresh)
}

fn spawn_pr_diff_revalidation(
    repo_path: String,
    remote: GitHubRepoRef,
    number: u64,
    head_oid: String,
    on_update: Option<PrDiffUpdateCallback>,
) {
    let inflight_key = format!("pr-diff:{}:{number}", repo_cache_key(&remote));
    let Some(guard) = InflightGuard::try_enter(inflight_key) else {
        return;
    };

    std::thread::spawn(move || {
        let _guard = guard;
        let Ok(cache) = GitHubSyncCache::open_default() else {
            return;
        };
        let key = endpoint_key(&remote, &format!("pr-diff:{number}"));
        let validator = cache.get_validator(&key).ok().flatten();

        match fetch_pr_diff_conditional(&remote, number, validator.as_ref()) {
            Ok(ConditionalResponse::NotModified) => {}
            Ok(ConditionalResponse::Modified {
                body,
                etag,
                last_modified,
            }) => {
                let diff = parse_rest_pr_diff(number, &body);
                let now = now_ms();
                let _ = cache.put_pr_diff(
                    &remote,
                    &head_oid,
                    &diff,
                    etag.as_deref(),
                    last_modified.as_deref(),
                    now,
                );
                let _ = cache.put_validator(&key, etag.as_deref(), last_modified.as_deref(), now);
                if let Some(cb) = on_update {
                    cb(diff);
                }
            }
            Err(HttpFetchError::FallbackToGh(_)) => {
                if let Ok(fresh) = fetch_pull_request_diff(&repo_path, number) {
                    let _ = cache.put_pr_diff(&remote, &head_oid, &fresh, None, None, now_ms());
                    if let Some(cb) = on_update {
                        cb(fresh);
                    }
                }
            }
            Err(_) => {}
        }
    });
}

/// Triggers targeted background conditional revalidation for a single
/// repository after `cmd_fetch`, `cmd_push`, or `cmd_github_pr_action`.
pub fn revalidate_repo_in_background(
    repo_path: &str,
    pr_number: Option<u64>,
    on_context_update: Option<ContextUpdateCallback>,
    on_pr_detail_update: Option<PrDetailUpdateCallback>,
    on_pr_diff_update: Option<PrDiffUpdateCallback>,
) {
    let Ok(Some(remote)) = discover_github_remote(repo_path) else {
        return;
    };

    let provider = rate_provider_key(&remote.host);
    if RateGovernor::shared()
        .backoff_remaining(&provider)
        .is_some()
    {
        return;
    }

    spawn_context_revalidation(
        repo_path.to_string(),
        remote.clone(),
        None,
        on_context_update,
    );

    if let Some(number) = pr_number.filter(|&n| n > 0) {
        let prior = GitHubSyncCache::open_default()
            .ok()
            .and_then(|c| c.get_pr_detail(&remote, number).ok().flatten());
        let head_oid = prior
            .as_ref()
            .map(|p| p.head_oid.clone())
            .unwrap_or_else(|| "latest".to_string());
        spawn_pr_detail_revalidation(
            repo_path.to_string(),
            remote.clone(),
            number,
            prior.map(|p| p.detail),
            on_pr_detail_update,
        );
        spawn_pr_diff_revalidation(
            repo_path.to_string(),
            remote,
            number,
            head_oid,
            on_pr_diff_update,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::rate_governor::RateGovernorConfig;
    use std::time::Duration;

    #[test]
    fn rate_limited_cached_context_carries_staleness_metadata() {
        let gov = RateGovernor::new(RateGovernorConfig::default());
        gov.record_rate_limit(
            &rate_provider_key("github.com"),
            Some(Duration::from_secs(20)),
        );

        let ctx = GitHubContext {
            available: true,
            cli_present: true,
            host: "github.com".to_string(),
            owner: "octocat".to_string(),
            repo: "hello".to_string(),
            html_url: "https://github.com/octocat/hello".to_string(),
            pull_requests: Vec::new(),
            prs_truncated: false,
            prs_error: None,
            issues: Vec::new(),
            issues_truncated: false,
            issues_error: None,
            workflow_runs: Vec::new(),
            runs_error: None,
            runs_truncated: false,
            releases: Vec::new(),
            releases_truncated: false,
            releases_error: None,
            error: None,
            warnings: Vec::new(),
            stale: None,
            cached_at_ms: None,
            rate_limit_retry_after_ms: None,
        };

        let decorated = attach_cache_metadata(ctx, 123_456, &gov);
        assert_eq!(decorated.stale, Some(true));
        assert_eq!(decorated.cached_at_ms, Some(123_456));
        assert!(decorated.rate_limit_retry_after_ms.unwrap_or(0) > 0);
    }

    #[test]
    fn inflight_guard_deduplicates_concurrent_revalidations() {
        let key = "test:dedup:github.com/o/r".to_string();
        let first = InflightGuard::try_enter(key.clone());
        assert!(first.is_some());
        assert!(InflightGuard::try_enter(key.clone()).is_none());
        drop(first);
        assert!(InflightGuard::try_enter(key).is_some());
    }
}
