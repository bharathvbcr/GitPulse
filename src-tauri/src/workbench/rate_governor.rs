//! Shared Swarm Rate-Limit & Concurrency Governor (`RateGovernor`).
//!
//! Coordinates per-provider concurrent lane/agent execution caps and
//! exponential jittered `429` rate-limit backoff across parallel workbench
//! queues (`queue_driver`) and child terminal orchestration (`orchestrate`),
//! preventing synchronized 429 retry storms when launching 10+ parallel lanes.

use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Default maximum concurrent active lanes/sessions per provider.
pub const DEFAULT_PROVIDER_MAX_CONCURRENT: usize = 4;
/// Default base backoff after an HTTP 429 / rate-limit signal.
pub const DEFAULT_BASE_BACKOFF: Duration = Duration::from_millis(500);
/// Default maximum backoff ceiling for exponential 429 decay.
pub const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(60);
/// Default +/- jitter ratio (25%) to desynchronize parallel lane retries.
pub const DEFAULT_JITTER_RATIO: f64 = 0.25;
/// Default proactive quota safety floor ratio (10% of provider limit).
pub const DEFAULT_QUOTA_SAFETY_FLOOR_RATIO: f64 = 0.10;
/// Default proactive quota safety floor minimum absolute remaining requests.
pub const DEFAULT_QUOTA_SAFETY_FLOOR_MIN: u64 = 20;
/// Maximum exponent applied to `base_backoff * 2^exp`.
const MAX_BACKOFF_EXPONENT: u32 = 7;

#[derive(Debug, Clone)]
pub struct RateGovernorConfig {
    pub default_max_concurrent: usize,
    pub provider_caps: HashMap<String, usize>,
    pub base_backoff: Duration,
    pub max_backoff: Duration,
    pub jitter_ratio: f64,
}

impl Default for RateGovernorConfig {
    fn default() -> Self {
        Self {
            default_max_concurrent: DEFAULT_PROVIDER_MAX_CONCURRENT,
            provider_caps: HashMap::new(),
            base_backoff: DEFAULT_BASE_BACKOFF,
            max_backoff: DEFAULT_MAX_BACKOFF,
            jitter_ratio: DEFAULT_JITTER_RATIO,
        }
    }
}

