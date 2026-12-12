//! Shared Swarm Rate-Limit & Concurrency Governor (`RateGovernor`).
//!
//! Coordinates per-provider concurrent lane/agent execution caps and
//! exponential jittered `429` rate-limit backoff across parallel workbench
//! queues (`queue_driver`) and child terminal orchestration (`orchestrate`),
//! preventing synchronized 429 retry storms when launching 10+ parallel lanes.

use serde::{Deserialize, Serialize};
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
/// Maximum exponent applied to `base_backoff * 2^exp`.
const MAX_BACKOFF_EXPONENT: u32 = 7;
/// Default stagger interval between consecutive queued session resumes (4s).
pub const DEFAULT_STAGGER_STEP_MS: u64 = 4_000;
/// Maximum randomized jitter (+/-) added to each staggered slot above slot 0.
pub const DEFAULT_STAGGER_JITTER_MS: u64 = 1_500;
/// Default maximum automatic recovery attempts before failing a queued session.
pub const DEFAULT_MAX_RECOVERY_ATTEMPTS: u32 = 3;

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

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
    QuotaResetWindow {
        reset_at_ms: u64,
        remaining_ms: u64,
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
            RateWaitReason::QuotaResetWindow {
                reset_at_ms,
                remaining_ms,
            } => write!(
                f,
                "provider '{}' quota cooldown active until {reset_at_ms} ({remaining_ms}ms remaining)",
                self.provider
            ),
        }
    }
}

