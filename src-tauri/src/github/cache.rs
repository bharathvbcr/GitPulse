//! Thread-safe in-memory read cache and singleflight coalescer for GitHub reads.
//!
//! GUI panels (`GitHubPanel`, `Work`, `CodeStackViewer`) and headless binaries
//! (`wayloded`, `waylode-mcp`) all read GitHub state through [`super::load_github_context`],
//! [`super::view_pull_request`], and [`super::fetch_pull_request_diff`]. Centralizing
//! TTL caching, singleflight coalescing, and mutation invalidation here eliminates
//! duplicate `gh` subprocess fanout across all callers while keeping strict memory
//! bounds on inline PR diffs.

use super::{GitHubContext, GitHubRepoRef, PullRequestDetail, PullRequestDiff};
use crate::ipc_error::CommandError;
use crate::singleflight::{SingleFlight, SingleFlightTimeout};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// Default TTL for full repository [`GitHubContext`] reads.
pub const DEFAULT_CONTEXT_TTL: Duration = Duration::from_secs(30);
/// Default maximum number of cached repository contexts.
pub const DEFAULT_MAX_CONTEXT_ENTRIES: usize = 64;
/// Default short TTL for individual [`PullRequestDetail`] reads.
pub const DEFAULT_PR_DETAIL_TTL: Duration = Duration::from_secs(20);
/// Default maximum number of cached pull request detail entries.
pub const DEFAULT_MAX_PR_DETAIL_ENTRIES: usize = 128;
/// Default TTL for commit-pinned (`head_oid` known) [`PullRequestDiff`] entries.
pub const DEFAULT_PR_DIFF_TTL: Duration = Duration::from_secs(300);
/// Default TTL for unpinned (`head_oid` empty) [`PullRequestDiff`] entries.
pub const DEFAULT_PR_DIFF_UNPINNED_TTL: Duration = Duration::from_secs(20);
/// Default maximum number of cached pull request diffs.
pub const DEFAULT_MAX_DIFF_ENTRIES: usize = 32;
/// Default hard byte ceiling across all cached [`PullRequestDiff`] payloads.
/// Individual diffs can reach [`super::MAX_PR_DIFF_BYTES`] (512 KiB), so 8 MiB
/// caps worst-case diff memory to 16 max-sized diffs.
pub const DEFAULT_MAX_DIFF_BYTES: usize = 8 * 1024 * 1024;
/// Default upper bound a singleflight follower waits for a leader `gh` call.
pub const DEFAULT_SINGLEFLIGHT_WAIT_TIMEOUT: Duration = Duration::from_secs(50);

/// Canonical, ASCII-lowercased repository remote identity used as cache key.
///
/// Multiple linked worktrees or remote URL spellings (`HTTPS://GITHUB.COM/...`
/// vs `git@github.com:...`) normalize to the same key so reads share one entry.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CanonicalRemoteKey {
    pub host: String,
    pub owner: String,
    pub name: String,
}

impl CanonicalRemoteKey {
    /// Normalizes a [`GitHubRepoRef`] to its canonical cache key.
    pub fn from_ref(remote: &GitHubRepoRef) -> Self {
        Self {
            host: remote.host.to_ascii_lowercase(),
            owner: remote.owner.to_ascii_lowercase(),
            name: remote.name.to_ascii_lowercase(),
        }
    }
}

/// Cache key for [`PullRequestDetail`] entries: `(remote, number)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PrDetailKey {
    pub remote: CanonicalRemoteKey,
    pub number: u64,
}

/// Cache key for [`PullRequestDiff`] entries: `(remote, number, head_oid)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PrDiffKey {
    pub remote: CanonicalRemoteKey,
    pub number: u64,
    pub head_oid: String,
}

/// Tunable limits and TTLs for [`GitHubReadCache`].
#[derive(Debug, Clone)]
pub struct GitHubCacheConfig {
    pub context_ttl: Duration,
    pub max_context_entries: usize,
    pub pr_detail_ttl: Duration,
    pub max_pr_detail_entries: usize,
    pub pr_diff_ttl: Duration,
    pub pr_diff_unpinned_ttl: Duration,
    pub max_diff_entries: usize,
    pub max_diff_bytes: usize,
    pub singleflight_wait_timeout: Duration,
}