impl RateGovernorConfig {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_default_cap(mut self, cap: usize) -> Self {
        self.default_max_concurrent = cap.max(1);
        self
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_provider_cap(mut self, provider: &str, cap: usize) -> Self {
        self.provider_caps
            .insert(RateGovernor::canonical_provider(provider), cap.max(1));
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RateWaitReason {
    ConcurrencyCap {
        active: usize,
        limit: usize,
    },
    RateLimitBackoff {
        retry_after_ms: u64,
        consecutive_429s: u32,
    },
    QuotaExhausted {
        remaining: u64,
        limit: u64,
        retry_after_ms: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RateLimitWait {
    pub provider: String,
    pub reason: RateWaitReason,
    pub retry_after: Duration,
}

impl std::fmt::Display for RateLimitWait {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.reason {
            RateWaitReason::ConcurrencyCap { active, limit } => write!(
                f,
                "provider '{}' concurrency cap reached ({active}/{limit} active)",
                self.provider
            ),
            RateWaitReason::RateLimitBackoff {
                retry_after_ms,
                consecutive_429s,
            } => write!(
                f,
                "provider '{}' in 429 rate-limit backoff ({consecutive_429s}x; retry in {retry_after_ms}ms)",
                self.provider
            ),
            RateWaitReason::QuotaExhausted {
                remaining,
                limit,
                retry_after_ms,
            } => write!(
                f,
                "provider '{}' API quota low ({remaining}/{limit} remaining; retry in {retry_after_ms}ms)",
                self.provider
            ),
        }
    }
}

impl std::error::Error for RateLimitWait {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QuotaBudgetSnapshot {
    pub limit: u64,
    pub remaining: u64,
    pub reset_epoch_secs: Option<u64>,
    pub reset_at: Option<String>,
    pub low_budget: bool,
}

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProviderRateSnapshot {
    pub provider: String,
    pub in_flight: usize,
    pub max_concurrent: usize,
    pub consecutive_429s: u32,
    pub backoff_remaining_ms: u64,
    pub quota: Option<QuotaBudgetSnapshot>,
}

#[derive(Debug, Default)]
struct ProviderState {
    in_flight: usize,
    cap_override: Option<usize>,
    consecutive_429s: u32,
    blocked_until: Option<Instant>,
    quota_limit: Option<u64>,
    quota_remaining: Option<u64>,
    quota_reset_epoch_secs: Option<u64>,
    quota_reset_at: Option<String>,
    quota_blocked_until: Option<Instant>,
}

#[derive(Debug)]
struct GovernorState {
    config: RateGovernorConfig,
    providers: HashMap<String, ProviderState>,
    quota_safety_floor_ratio: f64,
    quota_safety_floor_min: u64,
}

#[derive(Debug)]
struct Inner {
    state: Mutex<GovernorState>,
    changed: Condvar,
    rng_seed: AtomicU64,
}

/// RAII concurrency permit. Dropping the permit releases the provider slot
/// immediately and wakes waiting callers, even across panics or early returns.
#[derive(Debug)]
pub struct RatePermit {
    inner: Arc<Inner>,
    provider: String,
}

impl RatePermit {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn provider(&self) -> &str {
        &self.provider
    }
}

impl Drop for RatePermit {
    fn drop(&mut self) {
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = guard.providers.get_mut(&self.provider) {
            entry.in_flight = entry.in_flight.saturating_sub(1);
        }
        drop(guard);
        self.inner.changed.notify_all();
    }
}

/// Thread-safe per-provider concurrency cap & exponential jittered 429 governor.
#[derive(Debug, Clone)]
pub struct RateGovernor {
    inner: Arc<Inner>,
}

impl Default for RateGovernor {
    fn default() -> Self {
        Self::new(RateGovernorConfig::default())
    }
}

impl RateGovernor {
    pub fn new(config: RateGovernorConfig) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0x9e37_79b9_7f4a_7c15, |d| d.as_nanos() as u64);
        let seed = nanos ^ (u64::from(std::process::id()) << 17) ^ 0xa076_1d64_78bd_642f;
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(GovernorState {
                    config,
                    providers: HashMap::new(),
                    quota_safety_floor_ratio: DEFAULT_QUOTA_SAFETY_FLOOR_RATIO,
                    quota_safety_floor_min: DEFAULT_QUOTA_SAFETY_FLOOR_MIN,
                }),
                changed: Condvar::new(),
                rng_seed: AtomicU64::new(seed.max(1)),
            }),
        }
    }

