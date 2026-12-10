//! Unified backend sync coordinator for remote forge and CI polling.
//!
//! Owns:
//! - Bounded per-repository cache entries (LRU-capped across repositories and per-repo endpoints).
//! - In-flight request deduplication via [`SingleFlight`] so overlapping reads from UI panels
//!   and background watchers (`workbench::ci_watch`) share one underlying `gh` / HTTP call.
//! - Conditional `If-None-Match` / `ETag` payload caching for HTTP 304 reuse.
//! - Shared per-host rate-limit backoff windows so UI polls and background watchers pause together.
//! - Git mutation invalidation (`cmd_fetch`, `cmd_pull`, `cmd_push`) with `remote-sync-invalidated`
//!   Tauri event notification.

use crate::github::actions::WorkflowsReport;
use crate::github::{GitHubContext, GitHubRunsReport};
use crate::lru_map::LruMap;
use crate::singleflight::SingleFlight;
use crate::supervisor::lock_or_recover;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Tauri event emitted after a local git fetch, pull, or push invalidates cached remote state.
pub const REMOTE_SYNC_INVALIDATED_EVENT: &str = "remote-sync-invalidated";

/// Maximum number of distinct repositories retained in memory at once.
pub const MAX_CACHED_REPOS: usize = 64;

/// Maximum number of conditional HTTP/ETag endpoints retained per repository.
pub const MAX_ENDPOINTS_PER_REPO: usize = 16;

/// Hard upper bound on any cached HTTP response body (matches forge 512 KiB limit).
pub const MAX_CACHED_BODY_BYTES: usize = 512 * 1024;

/// Maximum number of tracked rate-limited hosts.
pub const MAX_RATE_LIMITED_HOSTS: usize = 32;

/// Short coalescing window for workflow run polls shared between `GitHubPanel` and `ci_watch`.
pub const DEFAULT_RUNS_FRESH_TTL: Duration = Duration::from_secs(4);

/// Short coalescing window for full `GitHubContext` snapshots.
pub const DEFAULT_CONTEXT_FRESH_TTL: Duration = Duration::from_secs(5);

/// Coalescing window for workflow definition listings.
pub const DEFAULT_WORKFLOWS_FRESH_TTL: Duration = Duration::from_secs(15);

/// Fallback backoff duration when a host signals rate limiting without `Retry-After` / reset headers.
pub const DEFAULT_RATE_LIMIT_BACKOFF: Duration = Duration::from_secs(60);

/// Hard ceiling on per-host rate-limit backoff so a bad header cannot wedge polling indefinitely.
pub const MAX_RATE_LIMIT_BACKOFF: Duration = Duration::from_secs(300);

const MAX_ETAG_LEN: usize = 256;

/// Event payload broadcast on [`REMOTE_SYNC_INVALIDATED_EVENT`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteSyncInvalidatedEvent {
    pub repo_path: String,
    pub mutation: String,
}

/// Cached conditional HTTP response for a single endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedEndpoint {
    pub etag: Option<String>,
    pub body: Vec<u8>,
    pub stored_at: Instant,
}

/// Active rate-limit backoff window for a remote host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimitState {
    pub remaining: Duration,
    pub reason: String,
}

#[derive(Debug, Clone)]
struct CachedSnapshot<T> {
    value: T,
    stored_at: Instant,
}

struct RepoSyncCache {
    generation: u64,
    endpoints: LruMap<String, CachedEndpoint>,
    context: Option<CachedSnapshot<GitHubContext>>,
    runs: Option<CachedSnapshot<GitHubRunsReport>>,
    workflows: Option<CachedSnapshot<WorkflowsReport>>,
}

impl RepoSyncCache {
    fn new(generation: u64) -> Self {
        Self {
            generation,
            endpoints: LruMap::new(MAX_ENDPOINTS_PER_REPO),
            context: None,
            runs: None,
            workflows: None,
        }
    }
}

#[derive(Debug, Clone)]
struct HostBackoffEntry {
    until: Instant,
    reason: String,
}

struct SyncState {
    repos: LruMap<String, RepoSyncCache>,
    generations: LruMap<String, u64>,
    host_backoffs: LruMap<String, HostBackoffEntry>,
}

