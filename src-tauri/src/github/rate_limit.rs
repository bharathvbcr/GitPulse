//! Shared GitHub API rate-limit coordinator and refresh coalescer.
//!
//! Multiple pollers in Waylode (the Remote panel's `cmd_github_runs`,
//! `cmd_github_context`, and the background `workbench::ci_watch` thread) hit
//! the same GitHub API budget. Tracking `X-RateLimit-Remaining`,
//! `X-RateLimit-Reset`, and GraphQL `rateLimit.cost` in one shared coordinator
//! lets every poller widen its cadence before hitting HTTP 403 and coalesce
//! duplicate in-flight refreshes for the same repository.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Default remaining-quota threshold below which pollers start widening their
/// intervals. Chosen as 10% of GitHub's standard 5,000/hr authenticated quota.
pub const DEFAULT_RATE_LIMIT_SAFETY_THRESHOLD: u32 = 500;

/// Default maximum sweep delay when the background CI watcher backs off under
/// low GitHub quota.
pub const DEFAULT_MAX_WATCHER_BACKOFF: Duration = Duration::from_secs(300);

/// Deduplication window for coalescing duplicate refresh requests for the same
/// `(repo_key, resource)` key.
pub const DEFAULT_COALESCE_WINDOW: Duration = Duration::from_secs(2);

/// Wire summary of the repository host's GitHub API quota, carried on
/// `GitHubRunsReport` and `GitHubContext` so `pollSchedule.ts` can widen its
/// poll interval and surface a clear status reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubRateLimitStatus {
    /// Remaining REST requests reported by `X-RateLimit-Remaining`.
    pub rest_remaining: Option<u32>,
    /// Total REST quota reported by `X-RateLimit-Limit`.
    pub rest_limit: Option<u32>,
    /// Epoch seconds when REST quota resets (`X-RateLimit-Reset`).
    pub rest_reset_epoch_secs: Option<u64>,
    /// Remaining GraphQL points reported by `rateLimit.remaining`.
    pub graphql_remaining: Option<u32>,
    /// Total GraphQL points reported by `rateLimit.limit`.
    pub graphql_limit: Option<u32>,
    /// Epoch seconds when GraphQL quota resets (`rateLimit.resetAt`).
    pub graphql_reset_epoch_secs: Option<u64>,
    /// Cost of the most recent GraphQL query (`rateLimit.cost`).
    pub last_graphql_cost: Option<u32>,
    /// Safety threshold currently enforced by the coordinator.
    pub safety_threshold: u32,
    /// True when either REST or GraphQL remaining quota is below `safety_threshold`.
    pub throttled: bool,
    /// Clear human-readable status reason when `throttled` is true; empty otherwise.
    pub reason: String,
}

#[derive(Debug, Clone, Default)]
struct HostQuota {
    rest_remaining: Option<u32>,
    rest_limit: Option<u32>,
    rest_reset_epoch_secs: Option<u64>,
    graphql_remaining: Option<u32>,
    graphql_limit: Option<u32>,
    graphql_reset_epoch_secs: Option<u64>,
    last_graphql_cost: Option<u32>,
}

/// Shared coordinator tracking per-host GitHub REST and GraphQL rate limits.
pub struct RateLimitCoordinator {
    hosts: Mutex<HashMap<String, HostQuota>>,
    safety_threshold: Mutex<u32>,
}

impl Default for RateLimitCoordinator {
    fn default() -> Self {
        Self::with_safety_threshold(DEFAULT_RATE_LIMIT_SAFETY_THRESHOLD)
    }
}

impl RateLimitCoordinator {
    /// Creates a coordinator with a configurable remaining-quota safety threshold.
    pub fn with_safety_threshold(threshold: u32) -> Self {
        Self {
            hosts: Mutex::new(HashMap::new()),
            safety_threshold: Mutex::new(threshold.max(1)),
        }
    }

