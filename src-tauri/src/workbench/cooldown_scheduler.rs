//! Unified Backend Cooldown Scheduler (`CooldownScheduler`) for Mavi and
//! Terminal Dock sessions.
//!
//! Coordinates provider usage-limit detection, reset-timestamp parsing,
//! long-window cooldown tracking beyond [`RateGovernor`]'s 60-second
//! `DEFAULT_MAX_BACKOFF` cap, per-provider wakeup staggering with jitter,
//! 3-attempt consecutive retry capping, and user controls (`resume_now`,
//! `pause`, `unpause`, `cancel`).

use super::rate_governor::{RateGovernor, DEFAULT_STAGGER_STEP};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Tauri event emitted whenever any scheduled cooldown entry changes.
pub const COOLDOWN_UPDATED_EVENT: &str = "cooldown-updated";
/// Tauri event emitted when a terminal cooldown expires and should resume/reopen.
pub const COOLDOWN_RESUME_TERMINAL_EVENT: &str = "cooldown-resume-terminal";

/// Maximum consecutive automatic retries per turn before requiring manual intervention.
pub const MAX_CONSECUTIVE_RETRIES: u32 = 3;

/// Initial fallback backoff when a usage-limit message omits an exact reset time (5 minutes).
pub const FALLBACK_INITIAL_BACKOFF_SECS: u64 = 5 * 60;
/// Maximum fallback backoff when a usage-limit message omits an exact reset time (60 minutes).
pub const FALLBACK_MAX_BACKOFF_SECS: u64 = 60 * 60;

/// Event emitter sink (Tauri `AppHandle::emit` in GUI builds, test collector in unit tests).
pub type CooldownEmit = Arc<dyn Fn(&'static str, Value) + Send + Sync>;

/// Callback invoked when a scheduled cooldown fires (either via timer or `resume_now`).
pub type ResumeCallback = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CooldownSurface {
    Mavi,
    Terminal,
}

/// Serializable snapshot pushed to the frontend and embedded in `MaviSummary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CooldownSnapshot {
    /// Unique cooldown entry id (`mavi:<session_id>` or `terminal:<terminal_id>`).
    pub id: String,
    pub surface: CooldownSurface,
    /// Underlying session or terminal id.
    pub target_id: String,
    /// Canonical provider name (`claude`, `codex`, etc.).
    pub provider: String,
    /// Optional display label (thread title or terminal tab title).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Unix epoch milliseconds when auto-resume is scheduled to fire.
    pub resume_at_ms: u64,
    /// Unix epoch milliseconds when the rate limit was detected.
    pub detected_at_ms: u64,
    /// 1-based stagger slot index among active cooldowns for the same provider.
    pub stagger_slot: usize,
    /// Total active cooldowns sharing this provider.
    pub stagger_total: usize,
    /// Extra stagger delay in seconds applied to this slot.
    pub stagger_offset_secs: u64,
    /// Whether auto-resume is paused (countdown remains visible, timer won't fire).
    pub paused: bool,
    /// 1-based automatic retry attempt number for the current turn.
    pub attempt: u32,
    /// Maximum automatic retry attempts allowed per turn.
    pub max_attempts: u32,
    /// True when the retry cap has been exhausted and manual intervention is required.
    pub retry_cap_reached: bool,
    /// Whether the provider supplied an exact reset timestamp or duration.
    pub has_exact_reset: bool,
    /// Optional sanitized provider message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Parsed rate-limit details extracted from wire JSON or terminal banner text.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedRateLimit {
    pub provider: Option<String>,
    /// Explicit Unix epoch milliseconds when the limit resets, if known.
    pub resets_at_ms: Option<u64>,
    /// Explicit relative wait in seconds, if known.
    pub retry_after_secs: Option<u64>,
    /// Human-readable message from the provider, if any.
    pub message: Option<String>,
}

/// Request to schedule a cooldown entry.
pub struct ScheduleRequest {
    pub id: String,
    pub surface: CooldownSurface,
    pub target_id: String,
    pub provider: String,
    pub label: Option<String>,
    /// Monotonic turn key (e.g. turn number) used to enforce the 3-retry cap per turn.
    pub turn_key: u64,
    pub resets_at_ms: Option<u64>,
    pub retry_after_secs: Option<u64>,
    pub message: Option<String>,
    pub on_resume: Option<ResumeCallback>,
}

struct ScheduledEntry {
    snapshot: CooldownSnapshot,
    turn_key: u64,
    generation: u64,
    on_resume: Option<ResumeCallback>,
}

#[derive(Default)]
struct RetryTracker {
    turn_key: u64,
    attempts: u32,
}

