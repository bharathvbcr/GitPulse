//! Stability-gated exponential respawn backoff for terminal host recovery.
//!
//! Eliminates fork storms from broken shell rc files (`.zshrc` syntax error,
//! missing login shell, etc.) by escalating the wait across consecutive rapid
//! exits (`1.5s -> 3s -> 6s -> 12s -> 30s -> 60s`) and resetting the failure
//! count ONLY once a replacement shell stays alive for at least
//! [`STABILITY_WINDOW`] (10 seconds).

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Exponential respawn backoff steps, clamped at 60 seconds.
pub const BACKOFF_STEPS: [Duration; 6] = [
    Duration::from_millis(1_500),
    Duration::from_secs(3),
    Duration::from_secs(6),
    Duration::from_secs(12),
    Duration::from_secs(30),
    Duration::from_secs(60),
];

/// Minimum uptime a replacement shell must sustain before the consecutive
/// failure counter resets.
pub const STABILITY_WINDOW: Duration = Duration::from_secs(10);

/// Maximum distinct session keys tracked by [`RecoveryTracker`].
const MAX_TRACKED_KEYS: usize = 256;

/// Outcome computed when a session exits unexpectedly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecoveryDecision {
    pub delay: Duration,
    pub consecutive_failures: u32,
    pub next_allowed_at: Instant,
    pub was_stable: bool,
}

/// Pure per-session stability-gated exponential backoff state machine.
#[derive(Debug, Clone, Default)]
pub struct RecoveryBackoff {
    consecutive_failures: u32,
    last_spawn_at: Option<Instant>,
    next_allowed_at: Option<Instant>,
}

impl RecoveryBackoff {
    pub fn new() -> Self {
        Self::default()
    }

    /// Maps a 1-based consecutive failure count to its backoff duration.
    pub fn delay_for_failures(consecutive_failures: u32) -> Duration {
        if consecutive_failures == 0 {
            return Duration::ZERO;
        }
        let idx = (consecutive_failures as usize)
            .saturating_sub(1)
            .min(BACKOFF_STEPS.len() - 1);
        BACKOFF_STEPS[idx]
    }

    /// Records that a shell spawned at `now`.
    pub fn record_spawn_at(&mut self, now: Instant) {
        self.last_spawn_at = Some(now);
        self.next_allowed_at = None;
    }

    /// Records an unexpected shell exit at `now` and returns the next respawn
    /// backoff decision. Resets the failure count only if the shell survived
    /// at least [`STABILITY_WINDOW`].
    pub fn record_exit_at(&mut self, now: Instant) -> RecoveryDecision {
        let was_stable = self
            .last_spawn_at
            .is_some_and(|spawned| now.saturating_duration_since(spawned) >= STABILITY_WINDOW);
        if was_stable {
            self.consecutive_failures = 1;
        } else {
            self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        }
        self.last_spawn_at = None;
        let delay = Self::delay_for_failures(self.consecutive_failures);
        let next_allowed_at = now + delay;
        self.next_allowed_at = Some(next_allowed_at);
        RecoveryDecision {
            delay,
            consecutive_failures: self.consecutive_failures,
            next_allowed_at,
            was_stable,
        }
    }

    /// Resets the failure count if the currently running shell has survived at
    /// least [`STABILITY_WINDOW`]. Returns `true` when stability was reached.
    pub fn mark_stable_at(&mut self, now: Instant) -> bool {
        let Some(spawned) = self.last_spawn_at else {
            return false;
        };
        if now.saturating_duration_since(spawned) < STABILITY_WINDOW {
            return false;
        }
        self.consecutive_failures = 0;
        true
    }

    /// Returns the remaining backoff delay at `now`, or `None` when respawn is
    /// permitted immediately.
    pub fn remaining_delay_at(&self, now: Instant) -> Option<Duration> {
        let deadline = self.next_allowed_at?;
        deadline
            .checked_duration_since(now)
            .filter(|d| !d.is_zero())
    }

    pub fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }

    pub fn reset(&mut self) {
        self.consecutive_failures = 0;
        self.last_spawn_at = None;
        self.next_allowed_at = None;
    }
}

#[derive(Default)]
struct TrackerInner {
    entries: HashMap<String, RecoveryBackoff>,
    order: VecDeque<String>,
}

impl TrackerInner {
    fn touch(&mut self, key: &str) -> &mut RecoveryBackoff {
        if !self.entries.contains_key(key) {
            while self.entries.len() >= MAX_TRACKED_KEYS {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                self.entries.remove(&oldest);
            }
            self.order.push_back(key.to_owned());
            self.entries.insert(key.to_owned(), RecoveryBackoff::new());
        }
        self.entries
            .get_mut(key)
            .expect("entry inserted immediately above")
    }

    fn remove(&mut self, key: &str) {
        if self.entries.remove(key).is_some() {
            self.order.retain(|existing| existing != key);
        }
    }
}

/// Thread-safe, bounded per-session recovery backoff registry owned by the
/// terminal host server.
#[derive(Default)]
pub struct RecoveryTracker {
    inner: Mutex<TrackerInner>,
}

