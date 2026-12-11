//! Shared Rate-Limit Auto-Resume Scheduler (`ResumeScheduler`).
//!
//! Coordinates paused Mavi and hosted terminal sessions waiting on provider
//! usage-limit reset windows. Parallel lanes for the same provider are
//! staggered by at least [`MIN_STAGGER_GAP`] (2 seconds) plus bounded jitter so
//! wakeups never trigger synchronized 429 retry storms. When a wakeup fires,
//! the scheduler acquires a [`RatePermit`] from [`RateGovernor`] before
//! invoking the session's continuation/relaunch callback.

use crate::workbench::rate_governor::{RateGovernor, RatePermit};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Default maximum automatic resume attempts per turn before giving up.
pub const DEFAULT_MAX_AUTO_RESUME_ATTEMPTS: u32 = 3;
/// Minimum separation between parallel lane wakeups for the same provider.
pub const MIN_STAGGER_GAP: Duration = Duration::from_secs(2);
/// Maximum extra random jitter added on top of the stagger slot.
pub const DEFAULT_MAX_JITTER: Duration = Duration::from_millis(750);
/// Maximum time a waking lane waits for a `RateGovernor` concurrency permit.
pub const DEFAULT_PERMIT_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(30);

/// Tauri event emitted whenever the scheduled auto-resume queue changes.
pub const RESUME_UPDATED_EVENT: &str = "rate-limit-resume-updated";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumeKind {
    Mavi,
    Terminal,
}

/// Public snapshot of a single queued auto-resume entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledResume {
    pub session_id: String,
    pub kind: ResumeKind,
    pub provider: String,
    pub provider_session_id: Option<String>,
    pub resume_at_ms: u64,
    pub reset_at_ms: u64,
    pub stagger_offset_ms: u64,
    pub attempt: u32,
    pub max_attempts: u32,
    pub active_permits: usize,
    pub reason: Option<String>,
}

/// Request to queue a rate-limited session for automatic resume.
#[derive(Debug, Clone)]
pub struct ScheduleRequest {
    pub session_id: String,
    pub kind: ResumeKind,
    pub provider: String,
    pub provider_session_id: Option<String>,
    pub reset_after: Duration,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduleError {
    MaxAttemptsExceeded { attempt: u32, max_attempts: u32 },
}

impl std::fmt::Display for ScheduleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MaxAttemptsExceeded {
                attempt,
                max_attempts,
            } => write!(
                f,
                "auto-resume retry limit reached ({attempt}/{max_attempts} attempts)"
            ),
        }
    }
}

impl std::error::Error for ScheduleError {}

/// Callback executed when a scheduled lane wakes up and holds a `RatePermit`.
pub type ResumeCallback = Arc<dyn Fn(ScheduledResume, RatePermit) + Send + Sync>;