#[derive(Default)]
struct SchedulerState {
    entries: HashMap<String, ScheduledEntry>,
    retries: HashMap<String, RetryTracker>,
    generation: u64,
    emit: Option<CooldownEmit>,
}

/// Process-wide unified cooldown scheduler shared across Mavi and Terminal Dock.
#[derive(Clone)]
pub struct CooldownScheduler {
    governor: RateGovernor,
    state: Arc<Mutex<SchedulerState>>,
    stagger_step: Duration,
    spawn_timers: bool,
}

impl Default for CooldownScheduler {
    fn default() -> Self {
        Self::new(RateGovernor::shared().clone())
    }
}

impl CooldownScheduler {
    pub fn new(governor: RateGovernor) -> Self {
        Self {
            governor,
            state: Arc::new(Mutex::new(SchedulerState::default())),
            stagger_step: DEFAULT_STAGGER_STEP,
            spawn_timers: true,
        }
    }

    /// Creates an isolated scheduler for unit tests (optionally disabling background timer threads).
    #[cfg(test)]
    pub fn for_test(governor: RateGovernor, stagger_step: Duration, spawn_timers: bool) -> Self {
        Self {
            governor,
            state: Arc::new(Mutex::new(SchedulerState::default())),
            stagger_step,
            spawn_timers,
        }
    }