impl std::error::Error for RateLimitWait {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoverySessionKind {
    Mavi,
    Terminal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryStatus {
    Queued,
    Resuming,
    Paused,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedRecovery {
    pub session_id: String,
    pub provider: String,
    pub kind: RecoverySessionKind,
    pub label: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    pub queued_at_ms: u64,
    pub scheduled_resume_at_ms: u64,
    pub jitter_ms: u64,
    pub auto_resume: bool,
    pub attempts: u32,
    pub max_attempts: u32,
    pub status: RecoveryStatus,
    pub prompt_idle: bool,
    #[serde(default)]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct EnqueueRecoveryRequest {
    pub session_id: String,
    pub provider: String,
    pub kind: RecoverySessionKind,
    pub label: String,
    pub subtitle: Option<String>,
    pub reset_at_ms: Option<u64>,
    pub prompt_idle: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderRecoverySnapshot {
    pub provider: String,
    pub in_flight: usize,
    pub max_concurrent: usize,
    pub consecutive_429s: u32,
    pub backoff_remaining_ms: u64,
    pub reset_at_ms: Option<u64>,
    pub auto_resume_enabled: bool,
    pub last_reason: Option<String>,
    pub queued: Vec<QueuedRecovery>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RateGovernorSnapshot {
    pub generated_at_ms: u64,
    pub providers: Vec<ProviderRecoverySnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimitSignal {
    pub retry_after: Option<Duration>,
    pub reset_at_ms: Option<u64>,
    pub reason: String,
}

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProviderRateSnapshot {
    pub provider: String,
    pub in_flight: usize,
    pub max_concurrent: usize,
    pub consecutive_429s: u32,
    pub backoff_remaining_ms: u64,
}

#[derive(Debug)]
struct ProviderState {
    in_flight: usize,
    cap_override: Option<usize>,
    consecutive_429s: u32,
    blocked_until: Option<Instant>,
    reset_at_ms: Option<u64>,
    auto_resume_enabled: bool,
    last_reason: Option<String>,
    waitlist: Vec<QueuedRecovery>,
}

impl Default for ProviderState {
    fn default() -> Self {
        Self {
            in_flight: 0,
            cap_override: None,
            consecutive_429s: 0,
            blocked_until: None,
            reset_at_ms: None,
            auto_resume_enabled: true,
            last_reason: None,
            waitlist: Vec::new(),
        }
    }
}

#[derive(Debug)]
struct GovernorState {
    config: RateGovernorConfig,
    providers: HashMap<String, ProviderState>,
}

type SnapshotListener = Arc<dyn Fn(RateGovernorSnapshot) + Send + Sync>;

struct Inner {
    state: Mutex<GovernorState>,
    changed: Condvar,
    rng_seed: AtomicU64,
    snapshot_listener: Mutex<Option<SnapshotListener>>,
}

impl std::fmt::Debug for Inner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inner")
            .field("state", &self.state)
            .field("rng_seed", &self.rng_seed)
            .finish()
    }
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
                }),
                changed: Condvar::new(),
                rng_seed: AtomicU64::new(seed.max(1)),
                snapshot_listener: Mutex::new(None),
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
                        | RateWaitReason::QuotaResetWindow { .. } => wait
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
        let now_ms = now_unix_ms();
        let cap = Self::cap_for(guard, key);
        let entry = guard.providers.entry(key.to_owned()).or_default();
        if let Some(reset_at) = entry.reset_at_ms {
            if reset_at > now_ms {
                let remaining_ms = reset_at.saturating_sub(now_ms);
                return Err(RateLimitWait {
                    provider: key.to_owned(),
                    reason: RateWaitReason::QuotaResetWindow {
                        reset_at_ms: reset_at,
                        remaining_ms,
                    },
                    retry_after: Duration::from_millis(remaining_ms),
                });
            }
            entry.reset_at_ms = None;
        }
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
        let now_ms = now_unix_ms();
        let guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = guard.providers.get(&key)?;
        let mono = entry
            .blocked_until
            .and_then(|until| (until > now).then(|| until.saturating_duration_since(now)));
        let wall = entry
            .reset_at_ms
            .filter(|&reset| reset > now_ms)
            .map(|reset| Duration::from_millis(reset.saturating_sub(now_ms)));
        match (mono, wall) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    /// Registers a listener invoked outside the governor lock whenever
    /// provider cooldowns or recovery waitlists change.
    pub fn set_snapshot_listener<F>(&self, listener: F)
    where
        F: Fn(RateGovernorSnapshot) + Send + Sync + 'static,
    {
        let mut slot = self
            .inner
            .snapshot_listener
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *slot = Some(Arc::new(listener));
    }

    fn emit_snapshot(&self, snapshot: RateGovernorSnapshot) {
        let listener = self
            .inner
            .snapshot_listener
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(cb) = listener {
            cb(snapshot);
        }
    }

    fn build_recovery_snapshot_locked(
        guard: &GovernorState,
        now: Instant,
        now_ms: u64,
    ) -> RateGovernorSnapshot {
        let mut keys: Vec<String> = guard.providers.keys().cloned().collect();
        keys.sort();
        let mut providers = Vec::with_capacity(keys.len());
        for key in keys {
            let Some(entry) = guard.providers.get(&key) else {
                continue;
            };
            let mono_ms = entry
                .blocked_until
                .and_then(|until| (until > now).then(|| until.saturating_duration_since(now)))
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
            let active_reset_at = entry.reset_at_ms.filter(|&r| r > now_ms);
            let wall_ms = active_reset_at.map_or(0, |r| r.saturating_sub(now_ms));
            let backoff_remaining_ms = mono_ms.max(wall_ms);
            if backoff_remaining_ms == 0
                && entry.waitlist.is_empty()
                && entry.auto_resume_enabled
                && entry.consecutive_429s == 0
            {
                continue;
            }
            providers.push(ProviderRecoverySnapshot {
                provider: key.clone(),
                in_flight: entry.in_flight,
                max_concurrent: Self::cap_for(guard, &key),
                consecutive_429s: entry.consecutive_429s,
                backoff_remaining_ms,
                reset_at_ms: active_reset_at,
                auto_resume_enabled: entry.auto_resume_enabled,
                last_reason: entry.last_reason.clone(),
                queued: entry.waitlist.clone(),
            });
        }
        RateGovernorSnapshot {
            generated_at_ms: now_ms,
            providers,
        }
    }

    /// Returns a snapshot of all providers with active cooldowns or queued sessions.
    pub fn recovery_snapshot(&self) -> RateGovernorSnapshot {
        let now = Instant::now();
        let now_ms = now_unix_ms();
        let guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Self::build_recovery_snapshot_locked(&guard, now, now_ms)
    }

    fn recompute_waitlist_schedule(&self, entry: &mut ProviderState, now_ms: u64) {
        let base_ms = entry.reset_at_ms.unwrap_or(now_ms).max(now_ms);
        let mut active_slot = 0usize;
        for item in &mut entry.waitlist {
            if item.status == RecoveryStatus::Resuming || item.status == RecoveryStatus::Failed {
                continue;
            }
            if !item.auto_resume || !entry.auto_resume_enabled {
                item.status = RecoveryStatus::Paused;
            } else {
                item.status = RecoveryStatus::Queued;
            }
            let jitter_ms = if active_slot == 0 {
                0
            } else {
                let base_step = (active_slot as u64).saturating_mul(DEFAULT_STAGGER_STEP_MS);
                let unit = self.next_jitter_unit();
                let delta =
                    ((unit * 2.0 - 1.0) * (DEFAULT_STAGGER_JITTER_MS as f64)).round() as i64;
                base_step.saturating_add_signed(delta).max(1_000)
            };
            item.jitter_ms = jitter_ms;
            item.scheduled_resume_at_ms = base_ms.saturating_add(jitter_ms);
            active_slot += 1;
        }
    }

    /// Records a wall-clock quota reset timestamp for `provider` (Unix ms),
    /// synchronizing cooldown state across Mavi, Terminal, and Workbench callers.
    pub fn record_quota_reset(
        &self,
        provider: &str,
        reset_at_ms: u64,
        reason: Option<String>,
    ) -> u64 {
        let key = Self::canonical_provider(provider);
        let now = Instant::now();
        let now_ms = now_unix_ms();
        let effective_reset = reset_at_ms.max(now_ms.saturating_add(1_000));
        let snapshot = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let entry = guard.providers.entry(key).or_default();
            let merged = match entry.reset_at_ms {
                Some(existing) if existing > effective_reset => existing,
                _ => effective_reset,
            };
            entry.reset_at_ms = Some(merged);
            let remaining = Duration::from_millis(merged.saturating_sub(now_ms));
            let mono_until = now + remaining;
            entry.blocked_until = Some(match entry.blocked_until {
                Some(existing) if existing > mono_until => existing,
                _ => mono_until,
            });
            if let Some(msg) = reason.filter(|s| !s.trim().is_empty()) {
                entry.last_reason = Some(msg);
            }
            self.recompute_waitlist_schedule(entry, now_ms);
            Self::build_recovery_snapshot_locked(&guard, now, now_ms)
        };
        self.inner.changed.notify_all();
        self.emit_snapshot(snapshot);
        effective_reset
    }