impl SyncState {
    fn new(max_repos: usize) -> Self {
        Self {
            repos: LruMap::new(max_repos),
            generations: LruMap::new(max_repos.saturating_mul(2).max(16)),
            host_backoffs: LruMap::new(MAX_RATE_LIMITED_HOSTS),
        }
    }

    fn generation_of(&mut self, repo_key: &str) -> u64 {
        self.generations.get(repo_key).copied().unwrap_or(0)
    }

    fn bump_generation(&mut self, repo_key: &str) -> u64 {
        let next = self.generation_of(repo_key).wrapping_add(1);
        self.generations.insert(repo_key.to_string(), next);
        next
    }
}

struct RemoteSyncInner {
    state: Mutex<SyncState>,
    context_flights: SingleFlight<String, GitHubContext>,
    runs_flights: SingleFlight<String, GitHubRunsReport>,
    workflows_flights: SingleFlight<String, WorkflowsReport>,
    runs_ttl: Duration,
    context_ttl: Duration,
    workflows_ttl: Duration,
}

/// Managed Tauri state service coordinating remote sync caching, ETag revalidation,
/// in-flight deduplication, shared per-host rate-limit backoff, and git mutation invalidation.
#[derive(Clone)]
pub struct RemoteSyncCoordinator {
    inner: Arc<RemoteSyncInner>,
}

impl Default for RemoteSyncCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

static GLOBAL_COORDINATOR: OnceLock<RemoteSyncCoordinator> = OnceLock::new();