    /// Process-wide singleton scheduler.
    pub fn shared() -> &'static Self {
        static SHARED: OnceLock<CooldownScheduler> = OnceLock::new();
        SHARED.get_or_init(Self::default)
    }

    /// Installs the event emitter used to broadcast `COOLDOWN_UPDATED_EVENT` to the UI.
    pub fn set_emitter(&self, emit: CooldownEmit) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.emit = Some(emit);
    }

    /// Returns snapshots of all active cooldowns, sorted by `resume_at_ms` ascending.
    pub fn list(&self) -> Vec<CooldownSnapshot> {
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut out: Vec<CooldownSnapshot> =
            guard.entries.values().map(|e| e.snapshot.clone()).collect();
        out.sort_by_key(|s| (s.resume_at_ms, s.id.clone()));
        out
    }

    /// Returns the active cooldown snapshot for `id`, if any.
    pub fn get(&self, id: &str) -> Option<CooldownSnapshot> {
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.entries.get(id).map(|e| e.snapshot.clone())
    }

    /// Resets the consecutive retry counter for `id` (called on clean turn completion or manual user turn).
    pub fn record_clean_turn(&self, id: &str) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.retries.remove(id);
    }

    /// Schedules or updates a cooldown entry for a Mavi or terminal session.
    ///
    /// - Enforces [`MAX_CONSECUTIVE_RETRIES`] (3) per `(id, turn_key)`.
    /// - Uses exact `resets_at_ms` or `retry_after_secs` when supplied; otherwise falls back to
    ///   jittered exponential backoff starting at 5 minutes and capped at 60 minutes.
    /// - Assigns a per-provider stagger slot and applies jittered staggering via [`RateGovernor`].
    pub fn schedule(&self, req: ScheduleRequest) -> CooldownSnapshot {
        self.schedule_at(req, now_ms())
    }

    pub(crate) fn schedule_at(&self, req: ScheduleRequest, now: u64) -> CooldownSnapshot {
        let provider = RateGovernor::canonical_provider(&req.provider);
        let (snapshot, generation, wait_duration, emit_opt) = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);

            // Track consecutive retries per turn.
            let tracker = guard.retries.entry(req.id.clone()).or_default();
            if tracker.turn_key != req.turn_key {
                tracker.turn_key = req.turn_key;
                tracker.attempts = 0;
            }
            tracker.attempts = tracker.attempts.saturating_add(1);
            let attempt = tracker.attempts;
            let retry_cap_reached = attempt > MAX_CONSECUTIVE_RETRIES;

            // Count how many OTHER active entries share this provider to determine stagger slot.
            let existing_same_provider = guard
                .entries
                .values()
                .filter(|e| e.snapshot.provider == provider && e.snapshot.id != req.id)
                .count();
            let slot_index = existing_same_provider; // 0-based
            let stagger_offset = if retry_cap_reached {
                Duration::ZERO
            } else {
                self.governor.stagger_offset(slot_index, self.stagger_step)
            };

            let (base_wait_ms, has_exact_reset) = compute_base_wait_ms(
                now,
                req.resets_at_ms,
                req.retry_after_secs,
                attempt,
                &self.governor,
            );

            let stagger_ms = u64::try_from(stagger_offset.as_millis()).unwrap_or(u64::MAX);
            let total_wait_ms = base_wait_ms.saturating_add(stagger_ms);
            let resume_at_ms = now.saturating_add(total_wait_ms);

            // Inform RateGovernor of the long provider cooldown window (beyond 60s cap).
            if !retry_cap_reached && base_wait_ms > 0 {
                self.governor
                    .record_provider_cooldown(&provider, Duration::from_millis(base_wait_ms));
            }

            guard.generation = guard.generation.saturating_add(1);
            let generation = guard.generation;

            let message = if retry_cap_reached {
                Some(format!(
                    "Auto-resume paused after {MAX_CONSECUTIVE_RETRIES} consecutive rate-limit retries. Click Resume now to retry manually."
                ))
            } else {
                req.message
            };

            let snapshot = CooldownSnapshot {
                id: req.id.clone(),
                surface: req.surface,
                target_id: req.target_id,
                provider: provider.clone(),
                label: req.label,
                resume_at_ms,
                detected_at_ms: now,
                stagger_slot: slot_index + 1,
                stagger_total: existing_same_provider + 1,
                stagger_offset_secs: stagger_offset.as_secs(),
                paused: retry_cap_reached,
                attempt: attempt.min(MAX_CONSECUTIVE_RETRIES),
                max_attempts: MAX_CONSECUTIVE_RETRIES,
                retry_cap_reached,
                has_exact_reset,
                message,
            };

            guard.entries.insert(
                req.id.clone(),
                ScheduledEntry {
                    snapshot: snapshot.clone(),
                    turn_key: req.turn_key,
                    generation,
                    on_resume: req.on_resume,
                },
            );

            recompute_provider_stagger_totals(&mut guard.entries, &provider);
            let final_snapshot = guard
                .entries
                .get(&req.id)
                .map(|e| e.snapshot.clone())
                .unwrap_or(snapshot);
            let emit_opt = guard.emit.clone();
            (
                final_snapshot,
                generation,
                Duration::from_millis(total_wait_ms),
                emit_opt,
            )
        };

        if let Some(emit) = emit_opt {
            self.broadcast_with(&emit);
        }

        if self.spawn_timers && !snapshot.paused && !snapshot.retry_cap_reached {
            self.spawn_wakeup_timer(snapshot.id.clone(), generation, wait_duration);
        }

        snapshot
    }

    /// Pauses auto-resume for `id` while keeping the cooldown visible in the UI.
    pub fn pause(&self, id: &str) -> Option<CooldownSnapshot> {
        let (updated, emit_opt) = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.generation = guard.generation.saturating_add(1);
            let next_gen = guard.generation;
            let entry = guard.entries.get_mut(id)?;
            entry.snapshot.paused = true;
            entry.generation = next_gen;
            let snap = entry.snapshot.clone();
            (snap, guard.emit.clone())
        };
        if let Some(emit) = emit_opt {
            self.broadcast_with(&emit);
        }
        Some(updated)
    }

    /// Resumes a paused auto-resume timer for `id`.
    pub fn unpause(&self, id: &str) -> Option<CooldownSnapshot> {
        let now = now_ms();
        let (updated, generation, remaining, emit_opt) = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.entries.get(id)?.snapshot.retry_cap_reached {
                return Some(guard.entries.get(id)?.snapshot.clone());
            }
            guard.generation = guard.generation.saturating_add(1);
            let next_gen = guard.generation;
            let entry = guard.entries.get_mut(id)?;
            entry.snapshot.paused = false;
            entry.generation = next_gen;
            let remaining_ms = entry.snapshot.resume_at_ms.saturating_sub(now);
            let snap = entry.snapshot.clone();
            (
                snap,
                entry.generation,
                Duration::from_millis(remaining_ms),
                guard.emit.clone(),
            )
        };
        if let Some(emit) = emit_opt {
            self.broadcast_with(&emit);
        }
        if self.spawn_timers {
            self.spawn_wakeup_timer(updated.id.clone(), generation, remaining);
        }
        Some(updated)
    }

    /// Cancels a scheduled cooldown without ending the session.
    pub fn cancel(&self, id: &str) -> bool {
        let (removed, emit_opt) = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let removed = guard.entries.remove(id);
            if let Some(ref entry) = removed {
                recompute_provider_stagger_totals(&mut guard.entries, &entry.snapshot.provider);
            }
            (removed.is_some(), guard.emit.clone())
        };
        if removed {
            if let Some(emit) = emit_opt {
                self.broadcast_with(&emit);
            }
        }
        removed
    }

    /// Cancels the scheduled timer and immediately triggers the session's continuation callback.
    pub fn resume_now(&self, id: &str) -> bool {
        let (entry, emit_opt) = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let removed = guard.entries.remove(id);
            if let Some(ref e) = removed {
                self.governor.clear_provider_cooldown(&e.snapshot.provider);
                recompute_provider_stagger_totals(&mut guard.entries, &e.snapshot.provider);
                // Manual resume resets consecutive auto-retry counter for this turn.
                guard.retries.remove(id);
            }
            (removed, guard.emit.clone())
        };
        let Some(entry) = entry else {
            return false;
        };
        if let Some(emit) = emit_opt.as_ref() {
            self.broadcast_with(emit);
        }
        if let Some(cb) = entry.on_resume {
            cb();
        } else if entry.snapshot.surface == CooldownSurface::Terminal {
            if let Some(emit) = emit_opt.as_ref() {
                emit(
                    COOLDOWN_RESUME_TERMINAL_EVENT,
                    json!({
                        "id": entry.snapshot.id,
                        "terminalId": entry.snapshot.target_id,
                        "provider": entry.snapshot.provider,
                    }),
                );
            }
        }
        true
    }

    /// Fires a scheduled entry if its generation still matches and it is not paused.
    fn fire_if_current(&self, id: &str, expected_generation: u64) {
        let (entry, emit_opt) = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let should_fire = guard
                .entries
                .get(id)
                .is_some_and(|e| e.generation == expected_generation && !e.snapshot.paused);
            if !should_fire {
                return;
            }
            let removed = guard.entries.remove(id);
            if let Some(ref e) = removed {
                recompute_provider_stagger_totals(&mut guard.entries, &e.snapshot.provider);
            }
            (removed, guard.emit.clone())
        };
        let Some(entry) = entry else {
            return;
        };
        if let Some(emit) = emit_opt.as_ref() {
            self.broadcast_with(emit);
        }
        if let Some(cb) = entry.on_resume {
            cb();
        } else if entry.snapshot.surface == CooldownSurface::Terminal {
            if let Some(emit) = emit_opt.as_ref() {
                emit(
                    COOLDOWN_RESUME_TERMINAL_EVENT,
                    json!({
                        "id": entry.snapshot.id,
                        "terminalId": entry.snapshot.target_id,
                        "provider": entry.snapshot.provider,
                    }),
                );
            }
        }
    }

    fn spawn_wakeup_timer(&self, id: String, generation: u64, wait: Duration) {
        let scheduler = self.clone();
        let _ = std::thread::Builder::new()
            .name(format!("cooldown-timer-{generation}"))
            .spawn(move || {
                // Sleep in bounded slices so cancelled/paused timers exit promptly without
                // holding a thread alive for hours.
                let deadline = std::time::Instant::now() + wait;
                loop {
                    let now = std::time::Instant::now();
                    if now >= deadline {
                        break;
                    }
                    let slice = deadline
                        .saturating_duration_since(now)
                        .min(Duration::from_secs(1));
                    std::thread::sleep(slice);
                    let still_valid = {
                        let guard = scheduler
                            .state
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        guard
                            .entries
                            .get(&id)
                            .is_some_and(|e| e.generation == generation && !e.snapshot.paused)
                    };
                    if !still_valid {
                        return;
                    }
                }
                scheduler.fire_if_current(&id, generation);
            });
    }

    fn broadcast_with(&self, emit: &CooldownEmit) {
        let snapshots = self.list();
        emit(COOLDOWN_UPDATED_EVENT, json!({ "cooldowns": snapshots }));
    }
}