    /// Adds or updates a session in the provider's staggered auto-resume waitlist.
    pub fn enqueue_recovery(&self, req: EnqueueRecoveryRequest) -> QueuedRecovery {
        let key = Self::canonical_provider(&req.provider);
        let now = Instant::now();
        let now_ms = now_unix_ms();
        let (queued_item, snapshot) = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let entry = guard.providers.entry(key.clone()).or_default();
            if let Some(reset_at) = req.reset_at_ms {
                let effective = reset_at.max(now_ms.saturating_add(1_000));
                entry.reset_at_ms = Some(match entry.reset_at_ms {
                    Some(existing) if existing > effective => existing,
                    _ => effective,
                });
                let remaining = Duration::from_millis(
                    entry
                        .reset_at_ms
                        .unwrap_or(effective)
                        .saturating_sub(now_ms),
                );
                let mono_until = now + remaining;
                entry.blocked_until = Some(match entry.blocked_until {
                    Some(existing) if existing > mono_until => existing,
                    _ => mono_until,
                });
            }
            if let Some(reason) = req.reason.filter(|s| !s.trim().is_empty()) {
                entry.last_reason = Some(reason);
            }
            if let Some(existing) = entry
                .waitlist
                .iter_mut()
                .find(|item| item.session_id == req.session_id)
            {
                existing.label = req.label;
                existing.subtitle = req.subtitle;
                existing.prompt_idle = req.prompt_idle;
                existing.last_error = None;
                if existing.status == RecoveryStatus::Failed {
                    existing.status = if existing.auto_resume && entry.auto_resume_enabled {
                        RecoveryStatus::Queued
                    } else {
                        RecoveryStatus::Paused
                    };
                }
            } else {
                let status = if entry.auto_resume_enabled {
                    RecoveryStatus::Queued
                } else {
                    RecoveryStatus::Paused
                };
                entry.waitlist.push(QueuedRecovery {
                    session_id: req.session_id.clone(),
                    provider: key.clone(),
                    kind: req.kind,
                    label: req.label,
                    subtitle: req.subtitle,
                    queued_at_ms: now_ms,
                    scheduled_resume_at_ms: entry.reset_at_ms.unwrap_or(now_ms),
                    jitter_ms: 0,
                    auto_resume: true,
                    attempts: 0,
                    max_attempts: DEFAULT_MAX_RECOVERY_ATTEMPTS,
                    status,
                    prompt_idle: req.prompt_idle,
                    last_error: None,
                });
            }
            self.recompute_waitlist_schedule(entry, now_ms);
            let item = entry
                .waitlist
                .iter()
                .find(|i| i.session_id == req.session_id)
                .cloned()
                .expect("just inserted or updated");
            let snap = Self::build_recovery_snapshot_locked(&guard, now, now_ms);
            (item, snap)
        };
        self.inner.changed.notify_all();
        self.emit_snapshot(snapshot);
        queued_item
    }