impl Default for GitHubCacheConfig {
    fn default() -> Self {
        Self {
            context_ttl: DEFAULT_CONTEXT_TTL,
            max_context_entries: DEFAULT_MAX_CONTEXT_ENTRIES,
            pr_detail_ttl: DEFAULT_PR_DETAIL_TTL,
            max_pr_detail_entries: DEFAULT_MAX_PR_DETAIL_ENTRIES,
            pr_diff_ttl: DEFAULT_PR_DIFF_TTL,
            pr_diff_unpinned_ttl: DEFAULT_PR_DIFF_UNPINNED_TTL,
            max_diff_entries: DEFAULT_MAX_DIFF_ENTRIES,
            max_diff_bytes: DEFAULT_MAX_DIFF_BYTES,
            singleflight_wait_timeout: DEFAULT_SINGLEFLIGHT_WAIT_TIMEOUT,
        }
    }
}

#[derive(Debug, Clone)]
struct CacheEntry<T> {
    value: T,
    inserted_at: Instant,
    last_used: u64,
    bytes: usize,
}

#[derive(Debug, Default)]
struct CacheState {
    access_seq: u64,
    global_epoch: u64,
    repo_epochs: HashMap<CanonicalRemoteKey, u64>,
    contexts: HashMap<CanonicalRemoteKey, CacheEntry<GitHubContext>>,
    pr_details: HashMap<PrDetailKey, CacheEntry<PullRequestDetail>>,
    pr_diffs: HashMap<PrDiffKey, CacheEntry<PullRequestDiff>>,
    diff_bytes: usize,
}

impl CacheState {
    fn next_seq(&mut self) -> u64 {
        self.access_seq = self.access_seq.wrapping_add(1);
        self.access_seq
    }

    fn epoch_for(&self, remote: &CanonicalRemoteKey) -> (u64, u64) {
        let repo_epoch = self.repo_epochs.get(remote).copied().unwrap_or(0);
        (self.global_epoch, repo_epoch)
    }

    fn evict_oldest_context(&mut self) {
        if let Some(oldest_key) = self
            .contexts
            .iter()
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(k, _)| k.clone())
        {
            self.contexts.remove(&oldest_key);
        }
    }

    fn evict_oldest_pr_detail(&mut self) {
        if let Some(oldest_key) = self
            .pr_details
            .iter()
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(k, _)| k.clone())
        {
            self.pr_details.remove(&oldest_key);
        }
    }

    fn evict_oldest_pr_diff(&mut self) -> bool {
        let Some(oldest_key) = self
            .pr_diffs
            .iter()
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(k, _)| k.clone())
        else {
            return false;
        };
        if let Some(removed) = self.pr_diffs.remove(&oldest_key) {
            self.diff_bytes = self.diff_bytes.saturating_sub(removed.bytes);
        }
        true
    }
}

/// Process-wide in-memory cache and singleflight coordinator for GitHub reads.
pub struct GitHubReadCache {
    config: GitHubCacheConfig,
    state: Mutex<CacheState>,
    context_flight: SingleFlight<CanonicalRemoteKey, GitHubContext>,
    pr_detail_flight: SingleFlight<PrDetailKey, Result<PullRequestDetail, CommandError>>,
    pr_diff_flight: SingleFlight<PrDiffKey, Result<PullRequestDiff, CommandError>>,
}

impl Default for GitHubReadCache {
    fn default() -> Self {
        Self::new(GitHubCacheConfig::default())
    }
}

impl GitHubReadCache {
    /// Creates an isolated cache instance with explicit TTL and capacity limits.
    pub fn new(config: GitHubCacheConfig) -> Self {
        Self {
            config,
            state: Mutex::new(CacheState::default()),
            context_flight: SingleFlight::default(),
            pr_detail_flight: SingleFlight::default(),
            pr_diff_flight: SingleFlight::default(),
        }
    }