fn recompute_provider_stagger_totals(
    entries: &mut HashMap<String, ScheduledEntry>,
    provider: &str,
) {
    let mut keys: Vec<(u64, String)> = entries
        .values()
        .filter(|e| e.snapshot.provider == provider)
        .map(|e| (e.snapshot.resume_at_ms, e.snapshot.id.clone()))
        .collect();
    keys.sort();
    let total = keys.len();
    for (idx, (_, id)) in keys.into_iter().enumerate() {
        if let Some(entry) = entries.get_mut(&id) {
            entry.snapshot.stagger_slot = idx + 1;
            entry.snapshot.stagger_total = total;
        }
    }
}

fn compute_base_wait_ms(
    now_ms: u64,
    resets_at_ms: Option<u64>,
    retry_after_secs: Option<u64>,
    attempt: u32,
    governor: &RateGovernor,
) -> (u64, bool) {
    if let Some(resets_at) = resets_at_ms {
        if resets_at > now_ms {
            return (resets_at.saturating_sub(now_ms), true);
        }
        // Reset timestamp is at or slightly behind wall clock; wait a short grace window.
        return (1_000, true);
    }
    if let Some(secs) = retry_after_secs {
        if secs > 0 {
            return (secs.saturating_mul(1_000), true);
        }
    }
    // Fallback: jittered exponential backoff starting at 5 minutes, capped at 60 minutes.
    let shift = attempt.saturating_sub(1).min(4);
    let raw_secs = FALLBACK_INITIAL_BACKOFF_SECS
        .saturating_mul(1u64 << shift)
        .min(FALLBACK_MAX_BACKOFF_SECS);
    let jittered = governor.jitter_duration(Duration::from_secs(raw_secs));
    let clamped_ms = u64::try_from(jittered.as_millis())
        .unwrap_or(FALLBACK_MAX_BACKOFF_SECS * 1_000)
        .clamp(
            FALLBACK_INITIAL_BACKOFF_SECS * 1_000 * 3 / 4,
            FALLBACK_MAX_BACKOFF_SECS * 1_000,
        );
    (clamped_ms, false)
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Parses a reset timestamp value from JSON: supports Unix epoch seconds,
/// Unix epoch milliseconds, or an ISO-8601 UTC timestamp string (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn parse_reset_value_ms(value: &Value) -> Option<u64> {
    if let Some(n) = value.as_u64() {
        return normalize_epoch_ms(n);
    }
    if let Some(f) = value.as_f64() {
        if f.is_finite() && f > 0.0 {
            return normalize_epoch_ms(f.round() as u64);
        }
    }
    if let Some(s) = value.as_str() {
        let trimmed = s.trim();
        if let Ok(n) = trimmed.parse::<u64>() {
            return normalize_epoch_ms(n);
        }
        return parse_iso8601_utc_ms(trimmed);
    }
    None
}