    /// Removes `session_id` from any provider waitlist immediately.
    pub fn remove_session(&self, session_id: &str) -> bool {
        let now = Instant::now();
        let now_ms = now_unix_ms();
        let mut removed = false;
        let snapshot = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for entry in guard.providers.values_mut() {
                let before = entry.waitlist.len();
                entry.waitlist.retain(|item| item.session_id != session_id);
                if entry.waitlist.len() != before {
                    removed = true;
                    self.recompute_waitlist_schedule(entry, now_ms);
                }
            }
            if removed {
                Some(Self::build_recovery_snapshot_locked(&guard, now, now_ms))
            } else {
                None
            }
        };
        if let Some(snap) = snapshot {
            self.inner.changed.notify_all();
            self.emit_snapshot(snap);
        }
        removed
    }

    /// Moves `session_id` to `target_index` within its provider's waitlist.
    pub fn reorder_session(&self, session_id: &str, target_index: usize) -> bool {
        let now = Instant::now();
        let now_ms = now_unix_ms();
        let mut moved = false;
        let snapshot = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for entry in guard.providers.values_mut() {
                if let Some(pos) = entry
                    .waitlist
                    .iter()
                    .position(|item| item.session_id == session_id)
                {
                    let item = entry.waitlist.remove(pos);
                    let clamped = target_index.min(entry.waitlist.len());
                    entry.waitlist.insert(clamped, item);
                    self.recompute_waitlist_schedule(entry, now_ms);
                    moved = true;
                    break;
                }
            }
            if moved {
                Some(Self::build_recovery_snapshot_locked(&guard, now, now_ms))
            } else {
                None
            }
        };
        if let Some(snap) = snapshot {
            self.inner.changed.notify_all();
            self.emit_snapshot(snap);
        }
        moved
    }

    /// Moves `session_id` to the front of its provider's waitlist.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn prioritize_session(&self, session_id: &str) -> bool {
        self.reorder_session(session_id, 0)
    }

    /// Enables or disables local auto-resume for one queued session.
    pub fn set_session_auto_resume(&self, session_id: &str, enabled: bool) -> bool {
        let now = Instant::now();
        let now_ms = now_unix_ms();
        let mut changed = false;
        let snapshot = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for entry in guard.providers.values_mut() {
                if let Some(item) = entry
                    .waitlist
                    .iter_mut()
                    .find(|item| item.session_id == session_id)
                {
                    item.auto_resume = enabled;
                    if enabled && item.status == RecoveryStatus::Failed {
                        item.attempts = 0;
                        item.last_error = None;
                    }
                    self.recompute_waitlist_schedule(entry, now_ms);
                    changed = true;
                    break;
                }
            }
            if changed {
                Some(Self::build_recovery_snapshot_locked(&guard, now, now_ms))
            } else {
                None
            }
        };
        if let Some(snap) = snapshot {
            self.inner.changed.notify_all();
            self.emit_snapshot(snap);
        }
        changed
    }

    /// Enables or disables auto-resume globally for a provider ("Pause all").
    pub fn set_provider_auto_resume(&self, provider: &str, enabled: bool) {
        let key = Self::canonical_provider(provider);
        let now = Instant::now();
        let now_ms = now_unix_ms();
        let snapshot = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let entry = guard.providers.entry(key).or_default();
            entry.auto_resume_enabled = enabled;
            self.recompute_waitlist_schedule(entry, now_ms);
            Self::build_recovery_snapshot_locked(&guard, now, now_ms)
        };
        self.inner.changed.notify_all();
        self.emit_snapshot(snapshot);
    }

    /// Marks `session_id` for immediate resume, bypassing the remaining cooldown window.
    pub fn trigger_resume_now(&self, session_id: &str) -> Option<QueuedRecovery> {
        let now = Instant::now();
        let now_ms = now_unix_ms();
        let (taken, snapshot) = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let mut found = None;
            for entry in guard.providers.values_mut() {
                if let Some(item) = entry
                    .waitlist
                    .iter_mut()
                    .find(|item| item.session_id == session_id)
                {
                    item.status = RecoveryStatus::Resuming;
                    item.auto_resume = true;
                    item.scheduled_resume_at_ms = now_ms;
                    item.jitter_ms = 0;
                    found = Some(item.clone());
                    break;
                }
            }
            let snap = found
                .as_ref()
                .map(|_| Self::build_recovery_snapshot_locked(&guard, now, now_ms));
            (found, snap)
        };
        if let Some(snap) = snapshot {
            self.inner.changed.notify_all();
            self.emit_snapshot(snap);
        }
        taken
    }

    /// Returns all queued sessions whose staggered resume time has arrived,
    /// respecting per-provider concurrency caps and auto-resume toggles.
    pub fn take_due_recoveries(&self, now_ms: u64) -> Vec<QueuedRecovery> {
        let now = Instant::now();
        let (due, snapshot) = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let mut due = Vec::new();
            let mut mutated = false;
            let keys: Vec<String> = guard.providers.keys().cloned().collect();
            for key in keys {
                let cap = Self::cap_for(&guard, &key);
                let Some(entry) = guard.providers.get_mut(&key) else {
                    continue;
                };
                if entry.reset_at_ms.is_some_and(|r| r <= now_ms) {
                    entry.reset_at_ms = None;
                    mutated = true;
                }
                if !entry.auto_resume_enabled {
                    continue;
                }
                let resuming_now = entry
                    .waitlist
                    .iter()
                    .filter(|i| i.status == RecoveryStatus::Resuming)
                    .count();
                let mut available_slots = cap.saturating_sub(entry.in_flight + resuming_now);
                if available_slots == 0 {
                    continue;
                }
                for item in &mut entry.waitlist {
                    if available_slots == 0 {
                        break;
                    }
                    if item.status == RecoveryStatus::Queued
                        && item.auto_resume
                        && item.scheduled_resume_at_ms <= now_ms
                    {
                        item.status = RecoveryStatus::Resuming;
                        due.push(item.clone());
                        available_slots -= 1;
                        mutated = true;
                    }
                }
            }
            let snap = mutated.then(|| Self::build_recovery_snapshot_locked(&guard, now, now_ms));
            (due, snap)
        };
        if let Some(snap) = snapshot {
            self.emit_snapshot(snap);
        }
        due
    }

    /// Records the outcome of a recovery attempt.
    /// Returns `true` if the session has permanently failed (exceeded retry cap).
    pub fn mark_recovery_outcome(&self, session_id: &str, outcome: Result<(), String>) -> bool {
        let now = Instant::now();
        let now_ms = now_unix_ms();
        let mut permanently_failed = false;
        let snapshot = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let mut changed = false;
            for entry in guard.providers.values_mut() {
                if let Some(pos) = entry
                    .waitlist
                    .iter()
                    .position(|item| item.session_id == session_id)
                {
                    changed = true;
                    match outcome {
                        Ok(()) => {
                            entry.waitlist.remove(pos);
                            self.recompute_waitlist_schedule(entry, now_ms);
                        }
                        Err(ref err) => {
                            let item = &mut entry.waitlist[pos];
                            item.attempts = item.attempts.saturating_add(1);
                            item.last_error = Some(err.clone());
                            if item.attempts >= item.max_attempts {
                                item.status = RecoveryStatus::Failed;
                                item.auto_resume = false;
                                permanently_failed = true;
                            } else {
                                item.status = if item.auto_resume && entry.auto_resume_enabled {
                                    RecoveryStatus::Queued
                                } else {
                                    RecoveryStatus::Paused
                                };
                                let backoff_ms = DEFAULT_STAGGER_STEP_MS
                                    .saturating_mul(1u64 << item.attempts.min(4));
                                item.scheduled_resume_at_ms = now_ms.saturating_add(backoff_ms);
                            }
                        }
                    }
                    break;
                }
            }
            changed.then(|| Self::build_recovery_snapshot_locked(&guard, now, now_ms))
        };
        if let Some(snap) = snapshot {
            self.inner.changed.notify_all();
            self.emit_snapshot(snap);
        }
        permanently_failed
    }

    /// Non-blocking check for whether `session_id` is actively queued/paused/resuming
    /// in `RateGovernor` (used to suppress generic failure notifications during recovery).
    pub fn is_session_queued(&self, session_id: &str) -> bool {
        let guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.providers.values().any(|entry| {
            entry.waitlist.iter().any(|item| {
                item.session_id == session_id
                    && matches!(
                        item.status,
                        RecoveryStatus::Queued | RecoveryStatus::Resuming | RecoveryStatus::Paused
                    )
            })
        })
    }

    /// Waits on the governor condvar until state changes or the next queued
    /// session is due (capped at `max_wait`).
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn wait_for_next_recovery(&self, max_wait: Duration) {
        let now_ms = now_unix_ms();
        let guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let earliest_ms = guard
            .providers
            .values()
            .filter(|e| e.auto_resume_enabled)
            .flat_map(|e| e.waitlist.iter())
            .filter(|item| item.status == RecoveryStatus::Queued && item.auto_resume)
            .map(|item| item.scheduled_resume_at_ms)
            .min();
        let wait = match earliest_ms {
            Some(at) if at <= now_ms => return,
            Some(at) => Duration::from_millis(at.saturating_sub(now_ms)).min(max_wait),
            None => max_wait,
        };
        let _ = self
            .inner
            .changed
            .wait_timeout(guard, wait.max(Duration::from_millis(25)))
            .unwrap_or_else(PoisonError::into_inner);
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

    /// Detects explicit API `429` / provider usage-limit error phrases in structured
    /// events or terminal output, extracting `Retry-After`, relative durations,
    /// ISO-8601 timestamps, or human-readable reset times.
    pub fn parse_rate_limit_signal(text: &str, now_ms: u64) -> Option<RateLimitSignal> {
        let lower = text.to_ascii_lowercase();
        let is_limit = lower.contains("429 too many requests")
            || lower.contains("http 429")
            || lower.contains("status 429")
            || lower.contains("status: 429")
            || lower.contains("rate_limit_error")
            || lower.contains("rate_limit_exceeded")
            || lower.contains("rate limit exceeded")
            || lower.contains("rate limit reached")
            || lower.contains("usage limit")
            || lower.contains("hit your limit")
            || lower.contains("hit the limit")
            || lower.contains("quota exceeded")
            || lower.contains("quota limit")
            || lower.contains("too many requests")
            || lower.contains("5-hour limit")
            || lower.contains("weekly limit");
        if !is_limit {
            return None;
        }

        // 1. Explicit Retry-After: <seconds>
        if let Some(secs) = extract_retry_after_secs(&lower) {
            let delay = Duration::from_secs(secs);
            return Some(RateLimitSignal {
                retry_after: Some(delay),
                reset_at_ms: (secs > 0).then(|| now_ms.saturating_add(secs.saturating_mul(1_000))),
                reason: compact_limit_reason(text),
            });
        }

        // 2. ISO-8601 / RFC3339 timestamp (e.g. 2026-12-09T23:15:00Z or +00:00 / -08:00)
        if let Some(ts_ms) = extract_iso8601_ms(text) {
            let rem_ms = ts_ms.saturating_sub(now_ms);
            return Some(RateLimitSignal {
                retry_after: Some(Duration::from_millis(rem_ms)),
                reset_at_ms: Some(ts_ms),
                reason: compact_limit_reason(text),
            });
        }

        // 3. Relative duration ("resets in 14m", "try again in 1 hour 20 minutes", "in 45s")
        if let Some(delay) = extract_relative_duration(&lower) {
            let ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
            return Some(RateLimitSignal {
                retry_after: Some(delay),
                reset_at_ms: Some(now_ms.saturating_add(ms)),
                reason: compact_limit_reason(text),
            });
        }

        // 4. Human-readable clock time ("resets 4pm", "resets at 4:15 PM", "try again at 16:30 UTC")
        if let Some(ts_ms) = extract_human_reset_time_ms(&lower, now_ms) {
            let rem_ms = ts_ms.saturating_sub(now_ms);
            return Some(RateLimitSignal {
                retry_after: Some(Duration::from_millis(rem_ms)),
                reset_at_ms: Some(ts_ms),
                reason: compact_limit_reason(text),
            });
        }

        Some(RateLimitSignal {
            retry_after: None,
            reset_at_ms: None,
            reason: compact_limit_reason(text),
        })
    }

    /// Detects explicit API `429` / rate-limit error phrases in provider output
    /// and extracts an optional `Retry-After` / reset delay hint.
    pub fn detect_rate_limit_signal(text: &str) -> Option<Duration> {
        let signal = Self::parse_rate_limit_signal(text, now_unix_ms())?;
        Some(signal.retry_after.unwrap_or(Duration::ZERO))
    }
}