    /// Process-wide cache shared by GUI commands, `wayloded`, and `waylode-mcp`.
    pub fn shared() -> &'static Self {
        static SHARED: OnceLock<GitHubReadCache> = OnceLock::new();
        SHARED.get_or_init(Self::default)
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, CacheState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn get_fresh_context(&self, key: &CanonicalRemoteKey) -> Option<GitHubContext> {
        let mut state = self.lock_state();
        let fresh = state
            .contexts
            .get(key)
            .is_some_and(|entry| entry.inserted_at.elapsed() < self.config.context_ttl);
        if !fresh {
            state.contexts.remove(key);
            return None;
        }
        let seq = state.next_seq();
        let entry = state.contexts.get_mut(key)?;
        entry.last_used = seq;
        Some(entry.value.clone())
    }

    /// Returns a cached [`GitHubContext`] or coalesces concurrent misses for the
    /// same canonical remote into a single `load` execution.
    ///
    /// Degraded contexts (`ctx.is_degraded()`) are never stored so partial
    /// errors can recover on the next read.
    pub fn get_or_load_context(
        &self,
        remote: &GitHubRepoRef,
        load: impl FnOnce() -> GitHubContext,
    ) -> GitHubContext {
        let key = CanonicalRemoteKey::from_ref(remote);
        if let Some(hit) = self.get_fresh_context(&key) {
            return hit;
        }

        let result = self.context_flight.run_within(
            key.clone(),
            self.config.singleflight_wait_timeout,
            || {
                if let Some(hit) = self.get_fresh_context(&key) {
                    return hit;
                }
                let epoch = self.lock_state().epoch_for(&key);
                let ctx = load();
                if !ctx.is_degraded() && self.config.max_context_entries > 0 {
                    let mut state = self.lock_state();
                    if state.epoch_for(&key) == epoch {
                        if !state.contexts.contains_key(&key) {
                            while state.contexts.len() >= self.config.max_context_entries {
                                state.evict_oldest_context();
                            }
                        }
                        let seq = state.next_seq();
                        state.contexts.insert(
                            key.clone(),
                            CacheEntry {
                                value: ctx.clone(),
                                inserted_at: Instant::now(),
                                last_used: seq,
                                bytes: 0,
                            },
                        );
                    }
                }
                ctx
            },
        );

        match result {
            Ok(ctx) => ctx,
            Err(SingleFlightTimeout) => GitHubContext {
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
                error: Some("Timed out waiting for an in-flight GitHub context read".into()),
                warnings: Vec::new(),
            },
        }
    }

    fn get_fresh_pr_detail(&self, key: &PrDetailKey) -> Option<PullRequestDetail> {
        let mut state = self.lock_state();
        let fresh = state
            .pr_details
            .get(key)
            .is_some_and(|entry| entry.inserted_at.elapsed() < self.config.pr_detail_ttl);
        if !fresh {
            state.pr_details.remove(key);
            return None;
        }
        let seq = state.next_seq();
        let entry = state.pr_details.get_mut(key)?;
        entry.last_used = seq;
        Some(entry.value.clone())
    }

    /// Returns the cached `head_oid` for `(remote, number)` if a fresh
    /// [`PullRequestDetail`] entry is present.
    pub fn cached_pr_head_oid(&self, remote: &GitHubRepoRef, number: u64) -> Option<String> {
        let key = PrDetailKey {
            remote: CanonicalRemoteKey::from_ref(remote),
            number,
        };
        let state = self.lock_state();
        let entry = state.pr_details.get(&key)?;
        if entry.inserted_at.elapsed() >= self.config.pr_detail_ttl
            || entry.value.head_oid.is_empty()
        {
            return None;
        }
        Some(entry.value.head_oid.clone())
    }