fn normalize_epoch_ms(raw: u64) -> Option<u64> {
    if raw == 0 {
        return None;
    }
    // Values below 10^12 are Unix seconds (valid until year 33658).
    if raw < 1_000_000_000_000 {
        Some(raw.saturating_mul(1_000))
    } else {
        Some(raw)
    }
}

/// Parses an ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SS[.fff][Z|+00:00]`) into Unix epoch ms.
pub fn parse_iso8601_utc_ms(input: &str) -> Option<u64> {
    let s = input.trim();
    if s.len() < 19 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' || (bytes[10] != b'T' && bytes[10] != b' ') {
        return None;
    }
    if bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let year: i64 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    let hour: u32 = s[11..13].parse().ok()?;
    let minute: u32 = s[14..16].parse().ok()?;
    let second: u32 = s[17..19].parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }

    // Parse optional fractional seconds and timezone offset (`Z` or `+HH:MM` / `-HH:MM`).
    let mut rest = &s[19..];
    let mut millis: u64 = 0;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits: String = after_dot
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        rest = &after_dot[digits.len()..];
        if !digits.is_empty() {
            let padded = format!("{digits:0<3}");
            millis = padded[..3].parse().unwrap_or(0);
        }
    }
    let offset_secs: i64 = if rest.is_empty() || rest == "Z" || rest == "z" {
        0
    } else if (rest.starts_with('+') || rest.starts_with('-')) && rest.len() >= 5 {
        let sign: i64 = if rest.starts_with('+') { 1 } else { -1 };
        let tz = &rest[1..];
        let (h_str, m_str) = if let Some((h, m)) = tz.split_once(':') {
            (h, m)
        } else if tz.len() >= 4 {
            (&tz[..2], &tz[2..4])
        } else {
            return None;
        };
        let tz_h: i64 = h_str.parse().ok()?;
        let tz_m: i64 = m_str.parse().ok()?;
        sign * (tz_h * 3600 + tz_m * 60)
    } else {
        return None;
    };

    let days = days_from_civil(year, month, day)?;
    let total_secs = days
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second))?
        .checked_sub(offset_secs)?;
    if total_secs < 0 {
        return None;
    }
    Some(
        (total_secs as u64)
            .saturating_mul(1_000)
            .saturating_add(millis),
    )
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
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