fn compact_limit_reason(raw: &str) -> String {
    let cleaned: String = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    cleaned.chars().take(180).collect()
}

fn extract_retry_after_secs(lower: &str) -> Option<u64> {
    lower.split("retry-after").nth(1).and_then(|tail| {
        let cleaned = tail.trim_start_matches([':', '=', ' ']);
        let digits: String = cleaned.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse::<u64>().ok()
    })
}

fn extract_relative_duration(lower: &str) -> Option<Duration> {
    let markers = [
        "resets in ",
        "try again in ",
        "retry in ",
        "wait ",
        "available in ",
    ];
    let tail = markers.iter().find_map(|m| lower.split(m).nth(1))?;
    let mut total_secs: u64 = 0;
    let mut matched_any = false;
    let tokens: Vec<&str> = tail
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .take(8)
        .collect();
    let mut i = 0usize;
    while i < tokens.len() {
        let tok = tokens[i];
        // Combined token like "14m", "2h", "45s"
        let digit_len = tok.bytes().take_while(u8::is_ascii_digit).count();
        if digit_len > 0 && digit_len < tok.len() {
            if let Ok(val) = tok[..digit_len].parse::<u64>() {
                let unit = &tok[digit_len..];
                if let Some(mult) = duration_unit_secs(unit) {
                    total_secs = total_secs.saturating_add(val.saturating_mul(mult));
                    matched_any = true;
                    i += 1;
                    continue;
                }
            }
        }
        // Separate tokens like "14 minutes"
        if digit_len == tok.len() && digit_len > 0 && i + 1 < tokens.len() {
            if let Ok(val) = tok.parse::<u64>() {
                if let Some(mult) = duration_unit_secs(tokens[i + 1]) {
                    total_secs = total_secs.saturating_add(val.saturating_mul(mult));
                    matched_any = true;
                    i += 2;
                    continue;
                }
            }
        }
        if matched_any {
            break;
        }
        i += 1;
    }
    matched_any.then(|| Duration::from_secs(total_secs))
}