    /// Updates the safety threshold at runtime (minimum 1).
    pub fn set_safety_threshold(&self, threshold: u32) {
        let mut guard = self
            .safety_threshold
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *guard = threshold.max(1);
    }

    /// Returns the currently configured safety threshold.
    pub fn safety_threshold(&self) -> u32 {
        *self
            .safety_threshold
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Records REST rate-limit headers from a GitHub API response.
    pub fn record_rest_headers(
        &self,
        host: &str,
        remaining: Option<u32>,
        limit: Option<u32>,
        reset_epoch_secs: Option<u64>,
    ) {
        if remaining.is_none() && limit.is_none() && reset_epoch_secs.is_none() {
            return;
        }
        let key = normalize_host(host);
        let mut hosts = self.hosts.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = hosts.entry(key).or_default();
        if let Some(v) = remaining {
            entry.rest_remaining = Some(v);
        }
        if let Some(v) = limit {
            entry.rest_limit = Some(v);
        }
        if let Some(v) = reset_epoch_secs {
            entry.rest_reset_epoch_secs = Some(v);
        }
    }

    /// Records GraphQL `rateLimit { cost remaining limit resetAt }` metadata.
    pub fn record_graphql_rate_limit(
        &self,
        host: &str,
        cost: Option<u32>,
        remaining: Option<u32>,
        limit: Option<u32>,
        reset_epoch_secs: Option<u64>,
    ) {
        if cost.is_none() && remaining.is_none() && limit.is_none() && reset_epoch_secs.is_none() {
            return;
        }
        let key = normalize_host(host);
        let mut hosts = self.hosts.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = hosts.entry(key).or_default();
        if let Some(v) = cost {
            entry.last_graphql_cost = Some(v);
        }
        if let Some(v) = remaining {
            entry.graphql_remaining = Some(v);
        }
        if let Some(v) = limit {
            entry.graphql_limit = Some(v);
        }
        if let Some(v) = reset_epoch_secs {
            entry.graphql_reset_epoch_secs = Some(v);
        }
    }

    /// Returns a snapshot of the tracked quota state for `host`, or `None` if
    /// no GitHub API response has reported rate-limit metadata for `host` yet.
    pub fn status(&self, host: &str) -> Option<GitHubRateLimitStatus> {
        let key = normalize_host(host);
        let hosts = self.hosts.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = hosts.get(&key)?;
        let threshold = self.safety_threshold();
        let (throttled, reason) = evaluate_throttle(entry, threshold);
        Some(GitHubRateLimitStatus {
            rest_remaining: entry.rest_remaining,
            rest_limit: entry.rest_limit,
            rest_reset_epoch_secs: entry.rest_reset_epoch_secs,
            graphql_remaining: entry.graphql_remaining,
            graphql_limit: entry.graphql_limit,
            graphql_reset_epoch_secs: entry.graphql_reset_epoch_secs,
            last_graphql_cost: entry.last_graphql_cost,
            safety_threshold: threshold,
            throttled,
            reason,
        })
    }

    /// Computes the recommended poll interval for `host` given `base` and
    /// `max_interval`, scaling smoothly upward when remaining quota drops below
    /// the safety threshold.
    pub fn recommended_interval(
        &self,
        host: &str,
        base: Duration,
        max_interval: Duration,
        now_epoch_secs: u64,
    ) -> (Duration, Option<String>) {
        let max_interval = max_interval.max(base);
        let key = normalize_host(host);
        let hosts = self.hosts.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = hosts.get(&key) else {
            return (base, None);
        };
        let threshold = self.safety_threshold();
        compute_backoff(entry, threshold, base, max_interval, now_epoch_secs)
    }

    /// Computes the worst-case recommended interval across all tracked hosts
    /// (used by the multi-repo background `ci_watch` loop).
    pub fn recommended_global_interval(
        &self,
        base: Duration,
        max_interval: Duration,
        now_epoch_secs: u64,
    ) -> (Duration, Option<String>) {
        let max_interval = max_interval.max(base);
        let hosts = self.hosts.lock().unwrap_or_else(PoisonError::into_inner);
        let threshold = self.safety_threshold();
        let mut worst_delay = base;
        let mut worst_reason: Option<String> = None;
        for entry in hosts.values() {
            let (delay, reason) =
                compute_backoff(entry, threshold, base, max_interval, now_epoch_secs);
            if delay > worst_delay {
                worst_delay = delay;
                worst_reason = reason;
            }
        }
        (worst_delay, worst_reason)
    }
}

fn normalize_host(host: &str) -> String {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        "github.com".to_string()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

fn evaluate_throttle(entry: &HostQuota, threshold: u32) -> (bool, String) {
    let rest_low = entry
        .rest_remaining
        .filter(|&rem| rem < threshold)
        .map(|rem| ("REST", rem, entry.rest_limit));
    let gql_low = entry
        .graphql_remaining
        .filter(|&rem| rem < threshold)
        .map(|rem| ("GraphQL", rem, entry.graphql_limit));

    let worst = match (rest_low, gql_low) {
        (Some(a), Some(b)) => {
            if a.1 <= b.1 {
                Some(a)
            } else {
                Some(b)
            }
        }
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };

    match worst {
        None => (false, String::new()),
        Some((kind, 0, Some(limit))) => (
            true,
            format!("GitHub {kind} API quota exhausted (0/{limit} remaining) — slowing polls"),
        ),
        Some((kind, 0, None)) => (
            true,
            format!("GitHub {kind} API quota exhausted — slowing polls"),
        ),
        Some((kind, rem, Some(limit))) => (
            true,
            format!(
                "GitHub {kind} API quota low ({rem}/{limit} remaining) — widening poll interval"
            ),
        ),
        Some((kind, rem, None)) => (
            true,
            format!("GitHub {kind} API quota low ({rem} remaining) — widening poll interval"),
        ),
    }
}

fn compute_backoff(
    entry: &HostQuota,
    threshold: u32,
    base: Duration,
    max_interval: Duration,
    now_epoch_secs: u64,
) -> (Duration, Option<String>) {
    let (throttled, reason) = evaluate_throttle(entry, threshold);
    if !throttled {
        return (base, None);
    }

    // Pick the tighter remaining bucket and its reset timestamp.
    let (remaining, reset_at) = match (entry.rest_remaining, entry.graphql_remaining) {
        (Some(r), Some(g)) if g < r => (g, entry.graphql_reset_epoch_secs),
        (Some(r), _) => (r, entry.rest_reset_epoch_secs),
        (None, Some(g)) => (g, entry.graphql_reset_epoch_secs),
        (None, None) => return (base, None),
    };

    if remaining == 0 {
        if let Some(reset) = reset_at {
            let wait_secs = reset.saturating_sub(now_epoch_secs);
            if wait_secs > 0 {
                let wait = Duration::from_secs(wait_secs).min(max_interval).max(base);
                return (wait, Some(reason));
            }
        }
        return (max_interval, Some(reason));
    }

    // Smoothly scale delay between `base` and `max_interval` as `remaining`
    // drops from `threshold` down to 0:
    //   pressure = (threshold - remaining) / threshold  in (0, 1]
    //   delay    = base + (max_interval - base) * pressure
    let threshold_f = f64::from(threshold.max(1));
    let pressure = ((threshold_f - f64::from(remaining)) / threshold_f).clamp(0.0, 1.0);
    let base_ms = base.as_millis() as f64;
    let max_ms = max_interval.as_millis() as f64;
    let scaled_ms = (base_ms + (max_ms - base_ms) * pressure).round() as u64;
    let delay = Duration::from_millis(scaled_ms).clamp(base, max_interval);
    (delay, Some(reason))
}

/// Process-wide shared rate-limit coordinator.
pub fn coordinator() -> &'static RateLimitCoordinator {
    static COORDINATOR: OnceLock<RateLimitCoordinator> = OnceLock::new();
    COORDINATOR.get_or_init(RateLimitCoordinator::default)
}

/// Recommended sweep delay for the background `workbench::ci_watch` thread.
pub fn recommended_sweep_delay(base: Duration) -> Duration {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (delay, reason) =
        coordinator().recommended_global_interval(base, DEFAULT_MAX_WATCHER_BACKOFF, now);
    if let Some(reason) = reason {
        log::info!(
            target: "github",
            "ci_watch widening sweep interval to {}s: {reason}",
            delay.as_secs()
        );
    }
    delay
}

/// Parses an RFC 3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`) into Unix epoch
/// seconds. Used for GraphQL `rateLimit.resetAt` without adding a chrono crate.
pub fn parse_rfc3339_utc_epoch_secs(ts: &str) -> Option<u64> {
    let s = ts.trim();
    let s = s.strip_suffix('Z').or_else(|| s.strip_suffix('z'))?;
    let (date_part, time_part) = s.split_once('T').or_else(|| s.split_once('t'))?;
    let mut date_it = date_part.split('-');
    let year: i64 = date_it.next()?.parse().ok()?;
    let month: u32 = date_it.next()?.parse().ok()?;
    let day: u32 = date_it.next()?.parse().ok()?;
    if date_it.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let time_no_frac = time_part.split('.').next()?;
    let mut time_it = time_no_frac.split(':');
    let hour: u64 = time_it.next()?.parse().ok()?;
    let minute: u64 = time_it.next()?.parse().ok()?;
    let second: u64 = time_it.next()?.parse().ok()?;
    if time_it.next().is_some() || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let days = days_from_civil(year, month, day)?;
    if days < 0 {
        return None;
    }
    Some((days as u64) * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// Howard Hinnant's civil-from-days inverse (days since 1970-01-01).
fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + (doe as i64) - 719_468)
}

/// Coalesces duplicate concurrent or just-completed refreshes for the same key.
///
/// When two pollers (for example, the Remote panel and `workbench::ci_watch`)
/// ask for the same repository's workflow runs at the same time, the second
/// caller waits on the first caller's in-flight request instead of issuing a
/// duplicate GitHub API call.
pub struct RefreshCoalescer<T: Clone> {
    window: Duration,
    state: Mutex<HashMap<String, CoalesceEntry<T>>>,
}

enum CoalesceEntry<T: Clone> {
    InFlight(Arc<(Mutex<Option<T>>, Condvar)>),
    Cached { value: T, at: Instant },
}

impl<T: Clone> RefreshCoalescer<T> {
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            state: Mutex::new(HashMap::new()),
        }
    }

    /// Executes `fetch` once for `key`, coalescing concurrent callers and
    /// serving any result completed within `self.window`.
    pub fn run<F>(&self, key: &str, fetch: F) -> T
    where
        F: FnOnce() -> T,
    {
        let now = Instant::now();
        let waiter: Option<Arc<(Mutex<Option<T>>, Condvar)>> = {
            let mut map = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            match map.get(key) {
                Some(CoalesceEntry::Cached { value, at })
                    if now.saturating_duration_since(*at) < self.window =>
                {
                    return value.clone();
                }
                Some(CoalesceEntry::InFlight(slot)) => Some(Arc::clone(slot)),
                _ => {
                    let slot = Arc::new((Mutex::new(None), Condvar::new()));
                    map.insert(key.to_string(), CoalesceEntry::InFlight(slot));
                    None
                }
            }
        };

        if let Some(slot) = waiter {
            let (lock, cvar) = &*slot;
            let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
            while guard.is_none() {
                guard = cvar.wait(guard).unwrap_or_else(PoisonError::into_inner);
            }
            return guard.clone().expect("coalesced slot populated");
        }

        // Leader executes `fetch` outside the map lock.
        let result = fetch();
        let finished_at = Instant::now();
        let slot_to_notify = {
            let mut map = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let prev = map.insert(
                key.to_string(),
                CoalesceEntry::Cached {
                    value: result.clone(),
                    at: finished_at,
                },
            );
            // Keep the map bounded so long-running sessions never leak memory.
            if map.len() > 256 {
                map.retain(|_, entry| match entry {
                    CoalesceEntry::InFlight(_) => true,
                    CoalesceEntry::Cached { at, .. } => {
                        finished_at.saturating_duration_since(*at) < self.window
                    }
                });
            }
            match prev {
                Some(CoalesceEntry::InFlight(slot)) => Some(slot),
                _ => None,
            }
        };

        if let Some(slot) = slot_to_notify {
            let (lock, cvar) = &*slot;
            let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
            *guard = Some(result.clone());
            cvar.notify_all();
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn widens_interval_when_rest_quota_falls_below_threshold() {
        let coord = RateLimitCoordinator::with_safety_threshold(500);
        let base = Duration::from_secs(6);
        let max = Duration::from_secs(60);

        // Above threshold -> base interval, no throttle reason.
        coord.record_rest_headers("github.com", Some(4_500), Some(5_000), Some(1_700_000_600));
        let (delay, reason) = coord.recommended_interval("github.com", base, max, 1_700_000_000);
        assert_eq!(delay, base);
        assert!(reason.is_none());

        // Halfway below threshold (250/500) -> widened halfway between 6s and 60s = 33s.
        coord.record_rest_headers("github.com", Some(250), Some(5_000), Some(1_700_000_600));
        let (delay, reason) = coord.recommended_interval("github.com", base, max, 1_700_000_000);
        assert_eq!(delay, Duration::from_secs(33));
        assert!(reason
            .as_deref()
            .is_some_and(|r| r.contains("250/5000") && r.contains("widening")));

        // Exhausted (0 remaining) -> waits until reset capped by max.
        coord.record_rest_headers("github.com", Some(0), Some(5_000), Some(1_700_000_045));
        let (delay, reason) = coord.recommended_interval("github.com", base, max, 1_700_000_000);
        assert_eq!(delay, Duration::from_secs(45));
        assert!(reason.as_deref().is_some_and(|r| r.contains("exhausted")));
    }

    #[test]
    fn tracks_graphql_cost_and_throttles_when_graphql_quota_low() {
        let coord = RateLimitCoordinator::with_safety_threshold(500);
        coord.record_graphql_rate_limit(
            "github.com",
            Some(4),
            Some(100),
            Some(5_000),
            Some(1_700_000_900),
        );
        let status = coord.status("github.com").expect("status present");
        assert_eq!(status.last_graphql_cost, Some(4));
        assert_eq!(status.graphql_remaining, Some(100));
        assert!(status.throttled);
        assert!(status.reason.contains("GraphQL"));
        assert!(status.reason.contains("100/5000"));
    }

    #[test]
    fn parses_rfc3339_utc_reset_timestamp() {
        assert_eq!(
            parse_rfc3339_utc_epoch_secs("2026-12-17T18:00:00Z"),
            Some(1_797_530_400)
        );
        assert_eq!(parse_rfc3339_utc_epoch_secs("not-a-date"), None);
    }

    #[test]
    fn coalescer_deduplicates_concurrent_refreshes() {
        let coalescer = Arc::new(RefreshCoalescer::new(Duration::from_secs(5)));
        let calls = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(std::sync::Barrier::new(4));

        let handles: Vec<_> = (0..4)
            .map(|_| {
                let coalescer = Arc::clone(&coalescer);
                let calls = Arc::clone(&calls);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    coalescer.run("acme/repo:runs", || {
                        calls.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(30));
                        42usize
                    })
                })
            })
            .collect();

        for h in handles {
            assert_eq!(h.join().unwrap(), 42);
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "four concurrent callers must coalesce into one upstream call"
        );
    }
}