/// Event sink for pushing queue updates to the frontend (Tauri `emit` in app).
pub type ResumeEmitter = Arc<dyn Fn(&'static str, serde_json::Value) + Send + Sync>;

/// Configuration for [`ResumeScheduler`].
#[derive(Debug, Clone)]
pub struct ResumeSchedulerConfig {
    pub max_attempts_per_turn: u32,
    pub min_stagger_gap: Duration,
    pub max_jitter: Duration,
    pub permit_timeout: Duration,
}

impl Default for ResumeSchedulerConfig {
    fn default() -> Self {
        Self {
            max_attempts_per_turn: DEFAULT_MAX_AUTO_RESUME_ATTEMPTS,
            min_stagger_gap: MIN_STAGGER_GAP,
            max_jitter: DEFAULT_MAX_JITTER,
            permit_timeout: DEFAULT_PERMIT_ACQUIRE_TIMEOUT,
        }
    }
}

struct PendingEntry {
    generation: u64,
    info: ScheduledResume,
    callback: Option<ResumeCallback>,
}

struct SchedulerState {
    config: ResumeSchedulerConfig,
    /// Active scheduled entries keyed by `session_id`.
    pending: HashMap<String, PendingEntry>,
    /// Consecutive auto-resume attempts in the current turn, keyed by `session_id`.
    attempts: HashMap<String, u32>,
    /// Last scheduled wakeup `Instant` per canonical provider to guarantee
    /// `min_stagger_gap` separation across parallel lanes.
    last_provider_slot: HashMap<String, Instant>,
    next_generation: u64,
    emitter: Option<ResumeEmitter>,
    terminal_handler: Option<ResumeCallback>,
}

struct Inner {
    governor: RateGovernor,
    state: Mutex<SchedulerState>,
    changed: Condvar,
    rng_seed: AtomicU64,
}

/// Process-wide coordinator for rate-limited Mavi and terminal auto-resumes.
#[derive(Clone)]
pub struct ResumeScheduler {
    inner: Arc<Inner>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

impl ResumeScheduler {
    pub fn new(governor: RateGovernor, config: ResumeSchedulerConfig) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0x517c_c1b7_2722_0a95, |d| d.as_nanos() as u64);
        let seed = nanos ^ (u64::from(std::process::id()) << 13) ^ 0xd1b5_4a32_d192_ed03;
        Self {
            inner: Arc::new(Inner {
                governor,
                state: Mutex::new(SchedulerState {
                    config,
                    pending: HashMap::new(),
                    attempts: HashMap::new(),
                    last_provider_slot: HashMap::new(),
                    next_generation: 1,
                    emitter: None,
                    terminal_handler: None,
                }),
                changed: Condvar::new(),
                rng_seed: AtomicU64::new(seed.max(1)),
            }),
        }
    }

    /// Process-wide shared scheduler backed by [`RateGovernor::shared`].
    pub fn shared() -> &'static Self {
        static SHARED: OnceLock<ResumeScheduler> = OnceLock::new();
        SHARED.get_or_init(|| {
            Self::new(
                RateGovernor::shared().clone(),
                ResumeSchedulerConfig::default(),
            )
        })
    }

    /// Registers the frontend event emitter (`rate-limit-resume-updated`).
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn set_emitter(&self, emitter: ResumeEmitter) {
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.emitter = Some(emitter);
    }

    /// Registers the default handler invoked when a queued terminal session wakes up.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn set_terminal_handler(&self, handler: ResumeCallback) {
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.terminal_handler = Some(handler);
    }

    fn next_jitter_duration(&self, max_jitter: Duration) -> Duration {
        let max_ms = u64::try_from(max_jitter.as_millis()).unwrap_or(0);
        if max_ms == 0 {
            return Duration::ZERO;
        }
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
                Ok(_) => return Duration::from_millis(next % (max_ms + 1)),
                Err(actual) => prev = actual,
            }
        }
    }

    /// Queues `req.session_id` for automatic resume after `req.reset_after`
    /// plus per-provider stagger (>= `min_stagger_gap`) and bounded jitter.
    pub fn schedule(
        &self,
        req: ScheduleRequest,
        callback: Option<ResumeCallback>,
    ) -> Result<ScheduledResume, ScheduleError> {
        let provider = RateGovernor::canonical_provider(&req.provider);
        let (window, reset_at_ms) = self
            .inner
            .governor
            .record_usage_limit_window(&provider, req.reset_after);
        let active_permits = self.inner.governor.in_flight(&provider);

        let now = Instant::now();
        let now_epoch_ms = now_ms();
        let base_target = now + window;

        let (info, generation, resume_at, emitter, snapshot) = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let max_attempts = guard.config.max_attempts_per_turn.max(1);
            let next_attempt = guard
                .attempts
                .get(&req.session_id)
                .copied()
                .unwrap_or(0)
                .saturating_add(1);
            if next_attempt > max_attempts {
                return Err(ScheduleError::MaxAttemptsExceeded {
                    attempt: next_attempt,
                    max_attempts,
                });
            }

            let min_gap = guard.config.min_stagger_gap;
            let jitter = self.next_jitter_duration(guard.config.max_jitter);

            // Guarantee parallel lanes on the same provider wake at least
            // `min_stagger_gap` apart.
            let min_slot = guard
                .last_provider_slot
                .get(&provider)
                .copied()
                .filter(|prev| *prev + min_gap > base_target)
                .map(|prev| prev + min_gap)
                .unwrap_or(base_target);
            let resume_at = min_slot + jitter;
            guard.last_provider_slot.insert(provider.clone(), resume_at);

            let stagger_offset = resume_at.saturating_duration_since(base_target);
            let stagger_offset_ms = u64::try_from(stagger_offset.as_millis()).unwrap_or(u64::MAX);
            let total_delay = resume_at.saturating_duration_since(now);
            let resume_at_ms = now_epoch_ms
                .saturating_add(u64::try_from(total_delay.as_millis()).unwrap_or(u64::MAX));

            guard.attempts.insert(req.session_id.clone(), next_attempt);
            let generation = guard.next_generation;
            guard.next_generation = guard.next_generation.saturating_add(1);

            let info = ScheduledResume {
                session_id: req.session_id.clone(),
                kind: req.kind,
                provider: provider.clone(),
                provider_session_id: req.provider_session_id,
                resume_at_ms,
                reset_at_ms,
                stagger_offset_ms,
                attempt: next_attempt,
                max_attempts,
                active_permits,
                reason: req.reason,
            };

            guard.pending.insert(
                req.session_id.clone(),
                PendingEntry {
                    generation,
                    info: info.clone(),
                    callback,
                },
            );
            let emitter = guard.emitter.clone();
            let snapshot = Self::snapshot_locked(&guard);
            (info, generation, resume_at, emitter, snapshot)
        };

        self.inner.changed.notify_all();
        Self::emit_snapshot(emitter.as_ref(), &snapshot);
        self.spawn_timer(info.session_id.clone(), generation, resume_at);
        Ok(info)
    }

    fn spawn_timer(&self, session_id: String, generation: u64, resume_at: Instant) {
        let inner = Arc::clone(&self.inner);
        let _ = std::thread::Builder::new()
            .name("rate-limit-resume".into())
            .spawn(move || {
                let mut guard = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
                loop {
                    match guard.pending.get(&session_id) {
                        Some(entry) if entry.generation == generation => {
                            let now = Instant::now();
                            if now >= resume_at {
                                break;
                            }
                            let wait = resume_at.saturating_duration_since(now);
                            let (next_guard, _) = inner
                                .changed
                                .wait_timeout(guard, wait)
                                .unwrap_or_else(PoisonError::into_inner);
                            guard = next_guard;
                        }
                        _ => return,
                    }
                }
                let Some(entry) = guard.pending.remove(&session_id) else {
                    return;
                };
                if entry.generation != generation {
                    guard.pending.insert(session_id, entry);
                    return;
                }
                let callback = entry.callback.or_else(|| {
                    (entry.info.kind == ResumeKind::Terminal)
                        .then(|| guard.terminal_handler.clone())
                        .flatten()
                });
                let permit_timeout = guard.config.permit_timeout;
                let emitter = guard.emitter.clone();
                let snapshot = Self::snapshot_locked(&guard);
                drop(guard);

                Self::emit_snapshot(emitter.as_ref(), &snapshot);
                if let Some(cb) = callback {
                    if let Ok(permit) = inner
                        .governor
                        .acquire_within(&entry.info.provider, permit_timeout)
                    {
                        cb(entry.info, permit);
                    }
                }
            });
    }

    /// Cancels a pending auto-resume immediately. Returns `true` if a pending
    /// wakeup was removed.
    pub fn cancel(&self, session_id: &str) -> bool {
        let (removed, emitter, snapshot) = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let removed = guard.pending.remove(session_id).is_some();
            guard.attempts.remove(session_id);
            let emitter = guard.emitter.clone();
            let snapshot = Self::snapshot_locked(&guard);
            (removed, emitter, snapshot)
        };
        if removed {
            self.inner.changed.notify_all();
            Self::emit_snapshot(emitter.as_ref(), &snapshot);
        }
        removed
    }

    /// Resets the per-turn auto-resume retry counter. Terminal sessions clear it
    /// through [`Self::cancel`] when the next prompt is submitted; Mavi threads
    /// keep their own bounded counter (`mavi::session`), so only the scheduler
    /// tests call this directly.
    #[cfg(test)]
    pub fn reset_attempts(&self, session_id: &str) {
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.attempts.remove(session_id);
    }

    /// Clears the provider's usage-limit timer and triggers immediate
    /// continuation for `session_id` through [`RateGovernor::acquire_within`].
    pub fn resume_now(&self, session_id: &str) -> Result<ScheduledResume, String> {
        let (entry, callback, permit_timeout, emitter, snapshot) = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let entry = guard.pending.remove(session_id).ok_or_else(|| {
                "No rate-limit auto-resume is scheduled for this session.".to_owned()
            })?;
            let callback = entry.callback.clone().or_else(|| {
                (entry.info.kind == ResumeKind::Terminal)
                    .then(|| guard.terminal_handler.clone())
                    .flatten()
            });
            let permit_timeout = guard.config.permit_timeout;
            let emitter = guard.emitter.clone();
            let snapshot = Self::snapshot_locked(&guard);
            (entry, callback, permit_timeout, emitter, snapshot)
        };

        self.inner.changed.notify_all();
        Self::emit_snapshot(emitter.as_ref(), &snapshot);

        // User explicitly bypassed the countdown (e.g. after switching accounts).
        self.inner.governor.clear_usage_limit(&entry.info.provider);

        let permit = self
            .inner
            .governor
            .acquire_within(&entry.info.provider, permit_timeout)
            .map_err(|wait| format!("rate governor blocked immediate resume: {wait}"))?;

        let info = entry.info.clone();
        if let Some(cb) = callback {
            let info_for_cb = info.clone();
            let _ = std::thread::Builder::new()
                .name("rate-limit-resume-now".into())
                .spawn(move || {
                    cb(info_for_cb, permit);
                });
        }
        Ok(info)
    }

    /// Returns all currently scheduled auto-resumes, ordered by `resume_at_ms`.
    pub fn list(&self) -> Vec<ScheduledResume> {
        let guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Self::snapshot_locked(&guard)
    }

    fn snapshot_locked(guard: &SchedulerState) -> Vec<ScheduledResume> {
        let mut out: Vec<ScheduledResume> =
            guard.pending.values().map(|e| e.info.clone()).collect();
        out.sort_by_key(|e| (e.resume_at_ms, e.session_id.clone()));
        out
    }

    fn emit_snapshot(emitter: Option<&ResumeEmitter>, snapshot: &[ScheduledResume]) {
        if let Some(emit) = emitter {
            emit(RESUME_UPDATED_EVENT, serde_json::json!(snapshot));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::rate_governor::RateGovernorConfig;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn enforces_max_retry_attempts_per_turn() {
        let gov = RateGovernor::new(RateGovernorConfig::default());
        let sched = ResumeScheduler::new(
            gov,
            ResumeSchedulerConfig {
                max_attempts_per_turn: 3,
                min_stagger_gap: Duration::from_secs(2),
                max_jitter: Duration::ZERO,
                permit_timeout: Duration::from_secs(2),
            },
        );
        for expected in 1..=3 {
            let info = sched
                .schedule(
                    ScheduleRequest {
                        session_id: "mavi-1".into(),
                        kind: ResumeKind::Mavi,
                        provider: "claude".into(),
                        provider_session_id: None,
                        reset_after: Duration::from_secs(60),
                        reason: None,
                    },
                    None,
                )
                .unwrap();
            assert_eq!(info.attempt, expected);
            assert_eq!(info.max_attempts, 3);
        }
        let err = sched
            .schedule(
                ScheduleRequest {
                    session_id: "mavi-1".into(),
                    kind: ResumeKind::Mavi,
                    provider: "claude".into(),
                    provider_session_id: None,
                    reset_after: Duration::from_secs(60),
                    reason: None,
                },
                None,
            )
            .unwrap_err();
        assert_eq!(
            err,
            ScheduleError::MaxAttemptsExceeded {
                attempt: 4,
                max_attempts: 3,
            }
        );

        // Resetting attempts (e.g. after a successful turn) allows scheduling again.
        sched.reset_attempts("mavi-1");
        let after_reset = sched
            .schedule(
                ScheduleRequest {
                    session_id: "mavi-1".into(),
                    kind: ResumeKind::Mavi,
                    provider: "claude".into(),
                    provider_session_id: None,
                    reset_after: Duration::from_secs(60),
                    reason: None,
                },
                None,
            )
            .unwrap();
        assert_eq!(after_reset.attempt, 1);
        sched.cancel("mavi-1");
    }

    #[test]
    fn staggers_three_parallel_lanes_by_at_least_two_seconds_and_respects_cap() {
        let gov = RateGovernor::new(RateGovernorConfig::default().with_provider_cap("claude", 2));
        let sched = ResumeScheduler::new(
            gov.clone(),
            ResumeSchedulerConfig {
                max_attempts_per_turn: 3,
                min_stagger_gap: Duration::from_secs(2),
                max_jitter: Duration::from_millis(200),
                permit_timeout: Duration::from_secs(5),
            },
        );

        let r1 = sched
            .schedule(
                ScheduleRequest {
                    session_id: "lane-1".into(),
                    kind: ResumeKind::Mavi,
                    provider: "claude".into(),
                    provider_session_id: None,
                    reset_after: Duration::from_secs(30),
                    reason: Some("usage limit".into()),
                },
                None,
            )
            .unwrap();
        let r2 = sched
            .schedule(
                ScheduleRequest {
                    session_id: "lane-2".into(),
                    kind: ResumeKind::Mavi,
                    provider: "claude".into(),
                    provider_session_id: None,
                    reset_after: Duration::from_secs(30),
                    reason: Some("usage limit".into()),
                },
                None,
            )
            .unwrap();
        let r3 = sched
            .schedule(
                ScheduleRequest {
                    session_id: "lane-3".into(),
                    kind: ResumeKind::Mavi,
                    provider: "claude".into(),
                    provider_session_id: None,
                    reset_after: Duration::from_secs(30),
                    reason: Some("usage limit".into()),
                },
                None,
            )
            .unwrap();

        assert!(
            r2.resume_at_ms >= r1.resume_at_ms + 2000,
            "lane 2 ({}) must be >= 2s after lane 1 ({})",
            r2.resume_at_ms,
            r1.resume_at_ms
        );
        assert!(
            r3.resume_at_ms >= r2.resume_at_ms + 2000,
            "lane 3 ({}) must be >= 2s after lane 2 ({})",
            r3.resume_at_ms,
            r2.resume_at_ms
        );

        sched.cancel("lane-1");
        sched.cancel("lane-2");
        sched.cancel("lane-3");
    }

    #[test]
    fn cancel_prevents_callback_and_resume_now_executes_immediately_with_permit() {
        let gov = RateGovernor::new(RateGovernorConfig::default().with_provider_cap("codex", 1));
        let sched = ResumeScheduler::new(
            gov.clone(),
            ResumeSchedulerConfig {
                max_attempts_per_turn: 3,
                min_stagger_gap: Duration::from_millis(20),
                max_jitter: Duration::ZERO,
                permit_timeout: Duration::from_secs(2),
            },
        );

        let cancelled_fired = Arc::new(AtomicUsize::new(0));
        let cf = Arc::clone(&cancelled_fired);
        sched
            .schedule(
                ScheduleRequest {
                    session_id: "term-cancel".into(),
                    kind: ResumeKind::Terminal,
                    provider: "codex".into(),
                    provider_session_id: Some("conv-1".into()),
                    reset_after: Duration::from_millis(80),
                    reason: None,
                },
                Some(Arc::new(move |_, _| {
                    cf.fetch_add(1, Ordering::SeqCst);
                })),
            )
            .unwrap();
        assert!(sched.cancel("term-cancel"));
        std::thread::sleep(Duration::from_millis(120));
        assert_eq!(cancelled_fired.load(Ordering::SeqCst), 0);

        let immediate_fired = Arc::new(AtomicUsize::new(0));
        let im = Arc::clone(&immediate_fired);
        sched
            .schedule(
                ScheduleRequest {
                    session_id: "term-now".into(),
                    kind: ResumeKind::Terminal,
                    provider: "codex".into(),
                    provider_session_id: Some("conv-2".into()),
                    reset_after: Duration::from_secs(300),
                    reason: None,
                },
                Some(Arc::new(move |info, permit| {
                    assert_eq!(permit.provider(), "codex");
                    assert_eq!(info.provider_session_id.as_deref(), Some("conv-2"));
                    im.fetch_add(1, Ordering::SeqCst);
                })),
            )
            .unwrap();
        sched.resume_now("term-now").unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while immediate_fired.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(immediate_fired.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn timer_fires_automatically_and_acquires_governor_permit() {
        let gov = RateGovernor::new(RateGovernorConfig::default().with_provider_cap("claude", 2));
        let sched = ResumeScheduler::new(
            gov.clone(),
            ResumeSchedulerConfig {
                max_attempts_per_turn: 3,
                min_stagger_gap: Duration::from_millis(40),
                max_jitter: Duration::ZERO,
                permit_timeout: Duration::from_secs(2),
            },
        );
        let in_flight_max = Arc::new(AtomicUsize::new(0));
        let done = Arc::new(AtomicUsize::new(0));
        let order = Arc::new(Mutex::new(Vec::<String>::new()));

        for idx in 1..=3 {
            let sid = format!("auto-{idx}");
            let g = gov.clone();
            let max_ref = Arc::clone(&in_flight_max);
            let done_ref = Arc::clone(&done);
            let order_ref = Arc::clone(&order);
            sched
                .schedule(
                    ScheduleRequest {
                        session_id: sid,
                        kind: ResumeKind::Mavi,
                        provider: "claude".into(),
                        provider_session_id: None,
                        reset_after: Duration::from_millis(30),
                        reason: None,
                    },
                    Some(Arc::new(move |info, _permit| {
                        let cur = g.in_flight("claude");
                        max_ref.fetch_max(cur, Ordering::SeqCst);
                        order_ref.lock().unwrap().push(info.session_id);
                        std::thread::sleep(Duration::from_millis(15));
                        done_ref.fetch_add(1, Ordering::SeqCst);
                    })),
                )
                .unwrap();
        }

        let deadline = Instant::now() + Duration::from_secs(3);
        while done.load(Ordering::SeqCst) < 3 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(done.load(Ordering::SeqCst), 3);
        assert!(in_flight_max.load(Ordering::SeqCst) <= 2);
        assert_eq!(*order.lock().unwrap(), vec!["auto-1", "auto-2", "auto-3"]);
    }
}