    /// Process-wide shared governor coordinating parallel workbench & terminal lanes.
    pub fn shared() -> &'static Self {
        static SHARED: OnceLock<RateGovernor> = OnceLock::new();
        SHARED.get_or_init(Self::default)
    }

    pub fn canonical_provider(raw: &str) -> String {
        let trimmed = raw.trim().to_ascii_lowercase();
        match trimmed.as_str() {
            "" => "default".to_owned(),
            "antigravity" => "agy".to_owned(),
            other => other.to_owned(),
        }
    }

    fn cap_for(state: &GovernorState, key: &str) -> usize {
        if let Some(cap) = state.providers.get(key).and_then(|p| p.cap_override) {
            return cap.max(1);
        }
        if let Some(cap) = state.config.provider_caps.get(key) {
            return (*cap).max(1);
        }
        state.config.default_max_concurrent.max(1)
    }

    pub fn effective_cap(&self, provider: &str) -> usize {
        let key = Self::canonical_provider(provider);
        let guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Self::cap_for(&guard, &key)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_provider_cap(&self, provider: &str, max_concurrent: usize) {
        let key = Self::canonical_provider(provider);
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.providers.entry(key).or_default().cap_override = Some(max_concurrent.max(1));
        drop(guard);
        self.inner.changed.notify_all();
    }

    /// Non-blocking attempt to acquire a concurrency permit for `provider`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn try_acquire(&self, provider: &str) -> Result<RatePermit, RateLimitWait> {
        let key = Self::canonical_provider(provider);
        let now = Instant::now();
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Self::try_acquire_locked(&self.inner, &mut guard, &key, now)
    }

    /// Acquires a concurrency permit for `provider`, waiting up to `timeout`
    /// while respecting active `429` backoffs and per-provider concurrency caps.
    pub fn acquire_within(
        &self,
        provider: &str,
        timeout: Duration,
    ) -> Result<RatePermit, RateLimitWait> {
        let key = Self::canonical_provider(provider);
        let deadline = Instant::now() + timeout;
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loop {
            let now = Instant::now();
            match Self::try_acquire_locked(&self.inner, &mut guard, &key, now) {
                Ok(permit) => return Ok(permit),
                Err(wait) => {
                    if now >= deadline {
                        return Err(wait);
                    }
                    let remaining = deadline.saturating_duration_since(now);
                    let slice = match wait.reason {
                        RateWaitReason::RateLimitBackoff { .. }
                        | RateWaitReason::QuotaExhausted { .. } => wait
                            .retry_after
                            .min(remaining)
                            .max(Duration::from_millis(1)),
                        RateWaitReason::ConcurrencyCap { .. } => {
                            remaining.min(Duration::from_millis(25))
                        }
                    };
                    let (next_guard, _) = self
                        .inner
                        .changed
                        .wait_timeout(guard, slice)
                        .unwrap_or_else(PoisonError::into_inner);
                    guard = next_guard;
                }
            }
        }
    }

    fn try_acquire_locked(
        inner: &Arc<Inner>,
        guard: &mut GovernorState,
        key: &str,
        now: Instant,
    ) -> Result<RatePermit, RateLimitWait> {
        let cap = Self::cap_for(guard, key);
        let entry = guard.providers.entry(key.to_owned()).or_default();
        if let Some(until) = entry.blocked_until {
            if until > now {
                let retry_after = until.saturating_duration_since(now);
                return Err(RateLimitWait {
                    provider: key.to_owned(),
                    reason: RateWaitReason::RateLimitBackoff {
                        retry_after_ms: u64::try_from(retry_after.as_millis()).unwrap_or(u64::MAX),
                        consecutive_429s: entry.consecutive_429s,
                    },
                    retry_after,
                });
            }
            entry.blocked_until = None;
        }
        if let Some(until) = entry.quota_blocked_until {
            if until > now {
                let retry_after = until.saturating_duration_since(now);
                return Err(RateLimitWait {
                    provider: key.to_owned(),
                    reason: RateWaitReason::QuotaExhausted {
                        remaining: entry.quota_remaining.unwrap_or(0),
                        limit: entry.quota_limit.unwrap_or(0),
                        retry_after_ms: u64::try_from(retry_after.as_millis()).unwrap_or(u64::MAX),
                    },
                    retry_after,
                });
            }
            entry.quota_blocked_until = None;
        }
        if entry.in_flight >= cap {
            return Err(RateLimitWait {
                provider: key.to_owned(),
                reason: RateWaitReason::ConcurrencyCap {
                    active: entry.in_flight,
                    limit: cap,
                },
                retry_after: Duration::from_millis(50),
            });
        }
        entry.in_flight += 1;
        Ok(RatePermit {
            inner: Arc::clone(inner),
            provider: key.to_owned(),
        })
    }

    fn next_jitter_unit(&self) -> f64 {
        // xorshift64* mixing atomic counter so concurrent threads never draw the same value.
        let mut prev = self.inner.rng_seed.load(Ordering::Relaxed);
        loop {
            let mut x = prev ^ (prev >> 12);
            x ^= x << 25;
            x ^= x >> 27;
            let next = x.wrapping_mul(0x2545_f491_4f6c_dd1d).max(1);
            match self.inner.rng_seed.compare_exchange_weak(
                prev,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    // Uniform in [0.0, 1.0)
                    let top53 = next >> 11;
                    return (top53 as f64) / ((1u64 << 53) as f64);
                }
                Err(actual) => prev = actual,
            }
        }
    }

    /// Records an HTTP `429` / rate-limit response for `provider`, updating
    /// exponential jittered backoff and returning the scheduled cooldown.
    pub fn record_rate_limit(
        &self,
        provider: &str,
        retry_after_hint: Option<Duration>,
    ) -> Duration {
        let key = Self::canonical_provider(provider);
        let unit = self.next_jitter_unit();
        let now = Instant::now();
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let base_ms = guard.config.base_backoff.as_secs_f64() * 1000.0;
        let max_ms = guard.config.max_backoff.as_secs_f64() * 1000.0;
        let jitter_ratio = guard.config.jitter_ratio.clamp(0.0, 0.9);

        let entry = guard.providers.entry(key).or_default();
        entry.consecutive_429s = entry.consecutive_429s.saturating_add(1);
        let exp = (entry.consecutive_429s - 1).min(MAX_BACKOFF_EXPONENT);
        let raw_ms = (base_ms * (1u64 << exp) as f64).min(max_ms);
        let hinted_ms = retry_after_hint
            .map(|d| (d.as_secs_f64() * 1000.0).min(max_ms))
            .unwrap_or(0.0);
        let target_ms = raw_ms.max(hinted_ms);
        let jitter_factor = (1.0 - jitter_ratio) + (2.0 * jitter_ratio * unit);
        let jittered_ms = (target_ms * jitter_factor).clamp(1.0, max_ms).round() as u64;
        let delay = Duration::from_millis(jittered_ms);

        let new_until = now + delay;
        entry.blocked_until = Some(match entry.blocked_until {
            Some(existing) if existing > new_until => existing,
            _ => new_until,
        });
        drop(guard);
        self.inner.changed.notify_all();
        delay
    }

    /// Records a clean provider completion, decaying any accumulated `429`
    /// penalty exponentially back toward `0`.
    pub fn record_success(&self, provider: &str) {
        let key = Self::canonical_provider(provider);
        let now = Instant::now();
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = guard.providers.get_mut(&key) {
            entry.consecutive_429s /= 2;
            if entry.blocked_until.is_some_and(|until| until <= now) {
                entry.blocked_until = None;
            }
        }
        drop(guard);
        self.inner.changed.notify_all();
    }

    pub fn backoff_remaining(&self, provider: &str) -> Option<Duration> {
        let key = Self::canonical_provider(provider);
        let now = Instant::now();
        let guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard
            .providers
            .get(&key)
            .and_then(|entry| entry.blocked_until)
            .and_then(|until| (until > now).then(|| until.saturating_duration_since(now)))
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn snapshot(&self, provider: &str) -> ProviderRateSnapshot {
        let key = Self::canonical_provider(provider);
        let now = Instant::now();
        let guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let cap = Self::cap_for(&guard, &key);
        let floor_ratio = guard.quota_safety_floor_ratio;
        let floor_min = guard.quota_safety_floor_min;
        let (in_flight, consecutive_429s, backoff_remaining_ms, quota) = guard
            .providers
            .get(&key)
            .map(|entry| {
                let rem = entry
                    .blocked_until
                    .or(entry.quota_blocked_until)
                    .and_then(|until| (until > now).then(|| until.saturating_duration_since(now)))
                    .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
                let quota = Self::entry_quota_snapshot(entry, floor_ratio, floor_min);
                (entry.in_flight, entry.consecutive_429s, rem, quota)
            })
            .unwrap_or((0, 0, 0, None));
        ProviderRateSnapshot {
            provider: key,
            in_flight,
            max_concurrent: cap,
            consecutive_429s,
            backoff_remaining_ms,
            quota,
        }
    }

    /// Configures the proactive quota safety floor used to pause automated
    /// pagination loops before exhausting a provider's API budget.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_quota_safety_floor(&self, ratio: f64, min_requests: u64) {
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.quota_safety_floor_ratio = ratio.clamp(0.0, 0.9);
        guard.quota_safety_floor_min = min_requests;
    }

    fn is_below_floor(limit: u64, remaining: u64, ratio: f64, min_requests: u64) -> bool {
        if remaining == 0 {
            return true;
        }
        let pct_floor = ((limit as f64) * ratio).ceil() as u64;
        let floor = pct_floor.max(min_requests);
        remaining <= floor
    }

    fn entry_quota_snapshot(
        entry: &ProviderState,
        floor_ratio: f64,
        floor_min: u64,
    ) -> Option<QuotaBudgetSnapshot> {
        let remaining = entry.quota_remaining?;
        let limit = entry.quota_limit.unwrap_or(remaining);
        let low_budget = Self::is_below_floor(limit, remaining, floor_ratio, floor_min);
        Some(QuotaBudgetSnapshot {
            limit,
            remaining,
            reset_epoch_secs: entry.quota_reset_epoch_secs,
            reset_at: entry.quota_reset_at.clone(),
            low_budget,
        })
    }

    /// Records observed API quota headers / GraphQL `rateLimit` fields for `provider`.
    /// When `remaining == 0`, schedules a proactive cooldown until reset (clamped to
    /// `max_backoff`) so callers pause before hitting HTTP 429.
    pub fn record_quota_budget(
        &self,
        provider: &str,
        limit: Option<u64>,
        remaining: Option<u64>,
        reset_epoch_secs: Option<u64>,
        reset_at: Option<String>,
    ) -> Option<QuotaBudgetSnapshot> {
        if limit.is_none()
            && remaining.is_none()
            && reset_epoch_secs.is_none()
            && reset_at.is_none()
        {
            return None;
        }
        let key = Self::canonical_provider(provider);
        let now = Instant::now();
        let now_epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let max_backoff = guard.config.max_backoff;
        let base_backoff = guard.config.base_backoff;
        let floor_ratio = guard.quota_safety_floor_ratio;
        let floor_min = guard.quota_safety_floor_min;

        let entry = guard.providers.entry(key).or_default();
        if let Some(l) = limit {
            entry.quota_limit = Some(l);
        }
        if let Some(r) = remaining {
            entry.quota_remaining = Some(r);
        }
        if let Some(ts) = reset_epoch_secs {
            entry.quota_reset_epoch_secs = Some(ts);
        }
        if let Some(at) = reset_at {
            entry.quota_reset_at = Some(at);
        }

        if entry.quota_remaining == Some(0) {
            let wait = entry
                .quota_reset_epoch_secs
                .and_then(|ts| ts.checked_sub(now_epoch))
                .filter(|&secs| secs > 0)
                .map(Duration::from_secs)
                .unwrap_or(base_backoff)
                .min(max_backoff);
            let until = now + wait;
            entry.quota_blocked_until = Some(match entry.quota_blocked_until {
                Some(existing) if existing > until => existing,
                _ => until,
            });
        } else if entry.quota_remaining.is_some_and(|r| r > 0) {
            entry.quota_blocked_until = None;
        }

        let snap = Self::entry_quota_snapshot(entry, floor_ratio, floor_min);
        drop(guard);
        self.inner.changed.notify_all();
        snap
    }

    /// Returns the most recently observed quota budget for `provider`, if any.
    pub fn quota_budget(&self, provider: &str) -> Option<QuotaBudgetSnapshot> {
        let key = Self::canonical_provider(provider);
        let guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let floor_ratio = guard.quota_safety_floor_ratio;
        let floor_min = guard.quota_safety_floor_min;
        guard
            .providers
            .get(&key)
            .and_then(|entry| Self::entry_quota_snapshot(entry, floor_ratio, floor_min))
    }

    /// Checks whether an automated multi-page loop (e.g. `Show all N`) may proceed
    /// for `provider`. Returns `Err(RateLimitWait)` with `QuotaExhausted` when the
    /// remaining budget has reached the proactive safety floor.
    pub fn check_auto_pagination_budget(
        &self,
        provider: &str,
    ) -> Result<Option<QuotaBudgetSnapshot>, RateLimitWait> {
        let key = Self::canonical_provider(provider);
        let now_epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let Some(snap) = self.quota_budget(&key) else {
            return Ok(None);
        };
        if snap.low_budget {
            let retry_secs = snap
                .reset_epoch_secs
                .and_then(|ts| ts.checked_sub(now_epoch))
                .unwrap_or(60);
            let retry_after = Duration::from_secs(retry_secs);
            return Err(RateLimitWait {
                provider: key,
                reason: RateWaitReason::QuotaExhausted {
                    remaining: snap.remaining,
                    limit: snap.limit,
                    retry_after_ms: u64::try_from(retry_after.as_millis()).unwrap_or(u64::MAX),
                },
                retry_after,
            });
        }
        Ok(Some(snap))
    }

    /// Detects explicit API `429` / rate-limit error phrases in provider output
    /// and extracts an optional `Retry-After: <seconds>` hint.
    pub fn detect_rate_limit_signal(text: &str) -> Option<Duration> {
        let lower = text.to_ascii_lowercase();
        let is_429 = lower.contains("429 too many requests")
            || lower.contains("http 429")
            || lower.contains("status 429")
            || lower.contains("status: 429")
            || lower.contains("rate_limit_error")
            || lower.contains("rate limit exceeded");
        if !is_429 {
            return None;
        }
        let hint_secs = lower
            .split("retry-after")
            .nth(1)
            .and_then(|tail| {
                let cleaned = tail.trim_start_matches([':', '=', ' ']);
                let digits: String = cleaned.chars().take_while(|c| c.is_ascii_digit()).collect();
                digits.parse::<u64>().ok()
            })
            .unwrap_or(0);
        Some(Duration::from_secs(hint_secs))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cap_enforcement_across_many_parallel_lanes_and_independent_providers() {
        let gov = RateGovernor::new(
            RateGovernorConfig::default()
                .with_default_cap(3)
                .with_provider_cap("codex", 2),
        );

        let active = Arc::new(AtomicU64::new(0));
        let max_seen = Arc::new(AtomicU64::new(0));
        let completed = Arc::new(AtomicU64::new(0));

        // 12 parallel claude lanes fight for cap=3 without exceeding it.
        std::thread::scope(|scope| {
            for _ in 0..12 {
                scope.spawn(|| {
                    let permit = gov
                        .acquire_within("claude", Duration::from_secs(5))
                        .unwrap();
                    let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_seen.fetch_max(cur, Ordering::SeqCst);
                    assert!(cur <= 3, "exceeded claude concurrency cap: {cur}");
                    std::thread::sleep(Duration::from_millis(8));
                    active.fetch_sub(1, Ordering::SeqCst);
                    drop(permit);
                    completed.fetch_add(1, Ordering::SeqCst);
                });
            }
        });
        assert_eq!(completed.load(Ordering::SeqCst), 12);
        assert!(max_seen.load(Ordering::SeqCst) <= 3);
        assert_eq!(gov.snapshot("claude").in_flight, 0);

        // Provider caps are isolated per provider.
        let p1 = gov.try_acquire("codex").unwrap();
        assert_eq!(p1.provider(), "codex");
        let p2 = gov.try_acquire("codex").unwrap();
        let err = gov.try_acquire("codex").unwrap_err();
        assert!(matches!(
            err.reason,
            RateWaitReason::ConcurrencyCap {
                active: 2,
                limit: 2
            }
        ));
        gov.set_provider_cap("codex", 3);
        let p3 = gov.try_acquire("codex").unwrap();
        assert!(gov.try_acquire("claude").is_ok());
        drop((p1, p2, p3));
    }

    #[test]
    fn release_on_drop_frees_slot_even_on_panic_unwind() {
        let gov = RateGovernor::new(RateGovernorConfig::default().with_default_cap(1));
        let gov_clone = gov.clone();
        let joined = std::thread::spawn(move || {
            let _permit = gov_clone.try_acquire("manvi").unwrap();
            panic!("simulated worker failure while holding permit");
        })
        .join();
        assert!(joined.is_err());

        // Slot MUST be released automatically when panic unwound `_permit`.
        assert_eq!(gov.snapshot("manvi").in_flight, 0);
        let reacquired = gov.try_acquire("manvi").unwrap();
        assert_eq!(gov.snapshot("manvi").in_flight, 1);
        drop(reacquired);
        assert_eq!(gov.snapshot("manvi").in_flight, 0);
    }

    #[test]
    fn exponential_jittered_429_backoff_and_decay_behavior() {
        // Seconds, not milliseconds: a backoff must outlast any pause a loaded
        // runner puts between recording a 429 and the check that it still
        // blocks. At 40 ms, a 30 ms pause let it lapse first. Nothing on this
        // governor waits for a backoff to end; `short` below does.
        let gov = RateGovernor::new(RateGovernorConfig {
            default_max_concurrent: 4,
            provider_caps: HashMap::new(),
            base_backoff: Duration::from_secs(40),
            max_backoff: Duration::from_secs(400),
            jitter_ratio: 0.25,
        });

        let d1 = gov.record_rate_limit("agy", None);
        assert!((30_000..=50_000).contains(&d1.as_millis()), "d1={d1:?}");
        let wait = gov.try_acquire("agy").unwrap_err();
        assert!(matches!(
            wait.reason,
            RateWaitReason::RateLimitBackoff {
                consecutive_429s: 1,
                ..
            }
        ));

        let d2 = gov.record_rate_limit("agy", None);
        assert!((60_000..=100_000).contains(&d2.as_millis()), "d2={d2:?}");

        let d3 = gov.record_rate_limit("agy", Some(Duration::from_secs(250)));
        assert!((187_500..=312_500).contains(&d3.as_millis()), "d3={d3:?}");
        assert_eq!(gov.snapshot("agy").consecutive_429s, 3);

        // Success halves penalty until cleared (3 -> 1 -> 0).
        gov.record_success("agy");
        assert_eq!(gov.snapshot("agy").consecutive_429s, 1);
        gov.record_success("agy");
        assert_eq!(gov.snapshot("agy").consecutive_429s, 0);
        // A success decays the penalty but does not end a backoff still running.
        assert!(gov.try_acquire("agy").is_err());

        // Wait for cooldown to expire, then acquire succeeds.
        let short = RateGovernor::new(RateGovernorConfig {
            base_backoff: Duration::from_millis(40),
            max_backoff: Duration::from_millis(400),
            jitter_ratio: 0.25,
            ..Default::default()
        });
        let d = short.record_rate_limit("agy", None);
        std::thread::sleep(d + Duration::from_millis(20));
        assert!(short.try_acquire("agy").is_ok());

        // Jitter spreads delays across concurrent 429 recordings.
        let mut delays = Vec::new();
        for _ in 0..8 {
            let g = RateGovernor::new(RateGovernorConfig {
                base_backoff: Duration::from_millis(1000),
                max_backoff: Duration::from_secs(10),
                jitter_ratio: 0.25,
                ..Default::default()
            });
            delays.push(g.record_rate_limit("grok", None));
            std::thread::sleep(Duration::from_millis(1));
        }
        let min = delays.iter().min().unwrap();
        let max = delays.iter().max().unwrap();
        assert!(min < max, "expected jitter variation, got {delays:?}");
    }

    #[test]
    fn detects_429_rate_limit_signals_and_retry_after() {
        assert_eq!(
            RateGovernor::detect_rate_limit_signal("cargo test 429 passed"),
            None
        );
        assert_eq!(
            RateGovernor::detect_rate_limit_signal("HTTP 429 Too Many Requests\nRetry-After: 12"),
            Some(Duration::from_secs(12))
        );
        assert_eq!(
            RateGovernor::detect_rate_limit_signal("error: rate_limit_error"),
            Some(Duration::ZERO)
        );
    }

    #[test]
    fn proactive_quota_budget_blocks_zero_remaining_and_flags_safety_floor() {
        let gov = RateGovernor::new(RateGovernorConfig {
            default_max_concurrent: 4,
            provider_caps: HashMap::new(),
            base_backoff: Duration::from_secs(5),
            max_backoff: Duration::from_secs(60),
            jitter_ratio: 0.0,
        });

        let future_reset = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 120;

        // Healthy budget: 4820 / 5000 is well above 10% (500) and 20 requests.
        let healthy = gov
            .record_quota_budget(
                "forge:github.com",
                Some(5000),
                Some(4820),
                Some(future_reset),
                Some("2026-12-11T17:00:00Z".into()),
            )
            .unwrap();
        assert!(!healthy.low_budget);
        assert!(gov.check_auto_pagination_budget("forge:github.com").is_ok());
        assert!(gov.try_acquire("forge:github.com").is_ok());

        // Low budget by 10% floor: 450 / 5000 <= 500 -> pauses auto-pagination, still allows manual acquire.
        let low_pct = gov
            .record_quota_budget(
                "forge:github.com",
                Some(5000),
                Some(450),
                Some(future_reset),
                None,
            )
            .unwrap();
        assert!(low_pct.low_budget);
        let pause = gov
            .check_auto_pagination_budget("forge:github.com")
            .unwrap_err();
        assert!(matches!(
            pause.reason,
            RateWaitReason::QuotaExhausted {
                remaining: 450,
                limit: 5000,
                ..
            }
        ));
        assert!(gov.try_acquire("forge:github.com").is_ok());

        // Low budget by 20-request floor on a small limit (100): 18 <= 20.
        let low_min = gov
            .record_quota_budget(
                "forge:gitlab.com",
                Some(100),
                Some(18),
                Some(future_reset),
                None,
            )
            .unwrap();
        assert!(low_min.low_budget);
        assert!(gov
            .check_auto_pagination_budget("forge:gitlab.com")
            .is_err());

        // Zero remaining proactively blocks try_acquire BEFORE an HTTP 429 occurs.
        let exhausted = gov
            .record_quota_budget(
                "forge:api.bitbucket.org",
                Some(1000),
                Some(0),
                Some(future_reset),
                None,
            )
            .unwrap();
        assert!(exhausted.low_budget);
        let wait = gov.try_acquire("forge:api.bitbucket.org").unwrap_err();
        assert!(matches!(
            wait.reason,
            RateWaitReason::QuotaExhausted {
                remaining: 0,
                limit: 1000,
                ..
            }
        ));
        // Other hosts remain unaffected.
        assert!(gov.try_acquire("forge:github.com").is_ok());
    }
}