fn duration_unit_secs(unit: &str) -> Option<u64> {
    match unit {
        "s" | "sec" | "secs" | "second" | "seconds" => Some(1),
        "m" | "min" | "mins" | "minute" | "minutes" => Some(60),
        "h" | "hr" | "hrs" | "hour" | "hours" => Some(3_600),
        "d" | "day" | "days" => Some(86_400),
        _ => None,
    }
}

/// Parses an RFC3339 / ISO-8601 timestamp (`YYYY-MM-DDTHH:MM:SS(.fff)?(Z|±HH:MM)`)
/// embedded anywhere in `text` into Unix milliseconds.
pub fn extract_iso8601_ms(text: &str) -> Option<u64> {
    let bytes = text.as_bytes();
    if bytes.len() < 20 {
        return None;
    }
    for start in 0..=bytes.len().saturating_sub(20) {
        if bytes[start + 4] != b'-'
            || bytes[start + 7] != b'-'
            || !matches!(bytes[start + 10], b'T' | b't' | b' ')
            || bytes[start + 13] != b':'
            || bytes[start + 16] != b':'
        {
            continue;
        }
        let year: i64 = text.get(start..start + 4)?.parse().ok()?;
        let month: u32 = text.get(start + 5..start + 7)?.parse().ok()?;
        let day: u32 = text.get(start + 8..start + 10)?.parse().ok()?;
        let hour: u32 = text.get(start + 11..start + 13)?.parse().ok()?;
        let min: u32 = text.get(start + 14..start + 16)?.parse().ok()?;
        let sec: u32 = text.get(start + 17..start + 19)?.parse().ok()?;
        if !(1970..=2200).contains(&year)
            || !(1..=12).contains(&month)
            || !(1..=31).contains(&day)
            || hour > 23
            || min > 59
            || sec > 60
        {
            continue;
        }
        let mut cursor = start + 19;
        let mut frac_ms: u64 = 0;
        if bytes.get(cursor) == Some(&b'.') {
            cursor += 1;
            let frac_start = cursor;
            while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
                cursor += 1;
            }
            let frac_str = &text[frac_start..cursor];
            if !frac_str.is_empty() {
                let mut padded = frac_str.chars().take(3).collect::<String>();
                while padded.len() < 3 {
                    padded.push('0');
                }
                frac_ms = padded.parse().unwrap_or(0);
            }
        }
        let tz_offset_secs: i64 = match bytes.get(cursor).copied() {
            Some(b'Z' | b'z') => 0,
            Some(sign @ (b'+' | b'-')) => {
                let tz_h: i64 = text.get(cursor + 1..cursor + 3)?.parse().ok()?;
                let (tz_m_start, valid) = if bytes.get(cursor + 3) == Some(&b':') {
                    (cursor + 4, true)
                } else {
                    (cursor + 3, true)
                };
                if !valid {
                    continue;
                }
                let tz_m: i64 = text.get(tz_m_start..tz_m_start + 2)?.parse().ok()?;
                let total = tz_h * 3600 + tz_m * 60;
                if sign == b'+' {
                    total
                } else {
                    -total
                }
            }
            _ => continue,
        };
        let days = days_from_civil(year, month, day);
        let secs = days * 86_400 + i64::from(hour) * 3_600 + i64::from(min) * 60 + i64::from(sec)
            - tz_offset_secs;
        if secs >= 0 {
            return Some((secs as u64).saturating_mul(1_000).saturating_add(frac_ms));
        }
    }
    None
}

/// Howard Hinnant's civil-from-days inverse: days since 1970-01-01.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parses human-readable clock reset times such as `resets 4pm`, `resets at 4:15 PM`,
/// `try again at 16:30 UTC` relative to `now_ms`.
fn extract_human_reset_time_ms(lower: &str, now_ms: u64) -> Option<u64> {
    let markers = ["resets at ", "resets ", "try again at ", "available at "];
    let tail = markers.iter().find_map(|m| lower.split(m).nth(1))?;
    let trimmed = tail.trim_start();
    // Parse H(:MM)? followed by optional space + am/pm
    let mut chars = trimmed.chars().peekable();
    let mut h_str = String::new();
    while let Some(&c) = chars.peek() {
        if c.is_ascii_digit() && h_str.len() < 2 {
            h_str.push(c);
            chars.next();
        } else {
            break;
        }
    }
    if h_str.is_empty() {
        return None;
    }
    let mut hour: u32 = h_str.parse().ok()?;
    let mut minute: u32 = 0;
    if chars.peek() == Some(&':') {
        chars.next();
        let mut m_str = String::new();
        while let Some(&c) = chars.peek() {
            if c.is_ascii_digit() && m_str.len() < 2 {
                m_str.push(c);
                chars.next();
            } else {
                break;
            }
        }
        if m_str.len() != 2 {
            return None;
        }
        minute = m_str.parse().ok()?;
    }
    let rest: String = chars.take(12).collect();
    let rest_trimmed = rest.trim_start();
    let has_am = rest_trimmed.starts_with("am");
    let has_pm = rest_trimmed.starts_with("pm");
    if has_am || has_pm {
        if hour == 0 || hour > 12 || minute > 59 {
            return None;
        }
        if has_am && hour == 12 {
            hour = 0;
        } else if has_pm && hour < 12 {
            hour += 12;
        }
    } else if hour > 23 || minute > 59 || !trimmed.contains(':') {
        // Require either am/pm or HH:MM to avoid matching stray numbers.
        return None;
    }

    let now_secs = now_ms / 1_000;
    let day_start_secs = now_secs - (now_secs % 86_400);
    let mut target_secs = day_start_secs + u64::from(hour) * 3_600 + u64::from(minute) * 60;
    if target_secs <= now_secs {
        target_secs += 86_400;
    }
    Some(target_secs.saturating_mul(1_000))
}