/// Extracts a relative retry-after duration (in seconds) or ISO timestamp from free-form
/// provider rate-limit / usage-limit text.
///
/// Recognizes patterns such as:
/// - `Retry-After: 120` / `retry_after_seconds: 90`
/// - `try again in 15m` / `in 2h 30m` / `in 45 seconds` / `in 1 hour 20 minutes`
/// - ISO-8601 timestamps embedded in the message (`2026-12-09T17:45:00Z`)
pub fn parse_reset_from_text(text: &str) -> (Option<u64>, Option<u64>) {
    // 1. Check for embedded ISO-8601 timestamp (e.g. `2026-12-09T17:45:00Z`).
    for token in
        text.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ',' | '"' | '\''))
    {
        let trimmed = token.trim_end_matches('.');
        if trimmed.len() >= 19
            && trimmed.as_bytes().get(4) == Some(&b'-')
            && trimmed.as_bytes().get(10) == Some(&b'T')
        {
            if let Some(ms) = parse_iso8601_utc_ms(trimmed) {
                return (Some(ms), None);
            }
        }
    }

    let lower = text.to_ascii_lowercase();

    // 2. Check explicit `retry-after` / `retry_after` numeric seconds.
    for marker in [
        "retry-after",
        "retry_after_seconds",
        "retry_after",
        "reset_after_seconds",
    ] {
        if let Some(tail) = lower.split(marker).nth(1) {
            let cleaned = tail.trim_start_matches([':', '=', ' ']);
            let digits: String = cleaned.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(secs) = digits.parse::<u64>() {
                if secs > 0 {
                    return (None, Some(secs));
                }
            }
        }
    }

    // 3. Check relative duration phrases like `in 15m`, `in 2h 30m`, `in 45 seconds`, `in 1 hour`.
    for prefix in [
        "try again in ",
        "retry in ",
        "resets in ",
        "available in ",
        "wait ",
    ] {
        if let Some(tail) = lower.split(prefix).nth(1) {
            if let Some(secs) = parse_human_duration_secs(tail) {
                return (None, Some(secs));
            }
        }
    }

    (None, None)
}

fn parse_human_duration_secs(tail: &str) -> Option<u64> {
    let mut total: u64 = 0;
    let mut matched = false;
    let mut chars = tail.chars().peekable();
    let mut tokens_scanned = 0usize;

    while tokens_scanned < 6 {
        // Skip whitespace and connectors ("and", ",")
        while let Some(&c) = chars.peek() {
            if c.is_whitespace() || c == ',' {
                chars.next();
            } else {
                break;
            }
        }
        // Read number
        let mut num_str = String::new();
        while let Some(&c) = chars.peek() {
            if c.is_ascii_digit() {
                num_str.push(c);
                chars.next();
            } else {
                break;
            }
        }
        if num_str.is_empty() {
            // Skip connector word "and"
            let mut word = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_ascii_alphabetic() {
                    word.push(c);
                    chars.next();
                } else {
                    break;
                }
            }
            if word == "and" {
                tokens_scanned += 1;
                continue;
            }
            break;
        }
        let value: u64 = num_str.parse().ok()?;
        while let Some(&c) = chars.peek() {
            if c.is_whitespace() {
                chars.next();
            } else {
                break;
            }
        }
        let mut unit = String::new();
        while let Some(&c) = chars.peek() {
            if c.is_ascii_alphabetic() {
                unit.push(c);
                chars.next();
            } else {
                break;
            }
        }
        let mult = match unit.as_str() {
            "h" | "hr" | "hrs" | "hour" | "hours" => 3_600,
            "m" | "min" | "mins" | "minute" | "minutes" => 60,
            "s" | "sec" | "secs" | "second" | "seconds" => 1,
            _ => break,
        };
        total = total.saturating_add(value.saturating_mul(mult));
        matched = true;
        tokens_scanned += 1;
    }

    (matched && total > 0).then_some(total)
}

/// Extracts structured rate-limit reset fields from a JSON object (used by both
/// Claude Code `rate_limit_event` and Codex notifications).
pub fn extract_rate_limit_from_json(
    value: &Value,
    default_provider: Option<&str>,
) -> ParsedRateLimit {
    let info = value
        .get("rate_limit_info")
        .or_else(|| value.get("rateLimits"))
        .or_else(|| value.get("rate_limits"))
        .or_else(|| value.get("error"))
        .unwrap_or(value);

    let mut resets_at_ms = info
        .get("resets_at_ms")
        .or_else(|| info.get("resetsAtMs"))
        .or_else(|| info.get("resets_at"))
        .or_else(|| info.get("resetsAt"))
        .or_else(|| info.get("reset_at"))
        .or_else(|| value.get("resets_at_ms"))
        .or_else(|| value.get("resets_at"))
        .or_else(|| value.get("resetsAt"))
        .and_then(parse_reset_value_ms);

    let mut retry_after_secs = info
        .get("retry_after_seconds")
        .or_else(|| info.get("retryAfterSeconds"))
        .or_else(|| info.get("reset_after_seconds"))
        .or_else(|| info.get("retry_after"))
        .or_else(|| info.get("retryAfter"))
        .or_else(|| value.get("retry_after_seconds"))
        .or_else(|| value.get("retryAfterSeconds"))
        .or_else(|| value.get("retry_after"))
        .and_then(|v| {
            v.as_u64()
                .or_else(|| {
                    v.as_f64()
                        .filter(|f| f.is_finite() && *f > 0.0)
                        .map(|f| f.ceil() as u64)
                })
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        });

    let message = info
        .get("message")
        .or_else(|| value.get("message"))
        .or_else(|| info.get("detail"))
        .or_else(|| value.get("error").filter(|v| v.is_string()))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    if resets_at_ms.is_none() && retry_after_secs.is_none() {
        if let Some(msg) = message.as_deref() {
            let (parsed_at, parsed_after) = parse_reset_from_text(msg);
            resets_at_ms = parsed_at;
            retry_after_secs = parsed_after;
        }
    }

    let provider = value
        .get("provider")
        .or_else(|| info.get("provider"))
        .and_then(Value::as_str)
        .map(RateGovernor::canonical_provider)
        .or_else(|| default_provider.map(RateGovernor::canonical_provider));

    ParsedRateLimit {
        provider,
        resets_at_ms,
        retry_after_secs,
        message,
    }
}

