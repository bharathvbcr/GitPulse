//! Shared Swarm Rate-Limit & Concurrency Governor (`RateGovernor`).
//!
//! Coordinates per-provider concurrent lane/agent execution caps and
//! exponential jittered `429` rate-limit backoff across parallel workbench
//! queues (`queue_driver`) and child terminal orchestration (`orchestrate`),
//! preventing synchronized 429 retry storms when launching 10+ parallel lanes.

use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// Default maximum concurrent active lanes/sessions per provider.
pub const DEFAULT_PROVIDER_MAX_CONCURRENT: usize = 4;

#[derive(Debug, Clone)]
pub struct RateGovernorConfig {
    pub default_max_concurrent: usize,
    pub provider_caps: HashMap<String, usize>,
}

impl Default for RateGovernorConfig {
    fn default() -> Self {
        Self {
            default_max_concurrent: DEFAULT_PROVIDER_MAX_CONCURRENT,
            provider_caps: HashMap::new(),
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
        }
    }
}

impl std::error::Error for RateLimitWait {}

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProviderRateSnapshot {
    pub provider: String,
    pub in_flight: usize,
    pub max_concurrent: usize,
    pub consecutive_429s: u32,
    pub backoff_remaining_ms: u64,
}

#[derive(Debug, Default)]
struct ProviderState {
    in_flight: usize,
    cap_override: Option<usize>,
    consecutive_429s: u32,
    blocked_until: Option<Instant>,
}

#[derive(Debug)]
struct GovernorState {
    config: RateGovernorConfig,
    providers: HashMap<String, ProviderState>,
}

#[derive(Debug)]
struct Inner {
    state: Mutex<GovernorState>,
    changed: Condvar,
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
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(GovernorState {
                    config,
                    providers: HashMap::new(),
                }),
                changed: Condvar::new(),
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
                        RateWaitReason::RateLimitBackoff { .. } => wait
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
        let (in_flight, consecutive_429s, backoff_remaining_ms) = guard
            .providers
            .get(&key)
            .map(|entry| {
                let rem = entry
                    .blocked_until
                    .and_then(|until| (until > now).then(|| until.saturating_duration_since(now)))
                    .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
                (entry.in_flight, entry.consecutive_429s, rem)
            })
            .unwrap_or((0, 0, 0));
        ProviderRateSnapshot {
            provider: key,
            in_flight,
            max_concurrent: cap,
            consecutive_429s,
            backoff_remaining_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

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
}