#[cfg(feature = "gui")]
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RateGovernorNotice {
    pub session_id: String,
    pub provider: String,
    pub kind: RecoverySessionKind,
    pub level: String,
    pub message: String,
}

#[cfg(feature = "gui")]
fn dispatch_recovery_item(app: tauri::AppHandle, item: QueuedRecovery) {
    use tauri::{Emitter as _, Manager as _};
    let run = move || {
        let outcome = match item.kind {
            RecoverySessionKind::Mavi => app
                .state::<crate::mavi::MaviState>()
                .resume_rate_limited(&item.session_id),
            RecoverySessionKind::Terminal => {
                crate::terminal::orchestrate::resume_rate_limited_terminal(
                    &app.state::<crate::terminal::TerminalSessions>(),
                    &item.session_id,
                    &item.provider,
                )
            }
        };
        let permanently_failed =
            RateGovernor::shared().mark_recovery_outcome(&item.session_id, outcome.clone());
        match outcome {
            Ok(()) => {
                let _ = app.emit(
                    "rate-governor:notice",
                    RateGovernorNotice {
                        session_id: item.session_id,
                        provider: item.provider.clone(),
                        kind: item.kind,
                        level: "info".into(),
                        message: format!("Resumed {} ({})", item.label, item.provider),
                    },
                );
            }
            Err(err) => {
                if permanently_failed {
                    if item.kind == RecoverySessionKind::Mavi {
                        app.state::<crate::mavi::MaviState>()
                            .notify_rate_limit_failed(&item.session_id, &err);
                    }
                    let _ = app.emit(
                        "rate-governor:notice",
                        RateGovernorNotice {
                            session_id: item.session_id,
                            provider: item.provider,
                            kind: item.kind,
                            level: "error".into(),
                            message: format!("Recovery failed for {}: {}", item.label, err),
                        },
                    );
                } else {
                    let _ = app.emit(
                        "rate-governor:notice",
                        RateGovernorNotice {
                            session_id: item.session_id,
                            provider: item.provider,
                            kind: item.kind,
                            level: "warning".into(),
                            message: format!("Deferred resume for {}: {}", item.label, err),
                        },
                    );
                }
            }
        }
    };
    if let Err(err) =
        crate::supervisor::spawn_one_of_many("rate-governor-resume", "rate_governor", run)
    {
        log::warn!(target: "rate_governor", "failed to spawn recovery worker: {err}");
    }
}