    /// Returns a cached [`PullRequestDetail`] or coalesces concurrent misses for
    /// `(remote, number)` into a single `load` execution. Failed calls are never
    /// cached.
    pub fn get_or_load_pr_detail(
        &self,
        remote: &GitHubRepoRef,
        number: u64,
        load: impl FnOnce() -> Result<PullRequestDetail, CommandError>,
    ) -> Result<PullRequestDetail, CommandError> {
        let key = PrDetailKey {
            remote: CanonicalRemoteKey::from_ref(remote),
            number,
        };
        if let Some(hit) = self.get_fresh_pr_detail(&key) {
            return Ok(hit);
        }

        let result = self.pr_detail_flight.run_within(
            key.clone(),
            self.config.singleflight_wait_timeout,
            || {
                if let Some(hit) = self.get_fresh_pr_detail(&key) {
                    return Ok(hit);
                }
                let epoch = self.lock_state().epoch_for(&key.remote);
                let outcome = load();
                if let Ok(ref detail) = outcome {
                    if self.config.max_pr_detail_entries > 0 {
                        let mut state = self.lock_state();
                        if state.epoch_for(&key.remote) == epoch {
                            if !state.pr_details.contains_key(&key) {
                                while state.pr_details.len() >= self.config.max_pr_detail_entries {
                                    state.evict_oldest_pr_detail();
                                }
                            }
                            let seq = state.next_seq();
                            state.pr_details.insert(
                                key.clone(),
                                CacheEntry {
                                    value: detail.clone(),
                                    inserted_at: Instant::now(),
                                    last_used: seq,
                                    bytes: 0,
                                },
                            );
                        }
                    }
                }
                outcome
            },
        );

        match result {
            Ok(outcome) => outcome,
            Err(SingleFlightTimeout) => Err(CommandError::plain(
                "Timed out waiting for an in-flight pull request read",
            )),
        }
    }

    fn diff_ttl_for(&self, head_oid: &str) -> Duration {
        if head_oid.is_empty() {
            self.config.pr_diff_unpinned_ttl
        } else {
            self.config.pr_diff_ttl
        }
    }

    fn get_fresh_pr_diff(&self, key: &PrDiffKey) -> Option<PullRequestDiff> {
        let ttl = self.diff_ttl_for(&key.head_oid);
        let mut state = self.lock_state();
        let fresh = state
            .pr_diffs
            .get(key)
            .is_some_and(|entry| entry.inserted_at.elapsed() < ttl);
        if !fresh {
            if let Some(expired) = state.pr_diffs.remove(key) {
                state.diff_bytes = state.diff_bytes.saturating_sub(expired.bytes);
            }
            return None;
        }
        let seq = state.next_seq();
        let entry = state.pr_diffs.get_mut(key)?;
        entry.last_used = seq;
        Some(entry.value.clone())
    }

    /// Returns a cached [`PullRequestDiff`] keyed by `(remote, number, head_oid)`
    /// or coalesces concurrent misses into a single `load` execution.
    ///
    /// Enforces both entry-count and hard byte-budget LRU caps; any diff whose
    /// byte size alone exceeds `max_diff_bytes` is returned without being cached.
    pub fn get_or_load_pr_diff(
        &self,
        remote: &GitHubRepoRef,
        number: u64,
        head_oid: &str,
        load: impl FnOnce() -> Result<PullRequestDiff, CommandError>,
    ) -> Result<PullRequestDiff, CommandError> {
        let key = PrDiffKey {
            remote: CanonicalRemoteKey::from_ref(remote),
            number,
            head_oid: head_oid.to_string(),
        };
        if let Some(hit) = self.get_fresh_pr_diff(&key) {
            return Ok(hit);
        }

        let result = self.pr_diff_flight.run_within(
            key.clone(),
            self.config.singleflight_wait_timeout,
            || {
                if let Some(hit) = self.get_fresh_pr_diff(&key) {
                    return Ok(hit);
                }
                let epoch = self.lock_state().epoch_for(&key.remote);
                let outcome = load();
                if let Ok(ref diff) = outcome {
                    let entry_bytes = diff.patch.len();
                    if self.config.max_diff_entries > 0 && entry_bytes <= self.config.max_diff_bytes
                    {
                        let mut state = self.lock_state();
                        if state.epoch_for(&key.remote) == epoch {
                            if let Some(prev) = state.pr_diffs.remove(&key) {
                                state.diff_bytes = state.diff_bytes.saturating_sub(prev.bytes);
                            }
                            while state.pr_diffs.len() >= self.config.max_diff_entries
                                || state.diff_bytes.saturating_add(entry_bytes)
                                    > self.config.max_diff_bytes
                            {
                                if !state.evict_oldest_pr_diff() {
                                    break;
                                }
                            }
                            let seq = state.next_seq();
                            state.diff_bytes = state.diff_bytes.saturating_add(entry_bytes);
                            state.pr_diffs.insert(
                                key.clone(),
                                CacheEntry {
                                    value: diff.clone(),
                                    inserted_at: Instant::now(),
                                    last_used: seq,
                                    bytes: entry_bytes,
                                },
                            );
                        }
                    }
                }
                outcome
            },
        );

        match result {
            Ok(outcome) => outcome,
            Err(SingleFlightTimeout) => Err(CommandError::plain(
                "Timed out waiting for an in-flight pull request diff read",
            )),
        }
    }