impl RecoveryTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Checks whether `key` is currently inside a respawn backoff window.
    pub fn check_spawn(&self, key: &str) -> Result<(), Duration> {
        self.check_spawn_at(key, Instant::now())
    }

    pub fn check_spawn_at(&self, key: &str, now: Instant) -> Result<(), Duration> {
        let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = inner.entries.get(key) {
            if let Some(remaining) = entry.remaining_delay_at(now) {
                return Err(remaining);
            }
        }
        Ok(())
    }

    /// Records a successful spawn for `key`.
    pub fn record_spawn(&self, key: &str) {
        self.record_spawn_at(key, Instant::now());
    }

    pub fn record_spawn_at(&self, key: &str, now: Instant) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.touch(key).record_spawn_at(now);
    }

    /// Records an unexpected exit or failed spawn for `key`.
    pub fn record_exit(&self, key: &str) -> RecoveryDecision {
        self.record_exit_at(key, Instant::now())
    }

    pub fn record_exit_at(&self, key: &str, now: Instant) -> RecoveryDecision {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.touch(key).record_exit_at(now)
    }

    /// Clears backoff tracking for `key` (e.g. after an intentional user close).
    pub fn forget(&self, key: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_escalates_across_rapid_exits_and_caps_at_60s() {
        let mut backoff = RecoveryBackoff::new();
        let mut now = Instant::now();
        let expected = [
            Duration::from_millis(1_500),
            Duration::from_secs(3),
            Duration::from_secs(6),
            Duration::from_secs(12),
            Duration::from_secs(30),
            Duration::from_secs(60),
            Duration::from_secs(60),
        ];
        for (idx, &want) in expected.iter().enumerate() {
            backoff.record_spawn_at(now);
            now += Duration::from_millis(40);
            let decision = backoff.record_exit_at(now);
            assert!(!decision.was_stable);
            assert_eq!(decision.consecutive_failures, (idx + 1) as u32);
            assert_eq!(decision.delay, want);
            assert_eq!(backoff.remaining_delay_at(now), Some(want));
            assert_eq!(backoff.remaining_delay_at(now + want), None);
            now += want;
        }
    }

    #[test]
    fn failure_count_resets_only_after_stability_window() {
        let mut backoff = RecoveryBackoff::new();
        let t0 = Instant::now();

        // Crash 1 -> 1.5s
        backoff.record_spawn_at(t0);
        let d1 = backoff.record_exit_at(t0 + Duration::from_millis(50));
        assert_eq!(d1.delay, Duration::from_millis(1_500));

        // Survives 9.999s (< 10s) -> still unstable, escalates to 3s.
        let t1 = t0 + Duration::from_secs(2);
        backoff.record_spawn_at(t1);
        assert!(!backoff.mark_stable_at(t1 + Duration::from_millis(9_999)));
        let d2 = backoff.record_exit_at(t1 + Duration::from_millis(9_999));
        assert!(!d2.was_stable);
        assert_eq!(d2.consecutive_failures, 2);
        assert_eq!(d2.delay, Duration::from_secs(3));

        // Survives 10s (>= 10s) -> resets failure count back to step 1 (1.5s).
        let t2 = t1 + Duration::from_secs(20);
        backoff.record_spawn_at(t2);
        let d3 = backoff.record_exit_at(t2 + STABILITY_WINDOW);
        assert!(d3.was_stable);
        assert_eq!(d3.consecutive_failures, 1);
        assert_eq!(d3.delay, Duration::from_millis(1_500));
    }

    #[test]
    fn tracker_gates_rapid_respawn_for_same_session_and_forgets_on_clean_close() {
        let tracker = RecoveryTracker::new();
        let t0 = Instant::now();

        assert!(tracker.check_spawn_at("term-1-a", t0).is_ok());
        tracker.record_spawn_at("term-1-a", t0);
        let d = tracker.record_exit_at("term-1-a", t0 + Duration::from_millis(20));
        assert_eq!(d.delay, Duration::from_millis(1_500));

        // Immediate respawn of the same session is gated.
        let err = tracker
            .check_spawn_at("term-1-a", t0 + Duration::from_millis(100))
            .unwrap_err();
        assert!(err > Duration::from_secs(1));

        // Unrelated sessions are never gated.
        assert!(tracker
            .check_spawn_at("term-1-b", t0 + Duration::from_millis(100))
            .is_ok());

        // After the backoff expires, respawn is allowed again.
        assert!(tracker
            .check_spawn_at("term-1-a", t0 + Duration::from_millis(1_520))
            .is_ok());

        // Intentional close forgets backoff state immediately.
        tracker.record_exit_at("term-1-a", t0 + Duration::from_millis(1_600));
        assert!(tracker
            .check_spawn_at("term-1-a", t0 + Duration::from_millis(1_610))
            .is_err());
        tracker.forget("term-1-a");
        assert!(tracker
            .check_spawn_at("term-1-a", t0 + Duration::from_millis(1_610))
            .is_ok());
    }

    #[test]
    fn tracker_evicts_oldest_entries_at_capacity() {
        let tracker = RecoveryTracker::new();
        let now = Instant::now();
        for i in 0..(MAX_TRACKED_KEYS + 32) {
            tracker.record_exit_at(&format!("term-1-{i:x}"), now);
        }
        let inner = tracker.inner.lock().unwrap();
        assert!(inner.entries.len() <= MAX_TRACKED_KEYS);
        assert!(!inner.entries.contains_key("term-1-0"));
        assert!(inner
            .entries
            .contains_key(&format!("term-1-{:x}", MAX_TRACKED_KEYS + 31)));
    }
}