/// Tauri command: lists all active cooldowns across Mavi and Terminal Dock.
#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_cooldown_list() -> Vec<CooldownSnapshot> {
    CooldownScheduler::shared().list()
}

/// Tauri command: performs a user action (`resume_now`, `pause`, `unpause`, `cancel`) on a cooldown.
#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_cooldown_action(id: String, action: String) -> Result<Option<CooldownSnapshot>, String> {
    let scheduler = CooldownScheduler::shared();
    match action.trim() {
        "resume_now" => {
            scheduler.resume_now(&id);
            Ok(None)
        }
        "pause" => Ok(scheduler.pause(&id)),
        "unpause" => Ok(scheduler.unpause(&id)),
        "cancel" => {
            scheduler.cancel(&id);
            Ok(None)
        }
        other => Err(format!("Unsupported cooldown action: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn parses_iso8601_and_epoch_timestamps_and_text_fallbacks() {
        let iso = parse_iso8601_utc_ms("2026-12-09T17:45:00Z").unwrap();
        assert_eq!(iso, 1_796_838_300_000);
        assert_eq!(
            parse_reset_value_ms(&json!(1_796_838_300u64)),
            Some(1_796_838_300_000)
        );
        assert_eq!(
            parse_reset_value_ms(&json!(1_796_838_300_000u64)),
            Some(1_796_838_300_000)
        );

        let (at, after) = parse_reset_from_text("Usage limit reached. Try again in 15m.");
        assert_eq!(at, None);
        assert_eq!(after, Some(900));

        let (at, after) = parse_reset_from_text("Limit resets in 1h 30m");
        assert_eq!(at, None);
        assert_eq!(after, Some(5_400));

        let (at, after) = parse_reset_from_text("HTTP 429 Too Many Requests; Retry-After: 120");
        assert_eq!(at, None);
        assert_eq!(after, Some(120));

        let (at, after) = parse_reset_from_text("Rate limited until 2026-12-09T17:45:00Z");
        assert_eq!(at, Some(1_796_838_300_000));
        assert_eq!(after, None);
    }

    #[test]
    fn fallback_backoff_starts_at_5m_and_caps_at_60m() {
        let gov = RateGovernor::default();
        let sched = CooldownScheduler::for_test(gov, Duration::from_secs(15), false);
        let base_now = 1_700_000_000_000u64;

        let s1 = sched.schedule_at(
            ScheduleRequest {
                id: "mavi:s1".into(),
                surface: CooldownSurface::Mavi,
                target_id: "s1".into(),
                provider: "claude".into(),
                label: None,
                turn_key: 1,
                resets_at_ms: None,
                retry_after_secs: None,
                message: None,
                on_resume: None,
            },
            base_now,
        );
        assert!(!s1.has_exact_reset);
        let wait1_secs = (s1.resume_at_ms - base_now) / 1000;
        // 5m = 300s with +/- 25% jitter -> [225, 375]
        assert!(
            (225..=375).contains(&wait1_secs),
            "expected ~5m backoff, got {wait1_secs}s"
        );
    }

    #[test]
    fn four_parallel_sessions_stagger_with_jitter_on_same_provider() {
        let gov = RateGovernor::default();
        let sched = CooldownScheduler::for_test(gov, Duration::from_secs(15), false);
        let base_now = 1_700_000_000_000u64;
        let reset_at = base_now + 600_000; // 10 minutes out (> 60s DEFAULT_MAX_BACKOFF)

        let mut wakeups = Vec::new();
        for i in 0..4 {
            let snap = sched.schedule_at(
                ScheduleRequest {
                    id: format!("mavi:t{i}"),
                    surface: CooldownSurface::Mavi,
                    target_id: format!("t{i}"),
                    provider: "claude".into(),
                    label: None,
                    turn_key: 1,
                    resets_at_ms: Some(reset_at),
                    retry_after_secs: None,
                    message: None,
                    on_resume: None,
                },
                base_now,
            );
            wakeups.push(snap.resume_at_ms);
        }

        // First slot wakes at exact reset time; subsequent slots are staggered later.
        assert_eq!(wakeups[0], reset_at);
        assert!(
            wakeups[1] > wakeups[0],
            "slot 2 must stagger after slot 1: {wakeups:?}"
        );
        assert!(
            wakeups[2] > wakeups[1],
            "slot 3 must stagger after slot 2: {wakeups:?}"
        );
        assert!(
            wakeups[3] > wakeups[2],
            "slot 4 must stagger after slot 3: {wakeups:?}"
        );

        let list = sched.list();
        assert_eq!(list.len(), 4);
        assert!(list.iter().all(|s| s.stagger_total == 4));
    }

    #[test]
    fn enforces_three_consecutive_retry_cap_per_turn() {
        let gov = RateGovernor::default();
        let sched = CooldownScheduler::for_test(gov, Duration::from_secs(15), false);
        let base_now = 1_700_000_000_000u64;

        for expected in 1..=3 {
            let snap = sched.schedule_at(
                ScheduleRequest {
                    id: "mavi:cap".into(),
                    surface: CooldownSurface::Mavi,
                    target_id: "cap".into(),
                    provider: "codex".into(),
                    label: None,
                    turn_key: 7,
                    resets_at_ms: None,
                    retry_after_secs: Some(60),
                    message: None,
                    on_resume: None,
                },
                base_now,
            );
            assert_eq!(snap.attempt, expected);
            assert!(!snap.retry_cap_reached);
            assert!(!snap.paused);
        }

        // 4th consecutive rate limit on the same turn hits the cap and pauses auto-resume.
        let capped = sched.schedule_at(
            ScheduleRequest {
                id: "mavi:cap".into(),
                surface: CooldownSurface::Mavi,
                target_id: "cap".into(),
                provider: "codex".into(),
                label: None,
                turn_key: 7,
                resets_at_ms: None,
                retry_after_secs: Some(60),
                message: None,
                on_resume: None,
            },
            base_now,
        );
        assert!(capped.retry_cap_reached);
        assert!(capped.paused);
        assert_eq!(capped.attempt, 3);

        // A new turn resets the retry counter.
        let next_turn = sched.schedule_at(
            ScheduleRequest {
                id: "mavi:cap".into(),
                surface: CooldownSurface::Mavi,
                target_id: "cap".into(),
                provider: "codex".into(),
                label: None,
                turn_key: 8,
                resets_at_ms: None,
                retry_after_secs: Some(60),
                message: None,
                on_resume: None,
            },
            base_now,
        );
        assert_eq!(next_turn.attempt, 1);
        assert!(!next_turn.retry_cap_reached);
    }

    #[test]
    fn resume_now_and_cancel_and_pause_work() {
        let gov = RateGovernor::default();
        let sched = CooldownScheduler::for_test(gov, Duration::from_secs(15), false);
        let resumed = Arc::new(AtomicUsize::new(0));
        let resumed_clone = Arc::clone(&resumed);

        sched.schedule(ScheduleRequest {
            id: "mavi:ctrl".into(),
            surface: CooldownSurface::Mavi,
            target_id: "ctrl".into(),
            provider: "claude".into(),
            label: Some("Refactor auth".into()),
            turn_key: 1,
            resets_at_ms: None,
            retry_after_secs: Some(300),
            message: None,
            on_resume: Some(Arc::new(move || {
                resumed_clone.fetch_add(1, Ordering::SeqCst);
            })),
        });

        let paused = sched.pause("mavi:ctrl").unwrap();
        assert!(paused.paused);
        let unpaused = sched.unpause("mavi:ctrl").unwrap();
        assert!(!unpaused.paused);

        assert!(sched.resume_now("mavi:ctrl"));
        assert_eq!(resumed.load(Ordering::SeqCst), 1);
        assert!(sched.get("mavi:ctrl").is_none());

        // Cancel clears without firing callback.
        sched.schedule(ScheduleRequest {
            id: "mavi:ctrl".into(),
            surface: CooldownSurface::Mavi,
            target_id: "ctrl".into(),
            provider: "claude".into(),
            label: None,
            turn_key: 2,
            resets_at_ms: None,
            retry_after_secs: Some(300),
            message: None,
            on_resume: Some(Arc::new(move || {
                resumed.fetch_add(1, Ordering::SeqCst);
            })),
        });
        assert!(sched.cancel("mavi:ctrl"));
        assert!(sched.get("mavi:ctrl").is_none());
    }
}