    /// Evicts all cached context, PR detail, and PR diff entries for `remote`,
    /// leaving other repositories untouched.
    pub fn invalidate_remote(&self, remote: &GitHubRepoRef) {
        let target = CanonicalRemoteKey::from_ref(remote);
        let mut state = self.lock_state();
        let repo_epoch = state.repo_epochs.entry(target.clone()).or_insert(0);
        *repo_epoch = repo_epoch.wrapping_add(1);
        state.contexts.remove(&target);
        state.pr_details.retain(|k, _| k.remote != target);
        let mut removed_bytes = 0usize;
        state.pr_diffs.retain(|k, entry| {
            if k.remote == target {
                removed_bytes = removed_bytes.saturating_add(entry.bytes);
                false
            } else {
                true
            }
        });
        state.diff_bytes = state.diff_bytes.saturating_sub(removed_bytes);
    }

    /// Evicts all cached GitHub entries across every repository.
    pub fn invalidate_all(&self) {
        let mut state = self.lock_state();
        state.global_epoch = state.global_epoch.wrapping_add(1);
        state.repo_epochs.clear();
        state.contexts.clear();
        state.pr_details.clear();
        state.pr_diffs.clear();
        state.diff_bytes = 0;
    }

    #[cfg(test)]
    pub(crate) fn context_len(&self) -> usize {
        self.lock_state().contexts.len()
    }

    #[cfg(test)]
    pub(crate) fn pr_detail_len(&self) -> usize {
        self.lock_state().pr_details.len()
    }

    #[cfg(test)]
    pub(crate) fn pr_diff_len(&self) -> usize {
        self.lock_state().pr_diffs.len()
    }