/// Installs the Tauri IPC snapshot broadcaster and background staggered recovery
/// dispatcher on the shared [`RateGovernor`]. Idempotent.
#[cfg(feature = "gui")]
pub fn attach_tauri_recovery(app: tauri::AppHandle) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use tauri::Emitter as _;

    static ATTACHED: AtomicBool = AtomicBool::new(false);
    if ATTACHED.swap(true, Ordering::SeqCst) {
        return;
    }

    let emit_app = app.clone();
    RateGovernor::shared().set_snapshot_listener(move |snapshot| {
        let _ = emit_app.emit("rate-governor:snapshot", &snapshot);
    });

    if let Err(err) =
        crate::supervisor::spawn_once("rate-governor-recovery", "rate_governor", move || loop {
            RateGovernor::shared().wait_for_next_recovery(Duration::from_secs(5));
            let due = RateGovernor::shared().take_due_recoveries(now_unix_ms());
            for item in due {
                dispatch_recovery_item(app.clone(), item);
            }
        })
    {
        log::warn!(
            target: "rate_governor",
            "could not start rate governor recovery dispatcher: {err}"
        );
    }
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_rate_governor_snapshot() -> RateGovernorSnapshot {
    RateGovernor::shared().recovery_snapshot()
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_rate_governor_resume_now(
    app: tauri::AppHandle,
    session_id: String,
) -> Result<RateGovernorSnapshot, String> {
    if let Some(item) = RateGovernor::shared().trigger_resume_now(&session_id) {
        dispatch_recovery_item(app, item);
    }
    Ok(RateGovernor::shared().recovery_snapshot())
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_rate_governor_skip_session(session_id: String) -> RateGovernorSnapshot {
    RateGovernor::shared().remove_session(&session_id);
    RateGovernor::shared().recovery_snapshot()
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_rate_governor_set_session_auto_resume(
    session_id: String,
    enabled: bool,
) -> RateGovernorSnapshot {
    RateGovernor::shared().set_session_auto_resume(&session_id, enabled);
    RateGovernor::shared().recovery_snapshot()
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_rate_governor_set_provider_auto_resume(
    provider: String,
    enabled: bool,
) -> RateGovernorSnapshot {
    RateGovernor::shared().set_provider_auto_resume(&provider, enabled);
    RateGovernor::shared().recovery_snapshot()
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_rate_governor_reorder_session(
    session_id: String,
    target_index: usize,
) -> RateGovernorSnapshot {
    RateGovernor::shared().reorder_session(&session_id, target_index);
    RateGovernor::shared().recovery_snapshot()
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
    fn parses_iso_relative_and_human_readable_usage_limit_signals() {
        // 2026-12-09T15:00:00Z
        let now_ms = extract_iso8601_ms("2026-12-09T15:00:00Z").unwrap();

        let iso = RateGovernor::parse_rate_limit_signal(
            "You've hit your usage limit. Resets at 2026-12-09T16:15:00Z.",
            now_ms,
        )
        .expect("iso signal");
        assert_eq!(iso.reset_at_ms, Some(now_ms + 75 * 60 * 1_000));

        let offset = RateGovernor::parse_rate_limit_signal(
            "Quota exceeded until 2026-12-09T08:30:00-08:00",
            now_ms,
        )
        .expect("offset iso signal");
        assert_eq!(offset.reset_at_ms, Some(now_ms + 90 * 60 * 1_000));

        let rel = RateGovernor::parse_rate_limit_signal(
            "Claude usage limit reached — resets in 14m 30s",
            now_ms,
        )
        .expect("relative signal");
        assert_eq!(rel.retry_after, Some(Duration::from_secs(14 * 60 + 30)));
        assert_eq!(rel.reset_at_ms, Some(now_ms + (14 * 60 + 30) * 1_000));

        let human = RateGovernor::parse_rate_limit_signal(
            "You've hit your limit · resets 4:15 PM (UTC)",
            now_ms,
        )
        .expect("human signal");
        assert_eq!(human.reset_at_ms, Some(now_ms + 75 * 60 * 1_000));
    }

    #[test]
    fn quota_reset_window_and_staggered_waitlist_lifecycle() {
        let gov = RateGovernor::new(RateGovernorConfig::default().with_provider_cap("claude", 2));
        let future = now_unix_ms() + 60_000;
        gov.record_quota_reset("claude", future, Some("Claude 5-hour limit".into()));

        // Acquire respects wall-clock quota reset window.
        let wait = gov.try_acquire("claude").unwrap_err();
        assert!(matches!(
            wait.reason,
            RateWaitReason::QuotaResetWindow { .. }
        ));
        assert!(gov.backoff_remaining("claude").is_some());

        // Enqueue 3 sessions -> staggered jitter increases across slots.
        let q1 = gov.enqueue_recovery(EnqueueRecoveryRequest {
            session_id: "mavi-1".into(),
            provider: "claude".into(),
            kind: RecoverySessionKind::Mavi,
            label: "Refactor auth".into(),
            subtitle: Some("GitPulse".into()),
            reset_at_ms: Some(future),
            prompt_idle: true,
            reason: None,
        });
        let q2 = gov.enqueue_recovery(EnqueueRecoveryRequest {
            session_id: "mavi-2".into(),
            provider: "claude".into(),
            kind: RecoverySessionKind::Mavi,
            label: "Migrate DB".into(),
            subtitle: None,
            reset_at_ms: None,
            prompt_idle: true,
            reason: None,
        });
        let q3 = gov.enqueue_recovery(EnqueueRecoveryRequest {
            session_id: "term-3".into(),
            provider: "claude".into(),
            kind: RecoverySessionKind::Terminal,
            label: "claude-cli".into(),
            subtitle: Some("feature/auth".into()),
            reset_at_ms: None,
            prompt_idle: true,
            reason: None,
        });
        assert_eq!(q1.jitter_ms, 0);
        assert!(q2.jitter_ms > 0);
        assert!(q3.jitter_ms > q2.jitter_ms);
        assert!(gov.is_session_queued("mavi-1"));

        // Prioritize term-3 to front.
        assert!(gov.prioritize_session("term-3"));
        let snap = gov.recovery_snapshot();
        assert_eq!(snap.providers[0].queued[0].session_id, "term-3");
        assert_eq!(snap.providers[0].queued[0].jitter_ms, 0);

        // Pause all prevents due recovery release.
        gov.set_provider_auto_resume("claude", false);
        assert!(gov.take_due_recoveries(future + 120_000).is_empty());

        // Resume all + cap=2 releases at most 2 due sessions at once.
        gov.set_provider_auto_resume("claude", true);
        let due = gov.take_due_recoveries(future + 120_000);
        assert_eq!(due.len(), 2);
        assert_eq!(due[0].session_id, "term-3");
        assert_eq!(due[1].session_id, "mavi-1");

        // Success removes session from waitlist.
        assert!(!gov.mark_recovery_outcome("term-3", Ok(())));
        assert!(!gov.is_session_queued("term-3"));

        // Repeated failures hit retry cap and transition to Failed.
        assert!(!gov.mark_recovery_outcome("mavi-1", Err("err1".into())));
        assert!(!gov.mark_recovery_outcome("mavi-1", Err("err2".into())));
        assert!(gov.mark_recovery_outcome("mavi-1", Err("err3".into())));
        assert!(!gov.is_session_queued("mavi-1"));

        // Stopping/removing clears immediately.
        assert!(gov.remove_session("mavi-2"));
        assert!(!gov.is_session_queued("mavi-2"));
    }
}