impl RemoteSyncCoordinator {
    /// Process-wide fallback coordinator used by non-Tauri callers that do not hold `tauri::State`.
    pub fn global() -> &'static Self {
        GLOBAL_COORDINATOR.get_or_init(Self::new)
    }

    pub fn new() -> Self {
        Self::with_limits(
            MAX_CACHED_REPOS,
            DEFAULT_CONTEXT_FRESH_TTL,
            DEFAULT_RUNS_FRESH_TTL,
            DEFAULT_WORKFLOWS_FRESH_TTL,
        )
    }

    pub fn with_limits(
        max_repos: usize,
        context_ttl: Duration,
        runs_ttl: Duration,
        workflows_ttl: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(RemoteSyncInner {
                state: Mutex::new(SyncState::new(max_repos)),
                context_flights: SingleFlight::default(),
                runs_flights: SingleFlight::default(),
                workflows_flights: SingleFlight::default(),
                runs_ttl,
                context_ttl,
                workflows_ttl,
            }),
        }
    }

    /// Normalizes a repository path into a stable cache key.
    pub fn normalize_repo_key(repo_path: &str) -> String {
        let trimmed = repo_path.trim();
        let stripped = trimmed.trim_end_matches(['/', '\\']);
        if stripped.is_empty() {
            trimmed.to_string()
        } else {
            stripped.to_string()
        }
    }

    fn normalize_host(host: &str) -> String {
        host.trim().to_ascii_lowercase()
    }

    /// Current invalidation generation for `repo_path`.
    pub fn repo_generation(&self, repo_path: &str) -> u64 {
        let key = Self::normalize_repo_key(repo_path);
        lock_or_recover(&self.inner.state).generation_of(&key)
    }

    /// Returns the active rate-limit backoff window for `host`, if any.
    pub fn rate_limit_remaining(&self, host: &str) -> Option<RateLimitState> {
        let host_key = Self::normalize_host(host);
        if host_key.is_empty() {
            return None;
        }
        let now = Instant::now();
        let mut state = lock_or_recover(&self.inner.state);
        let entry = state.host_backoffs.get(&host_key)?.clone();
        if now < entry.until {
            Some(RateLimitState {
                remaining: entry.until.saturating_duration_since(now),
                reason: entry.reason,
            })
        } else {
            None
        }
    }

    /// Records a shared per-host rate-limit backoff window.
    pub fn record_rate_limit(
        &self,
        host: &str,
        retry_after: Option<Duration>,
        reason: impl Into<String>,
    ) {
        let host_key = Self::normalize_host(host);
        if host_key.is_empty() {
            return;
        }
        let wait = retry_after
            .unwrap_or(DEFAULT_RATE_LIMIT_BACKOFF)
            .clamp(Duration::from_secs(1), MAX_RATE_LIMIT_BACKOFF);
        let until = Instant::now() + wait;
        let reason = reason.into();
        let mut state = lock_or_recover(&self.inner.state);
        state
            .host_backoffs
            .insert(host_key, HostBackoffEntry { until, reason });
    }

    /// Clears a host's rate-limit backoff (primarily for tests).
    #[cfg(test)]
    pub fn clear_rate_limit(&self, host: &str) {
        let host_key = Self::normalize_host(host);
        let mut state = lock_or_recover(&self.inner.state);
        state.host_backoffs.insert(
            host_key,
            HostBackoffEntry {
                until: Instant::now(),
                reason: String::new(),
            },
        );
    }

    /// Looks up a cached conditional endpoint response for `repo_path` + `endpoint`.
    pub fn cached_endpoint(&self, repo_path: &str, endpoint: &str) -> Option<CachedEndpoint> {
        let key = Self::normalize_repo_key(repo_path);
        let mut state = lock_or_recover(&self.inner.state);
        let repo = state.repos.get_mut(&key)?;
        repo.endpoints.get(endpoint).cloned()
    }

    /// Looks up only the cached ETag header value for `repo_path` + `endpoint`.
    pub fn cached_etag(&self, repo_path: &str, endpoint: &str) -> Option<String> {
        self.cached_endpoint(repo_path, endpoint)
            .and_then(|entry| entry.etag)
    }

    /// Stores a conditional endpoint response if it fits within size caps and was not
    /// superseded by a repository invalidation while in flight.
    pub fn store_endpoint(
        &self,
        repo_path: &str,
        endpoint: &str,
        etag: Option<String>,
        body: Vec<u8>,
        expected_generation: u64,
    ) {
        if body.len() > MAX_CACHED_BODY_BYTES {
            return;
        }
        let clean_etag = etag.and_then(sanitize_etag);
        let key = Self::normalize_repo_key(repo_path);
        let mut state = lock_or_recover(&self.inner.state);
        let current_gen = state.generation_of(&key);
        if current_gen != expected_generation {
            return;
        }
        let repo = state
            .repos
            .get_or_insert_with(key, || RepoSyncCache::new(current_gen));
        repo.generation = current_gen;
        repo.endpoints.insert(
            endpoint.to_string(),
            CachedEndpoint {
                etag: clean_etag,
                body,
                stored_at: Instant::now(),
            },
        );
    }

    /// Returns a fresh cached `GitHubContext`, or coalesces concurrent callers via `SingleFlight`.
    /// Degraded or errored contexts are never cached as healthy.
    pub fn get_or_load_context(
        &self,
        repo_path: &str,
        load: impl FnOnce() -> GitHubContext,
    ) -> GitHubContext {
        let key = Self::normalize_repo_key(repo_path);
        if let Some(hit) = self.fresh_context(&key) {
            return hit;
        }
        let mut loader = Some(load);
        self.inner.context_flights.run(key.clone(), || {
            if let Some(hit) = self.fresh_context(&key) {
                return hit;
            }
            let gen_before = self.repo_generation(&key);
            let value = loader.take().expect("singleflight leader runs once")();
            if is_clean_context(&value) {
                self.store_context(&key, value.clone(), gen_before);
            }
            value
        })
    }

    /// Returns a fresh cached `GitHubRunsReport`, or coalesces concurrent callers via `SingleFlight`.
    /// Unchecked or errored reports are never cached as healthy.
    pub fn get_or_load_runs(
        &self,
        repo_path: &str,
        load: impl FnOnce() -> GitHubRunsReport,
    ) -> GitHubRunsReport {
        let key = Self::normalize_repo_key(repo_path);
        if let Some(hit) = self.fresh_runs(&key) {
            return hit;
        }
        let mut loader = Some(load);
        self.inner.runs_flights.run(key.clone(), || {
            if let Some(hit) = self.fresh_runs(&key) {
                return hit;
            }
            let gen_before = self.repo_generation(&key);
            let value = loader.take().expect("singleflight leader runs once")();
            if is_clean_runs(&value) {
                self.store_runs(&key, value.clone(), gen_before);
            }
            value
        })
    }

    /// Returns a fresh cached `WorkflowsReport`, or coalesces concurrent callers via `SingleFlight`.
    /// Unavailable or errored reports are never cached as healthy.
    pub fn get_or_load_workflows(
        &self,
        repo_path: &str,
        load: impl FnOnce() -> WorkflowsReport,
    ) -> WorkflowsReport {
        let key = Self::normalize_repo_key(repo_path);
        if let Some(hit) = self.fresh_workflows(&key) {
            return hit;
        }
        let mut loader = Some(load);
        self.inner.workflows_flights.run(key.clone(), || {
            if let Some(hit) = self.fresh_workflows(&key) {
                return hit;
            }
            let gen_before = self.repo_generation(&key);
            let value = loader.take().expect("singleflight leader runs once")();
            if is_clean_workflows(&value) {
                self.store_workflows(&key, value.clone(), gen_before);
            }
            value
        })
    }

    /// Evicts cached snapshots and conditional endpoint payloads for `repo_path` and advances its
    /// invalidation generation so in-flight pre-mutation reads cannot repopulate stale data.
    pub fn invalidate_repo(&self, repo_path: &str) {
        let key = Self::normalize_repo_key(repo_path);
        let mut state = lock_or_recover(&self.inner.state);
        let next_gen = state.bump_generation(&key);
        if let Some(repo) = state.repos.get_mut(&key) {
            repo.generation = next_gen;
            repo.endpoints.clear();
            repo.context = None;
            repo.runs = None;
            repo.workflows = None;
        }
    }

    /// Invalidates `repo_path` and passes the resulting event to `emit`.
    pub fn invalidate_and_notify(
        &self,
        repo_path: &str,
        mutation: &str,
        emit: impl FnOnce(RemoteSyncInvalidatedEvent),
    ) {
        self.invalidate_repo(repo_path);
        emit(RemoteSyncInvalidatedEvent {
            repo_path: repo_path.to_string(),
            mutation: mutation.to_string(),
        });
    }

    /// Invalidates `repo_path` and broadcasts [`REMOTE_SYNC_INVALIDATED_EVENT`] to mounted panels.
    #[cfg(feature = "gui")]
    pub fn invalidate_and_emit(&self, app: &tauri::AppHandle, repo_path: &str, mutation: &str) {
        self.invalidate_and_notify(repo_path, mutation, |event| {
            use tauri::Emitter;
            if let Err(error) = app.emit(REMOTE_SYNC_INVALIDATED_EVENT, event) {
                log::debug!("remote sync invalidation event not delivered: {error}");
            }
        });
    }

    /// Number of repositories currently held in the LRU cache (for tests and diagnostics).
    pub fn cached_repo_count(&self) -> usize {
        lock_or_recover(&self.inner.state).repos.len()
    }

    fn fresh_context(&self, key: &str) -> Option<GitHubContext> {
        let now = Instant::now();
        let mut state = lock_or_recover(&self.inner.state);
        let repo = state.repos.get_mut(key)?;
        let snap = repo.context.as_ref()?;
        if now.saturating_duration_since(snap.stored_at) < self.inner.context_ttl {
            Some(snap.value.clone())
        } else {
            None
        }
    }

    fn store_context(&self, key: &str, value: GitHubContext, expected_generation: u64) {
        let mut state = lock_or_recover(&self.inner.state);
        let current_gen = state.generation_of(key);
        if current_gen != expected_generation {
            return;
        }
        let repo = state
            .repos
            .get_or_insert_with(key.to_string(), || RepoSyncCache::new(current_gen));
        repo.generation = current_gen;
        repo.context = Some(CachedSnapshot {
            value,
            stored_at: Instant::now(),
        });
    }

    fn fresh_runs(&self, key: &str) -> Option<GitHubRunsReport> {
        let now = Instant::now();
        let mut state = lock_or_recover(&self.inner.state);
        let repo = state.repos.get_mut(key)?;
        let snap = repo.runs.as_ref()?;
        if now.saturating_duration_since(snap.stored_at) < self.inner.runs_ttl {
            Some(snap.value.clone())
        } else {
            None
        }
    }

    fn store_runs(&self, key: &str, value: GitHubRunsReport, expected_generation: u64) {
        let mut state = lock_or_recover(&self.inner.state);
        let current_gen = state.generation_of(key);
        if current_gen != expected_generation {
            return;
        }
        let repo = state
            .repos
            .get_or_insert_with(key.to_string(), || RepoSyncCache::new(current_gen));
        repo.generation = current_gen;
        repo.runs = Some(CachedSnapshot {
            value,
            stored_at: Instant::now(),
        });
    }

    fn fresh_workflows(&self, key: &str) -> Option<WorkflowsReport> {
        let now = Instant::now();
        let mut state = lock_or_recover(&self.inner.state);
        let repo = state.repos.get_mut(key)?;
        let snap = repo.workflows.as_ref()?;
        if now.saturating_duration_since(snap.stored_at) < self.inner.workflows_ttl {
            Some(snap.value.clone())
        } else {
            None
        }
    }

    fn store_workflows(&self, key: &str, value: WorkflowsReport, expected_generation: u64) {
        let mut state = lock_or_recover(&self.inner.state);
        let current_gen = state.generation_of(key);
        if current_gen != expected_generation {
            return;
        }
        let repo = state
            .repos
            .get_or_insert_with(key.to_string(), || RepoSyncCache::new(current_gen));
        repo.generation = current_gen;
        repo.workflows = Some(CachedSnapshot {
            value,
            stored_at: Instant::now(),
        });
    }
}