    #[cfg(test)]
    pub(crate) fn diff_bytes(&self) -> usize {
        self.lock_state().diff_bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn repo(owner: &str, name: &str) -> GitHubRepoRef {
        GitHubRepoRef {
            host: "github.com".into(),
            owner: owner.into(),
            name: name.into(),
        }
    }

    fn clean_context(remote: &GitHubRepoRef) -> GitHubContext {
        GitHubContext {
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
        }
    }

    fn sample_detail(number: u64, head_oid: &str) -> PullRequestDetail {
        PullRequestDetail {
            number,
            title: format!("PR #{number}"),
            state: "OPEN".into(),
            url: format!("https://github.com/o/r/pull/{number}"),
            is_draft: false,
            author: "alice".into(),
            head_ref: "feat".into(),
            base_ref: "main".into(),
            head_oid: head_oid.into(),
            body: String::new(),
            body_truncated: false,
            additions: 10,
            deletions: 2,
            changed_files: 1,
            mergeable: "MERGEABLE".into(),
            merge_state: "CLEAN".into(),
            review_decision: String::new(),
            ci_status: "success".into(),
        }
    }

    fn sample_diff(number: u64, size: usize) -> PullRequestDiff {
        PullRequestDiff {
            number,
            patch: "a".repeat(size),
            truncated: false,
            total_bytes: size,
        }
    }

    #[test]
    fn concurrent_context_and_pr_view_coalesce_to_single_load() {
        let cache = Arc::new(GitHubReadCache::default());
        let remote = repo("Org", "Repo");
        let ctx_loads = Arc::new(AtomicUsize::new(0));
        let detail_loads = Arc::new(AtomicUsize::new(0));

        // 6 concurrent context callers -> 1 load.
        let ctx_handles: Vec<_> = (0..6)
            .map(|_| {
                let cache = Arc::clone(&cache);
                let remote = remote.clone();
                let loads = Arc::clone(&ctx_loads);
                std::thread::spawn(move || {
                    cache.get_or_load_context(&remote, || {
                        std::thread::sleep(Duration::from_millis(80));
                        loads.fetch_add(1, Ordering::SeqCst);
                        clean_context(&remote)
                    })
                })
            })
            .collect();
        for h in ctx_handles {
            assert!(h.join().unwrap().available);
        }
        assert_eq!(ctx_loads.load(Ordering::SeqCst), 1);

        // Subsequent hit with different URL casing serves from cache without loading.
        let upper = GitHubRepoRef {
            host: "GITHUB.COM".into(),
            owner: "ORG".into(),
            name: "REPO".into(),
        };
        let _ = cache.get_or_load_context(&upper, || {
            ctx_loads.fetch_add(1, Ordering::SeqCst);
            clean_context(&upper)
        });
        assert_eq!(ctx_loads.load(Ordering::SeqCst), 1);

        // 6 concurrent PR detail callers -> 1 load.
        let detail_handles: Vec<_> = (0..6)
            .map(|_| {
                let cache = Arc::clone(&cache);
                let remote = remote.clone();
                let loads = Arc::clone(&detail_loads);
                std::thread::spawn(move || {
                    cache
                        .get_or_load_pr_detail(&remote, 42, || {
                            std::thread::sleep(Duration::from_millis(80));
                            loads.fetch_add(1, Ordering::SeqCst);
                            Ok(sample_detail(42, "a".repeat(40).as_str()))
                        })
                        .unwrap()
                })
            })
            .collect();
        for h in detail_handles {
            assert_eq!(h.join().unwrap().number, 42);
        }
        assert_eq!(detail_loads.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn degraded_context_and_failed_pr_reads_are_never_cached() {
        let cache = GitHubReadCache::default();
        let remote = repo("o", "r");
        let loads = AtomicUsize::new(0);

        // Partial section error is degraded -> not cached.
        let partial = cache.get_or_load_context(&remote, || {
            loads.fetch_add(1, Ordering::SeqCst);
            let mut ctx = clean_context(&remote);
            ctx.runs_error = Some("HTTP 502".into());
            ctx
        });
        assert!(partial.is_degraded());
        assert_eq!(cache.context_len(), 0);

        // Next call recovers and caches cleanly.
        let recovered = cache.get_or_load_context(&remote, || {
            loads.fetch_add(1, Ordering::SeqCst);
            clean_context(&remote)
        });
        assert!(!recovered.is_degraded());
        assert_eq!(loads.load(Ordering::SeqCst), 2);
        assert_eq!(cache.context_len(), 1);

        // Failed PR view is not cached.
        let pr_loads = AtomicUsize::new(0);
        let err = cache.get_or_load_pr_detail(&remote, 9, || {
            pr_loads.fetch_add(1, Ordering::SeqCst);
            Err(CommandError::plain("temporary outage"))
        });
        assert!(err.is_err());
        assert_eq!(cache.pr_detail_len(), 0);

        let ok = cache.get_or_load_pr_detail(&remote, 9, || {
            pr_loads.fetch_add(1, Ordering::SeqCst);
            Ok(sample_detail(9, "b".repeat(40).as_str()))
        });
        assert!(ok.is_ok());
        assert_eq!(pr_loads.load(Ordering::SeqCst), 2);
        assert_eq!(cache.pr_detail_len(), 1);
    }

    #[test]
    fn pr_diff_enforces_lru_byte_budget_and_entry_cap() {
        let cache = GitHubReadCache::new(GitHubCacheConfig {
            max_diff_entries: 3,
            max_diff_bytes: 100,
            ..Default::default()
        });
        let remote = repo("o", "r");

        // Insert two 40-byte diffs (total 80 <= 100).
        cache
            .get_or_load_pr_diff(&remote, 1, "sha1", || Ok(sample_diff(1, 40)))
            .unwrap();
        cache
            .get_or_load_pr_diff(&remote, 2, "sha2", || Ok(sample_diff(2, 40)))
            .unwrap();
        assert_eq!(cache.pr_diff_len(), 2);
        assert_eq!(cache.diff_bytes(), 80);

        // Touch PR #1 so PR #2 becomes LRU.
        let mut called = false;
        cache
            .get_or_load_pr_diff(&remote, 1, "sha1", || {
                called = true;
                Ok(sample_diff(1, 40))
            })
            .unwrap();
        assert!(!called, "PR #1 should be a cache hit");

        // Insert a 50-byte diff for PR #3: must evict LRU (PR #2), keeping PR #1 + PR #3 = 90 bytes.
        cache
            .get_or_load_pr_diff(&remote, 3, "sha3", || Ok(sample_diff(3, 50)))
            .unwrap();
        assert_eq!(cache.pr_diff_len(), 2);
        assert_eq!(cache.diff_bytes(), 90);

        // PR #1 is still cached; PR #2 was evicted.
        let mut hit1 = true;
        cache
            .get_or_load_pr_diff(&remote, 1, "sha1", || {
                hit1 = false;
                Ok(sample_diff(1, 40))
            })
            .unwrap();
        assert!(hit1);

        let mut hit2 = true;
        cache
            .get_or_load_pr_diff(&remote, 2, "sha2", || {
                hit2 = false;
                Ok(sample_diff(2, 40))
            })
            .unwrap();
        assert!(!hit2);

        // A single diff larger than max_diff_bytes is returned without storing or exceeding ceiling.
        let huge = cache
            .get_or_load_pr_diff(&remote, 4, "sha4", || Ok(sample_diff(4, 150)))
            .unwrap();
        assert_eq!(huge.patch.len(), 150);
        assert!(cache.diff_bytes() <= 100);
    }

    #[test]
    fn invalidate_remote_evicts_only_target_repo_and_guards_in_flight_writes() {
        let cache = Arc::new(GitHubReadCache::default());
        let repo_a = repo("o", "a");
        let repo_b = repo("o", "b");

        cache.get_or_load_context(&repo_a, || clean_context(&repo_a));
        cache.get_or_load_context(&repo_b, || clean_context(&repo_b));
        cache
            .get_or_load_pr_detail(&repo_a, 1, || Ok(sample_detail(1, "1".repeat(40).as_str())))
            .unwrap();
        cache
            .get_or_load_pr_detail(&repo_b, 1, || Ok(sample_detail(1, "2".repeat(40).as_str())))
            .unwrap();
        cache
            .get_or_load_pr_diff(&repo_a, 1, "sha_a", || Ok(sample_diff(1, 32)))
            .unwrap();
        cache
            .get_or_load_pr_diff(&repo_b, 1, "sha_b", || Ok(sample_diff(1, 48)))
            .unwrap();

        cache.invalidate_remote(&repo_a);

        // repo_a evicted, repo_b intact.
        assert_eq!(cache.context_len(), 1);
        assert_eq!(cache.pr_detail_len(), 1);
        assert_eq!(cache.pr_diff_len(), 1);
        assert_eq!(cache.diff_bytes(), 48);

        let mut b_reloaded = false;
        cache.get_or_load_context(&repo_b, || {
            b_reloaded = true;
            clean_context(&repo_b)
        });
        assert!(!b_reloaded, "repo_b should remain cached");

        // In-flight load racing with invalidate_remote must not store stale entry.
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let cache_bg = Arc::clone(&cache);
        let repo_a_bg = repo_a.clone();
        let handle = std::thread::spawn(move || {
            cache_bg.get_or_load_context(&repo_a_bg, || {
                started_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                clean_context(&repo_a_bg)
            })
        });
        started_rx.recv().unwrap();
        cache.invalidate_remote(&repo_a);
        release_tx.send(()).unwrap();
        let _ = handle.join().unwrap();
        assert_eq!(
            cache.context_len(),
            1,
            "stale in-flight result must not repopulate repo_a"
        );
    }

    #[test]
    fn singleflight_follower_respects_timeout_without_deadlocking() {
        let cache = Arc::new(GitHubReadCache::new(GitHubCacheConfig {
            singleflight_wait_timeout: Duration::from_millis(60),
            ..Default::default()
        }));
        let remote = repo("o", "slow");
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();

        let leader = {
            let cache = Arc::clone(&cache);
            let remote = remote.clone();
            std::thread::spawn(move || {
                cache.get_or_load_pr_detail(&remote, 7, || {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Ok(sample_detail(7, "c".repeat(40).as_str()))
                })
            })
        };
        started_rx.recv().unwrap();

        let err = cache
            .get_or_load_pr_detail(&remote, 7, || Ok(sample_detail(7, "d".repeat(40).as_str())))
            .expect_err("follower should time out while leader is stalled");
        assert!(err.contains("Timed out"), "unexpected error: {err:?}");

        release_tx.send(()).unwrap();
        assert!(leader.join().unwrap().is_ok());
    }
}