fn sanitize_etag(raw: String) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_ETAG_LEN || trimmed.chars().any(|c| c.is_control())
    {
        return None;
    }
    Some(trimmed.to_string())
}

fn is_clean_context(ctx: &GitHubContext) -> bool {
    ctx.available
        && ctx.error.is_none()
        && ctx.prs_error.is_none()
        && ctx.issues_error.is_none()
        && ctx.runs_error.is_none()
        && ctx.releases_error.is_none()
        && ctx.warnings.is_empty()
}

fn is_clean_runs(report: &GitHubRunsReport) -> bool {
    report.available && report.checked && report.error.is_none()
}

fn is_clean_workflows(report: &WorkflowsReport) -> bool {
    report.available && report.error.is_none()
}

/// Formats a consistent, human-readable backoff message for callers paused by shared rate-limit state.
pub fn format_rate_limit_backoff(host: &str, state: &RateLimitState) -> String {
    let secs = state.remaining.as_secs().max(1);
    if state.reason.trim().is_empty() {
        format!("Rate limited by {host}; retrying in {secs}s")
    } else {
        format!("{} (retrying in {secs}s)", state.reason.trim())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn sample_runs(owner: &str, repo: &str) -> GitHubRunsReport {
        GitHubRunsReport {
            available: true,
            checked: true,
            cli_present: true,
            owner: owner.to_string(),
            repo: repo.to_string(),
            runs: Vec::new(),
            truncated: false,
            error: None,
            went_red: Vec::new(),
        }
    }

    fn sample_context(owner: &str, repo: &str) -> GitHubContext {
        GitHubContext {
            available: true,
            cli_present: true,
            host: "github.com".to_string(),
            owner: owner.to_string(),
            repo: repo.to_string(),
            html_url: format!("https://github.com/{owner}/{repo}"),
            pull_requests: Vec::new(),
            prs_truncated: false,
            prs_error: None,
            issues: Vec::new(),
            issues_truncated: false,
            issues_error: None,
            workflow_runs: Vec::new(),
            runs_truncated: false,
            runs_error: None,
            releases: Vec::new(),
            releases_truncated: false,
            releases_error: None,
            error: None,
            warnings: Vec::new(),
        }
    }

    #[test]
    fn deduplicates_concurrent_reads_for_the_same_repository() {
        let coord = RemoteSyncCoordinator::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(std::sync::Barrier::new(4));

        let handles: Vec<_> = (0..4)
            .map(|_| {
                let coord = coord.clone();
                let calls = Arc::clone(&calls);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    coord.get_or_load_runs("/tmp/repo-a", || {
                        calls.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(80));
                        sample_runs("acme", "repo-a")
                    })
                })
            })
            .collect();

        for handle in handles {
            let report = handle.join().unwrap();
            assert!(report.checked);
            assert_eq!(report.owner, "acme");
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "overlapping polls for the same repo must share one in-flight call"
        );
    }

    #[test]
    fn stores_etag_payloads_and_evicts_on_invalidation() {
        let coord = RemoteSyncCoordinator::new();
        let gen = coord.repo_generation("/tmp/repo-b");
        coord.store_endpoint(
            "/tmp/repo-b",
            "repos/acme/app/actions/runs?per_page=21",
            Some("\"etag-1\"".to_string()),
            br#"{"workflow_runs":[]}"#.to_vec(),
            gen,
        );

        assert_eq!(
            coord.cached_etag("/tmp/repo-b", "repos/acme/app/actions/runs?per_page=21"),
            Some("\"etag-1\"".to_string())
        );

        let mut emitted = None;
        coord.invalidate_and_notify("/tmp/repo-b", "push", |ev| emitted = Some(ev));
        assert_eq!(
            emitted,
            Some(RemoteSyncInvalidatedEvent {
                repo_path: "/tmp/repo-b".to_string(),
                mutation: "push".to_string(),
            })
        );
        assert!(coord
            .cached_endpoint("/tmp/repo-b", "repos/acme/app/actions/runs?per_page=21")
            .is_none());

        // Stale write from pre-invalidation generation must be ignored.
        coord.store_endpoint(
            "/tmp/repo-b",
            "repos/acme/app/actions/runs?per_page=21",
            Some("\"stale-etag\"".to_string()),
            b"{}".to_vec(),
            gen,
        );
        assert!(coord
            .cached_endpoint("/tmp/repo-b", "repos/acme/app/actions/runs?per_page=21")
            .is_none());
    }

    #[test]
    fn never_caches_degraded_context_or_failed_runs_as_healthy() {
        let coord = RemoteSyncCoordinator::new();
        let calls = Arc::new(AtomicUsize::new(0));

        let mut degraded = sample_context("acme", "app");
        degraded.runs_error = Some("rate limited".to_string());
        degraded.warnings.push("runs failed".to_string());

        let first = coord.get_or_load_context("/tmp/repo-c", || {
            calls.fetch_add(1, Ordering::SeqCst);
            degraded.clone()
        });
        assert!(first.runs_error.is_some());

        let second = coord.get_or_load_context("/tmp/repo-c", || {
            calls.fetch_add(1, Ordering::SeqCst);
            sample_context("acme", "app")
        });
        assert!(second.runs_error.is_none());
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "degraded context must not be served from cache"
        );
    }

    #[test]
    fn bounds_cached_repositories_via_lru_eviction() {
        let coord = RemoteSyncCoordinator::with_limits(
            2,
            Duration::from_secs(60),
            Duration::from_secs(60),
            Duration::from_secs(60),
        );
        for repo in ["/tmp/r1", "/tmp/r2", "/tmp/r3"] {
            let gen = coord.repo_generation(repo);
            coord.store_endpoint(repo, "ep", Some("\"e\"".into()), b"{}".to_vec(), gen);
        }
        assert_eq!(coord.cached_repo_count(), 2);
        assert!(coord.cached_endpoint("/tmp/r1", "ep").is_none());
        assert!(coord.cached_endpoint("/tmp/r2", "ep").is_some());
        assert!(coord.cached_endpoint("/tmp/r3", "ep").is_some());
    }

    #[test]
    fn shared_host_rate_limit_backoff_pauses_callers() {
        let coord = RemoteSyncCoordinator::new();
        assert!(coord.rate_limit_remaining("github.com").is_none());
        coord.record_rate_limit(
            "GitHub.com",
            Some(Duration::from_secs(45)),
            "GitHub API rate limit exceeded",
        );
        let state = coord
            .rate_limit_remaining("github.com")
            .expect("backoff must be active");
        assert!(state.remaining <= Duration::from_secs(45));
        assert!(state.reason.contains("rate limit"));
    }
}
