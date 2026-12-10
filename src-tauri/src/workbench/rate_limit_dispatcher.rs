//! Wall-clock-reconciled persistent dispatcher for the cross-session
//! rate-limit recovery queue.
//!
//! Coordinates [`SessionLedger`]'s durable `rate_limit_queue` with
//! [`RateGovernor`] so paused Claude Code and Codex lanes across Mavi and
//! terminals survive laptop sleep and app restarts, respect user priority
//! ordering, and wake with per-provider stagger intervals to prevent 429 retry
//! storms when 10+ lanes expire together.

use super::rate_governor::{RateGovernor, RatePermit};
use crate::terminal::session_ledger::{
    canonical_rate_limit_provider, RateLimitQueueEntry, RateLimitTargetKind, SessionLedger,
    RATE_LIMIT_STALE_THRESHOLD_MS,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Default fallback cooldown (60 seconds) when a rate-limit signal provides no
/// explicit reset timestamp or `Retry-After` header.
pub const DEFAULT_FALLBACK_COOLDOWN_MS: u64 = 60_000;

/// Current wall-clock time in Unix milliseconds.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Outcome of one lane dispatch attempt during a reconciliation tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchOutcome {
    pub session_id: String,
    pub provider: String,
    pub target_kind: RateLimitTargetKind,
    pub dispatched: bool,
    pub error: Option<String>,
}

/// Stateful per-provider stagger tracker and wall-clock queue dispatcher.
#[derive(Debug, Default)]
pub struct RateLimitDispatcher {
    last_dispatch_ms: Mutex<HashMap<String, u64>>,
    stop: Arc<AtomicBool>,
}

impl RateLimitDispatcher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn shared() -> &'static RateLimitDispatcher {
        static SHARED: OnceLock<RateLimitDispatcher> = OnceLock::new();
        SHARED.get_or_init(RateLimitDispatcher::new)
    }

    #[allow(dead_code)]
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// Reconciles wall-clock cooldowns (e.g. after macOS sleep or restart),
    /// flags any stale (>2h overdue) lanes for user confirmation, and
    /// dispatches at most one highest-priority due lane per provider per
    /// stagger interval through `governor`.
    pub fn reconcile_and_dispatch_once<F>(
        &self,
        ledger: &SessionLedger,
        governor: &RateGovernor,
        now: u64,
        mut dispatch_fn: F,
    ) -> (bool, Vec<DispatchOutcome>)
    where
        F: FnMut(&RateLimitQueueEntry, RatePermit) -> Result<(), String>,
    {
        governor.reconcile_wall_clock(now);
        let stale_changed = ledger.rate_limit_queue_mark_stale(now, RATE_LIMIT_STALE_THRESHOLD_MS);
        let due = ledger.rate_limit_queue_due_entries(now);
        if due.is_empty() {
            return (stale_changed, Vec::new());
        }

        let mut outcomes = Vec::new();
        let mut queue_changed = stale_changed;
        let mut dispatched_providers = std::collections::HashSet::new();

        for entry in due {
            // At most one lane per provider per tick, spaced by stagger_interval_ms.
            if dispatched_providers.contains(&entry.provider) {
                continue;
            }
            let policy = ledger.rate_limit_queue_policy_for(&entry.provider);
            {
                let last_map = self
                    .last_dispatch_ms
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if let Some(&last_ms) = last_map.get(&entry.provider) {
                    if now.saturating_sub(last_ms) < policy.stagger_interval_ms {
                        continue;
                    }
                }
            }

            let permit = match governor.try_acquire(&entry.provider) {
                Ok(permit) => permit,
                Err(_) => continue,
            };

            dispatched_providers.insert(entry.provider.clone());
            {
                let mut last_map = self
                    .last_dispatch_ms
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                last_map.insert(entry.provider.clone(), now);
            }

            match dispatch_fn(&entry, permit) {
                Ok(()) => {
                    let (removed, _) = ledger.rate_limit_queue_remove(&entry.session_id);
                    queue_changed |= removed;
                    governor.record_success(&entry.provider);
                    outcomes.push(DispatchOutcome {
                        session_id: entry.session_id,
                        provider: entry.provider,
                        target_kind: entry.target_kind,
                        dispatched: true,
                        error: None,
                    });
                }
                Err(error) => {
                    let retry_at = now.saturating_add(policy.stagger_interval_ms.max(5_000));
                    ledger.rate_limit_queue_record_attempt(
                        &entry.session_id,
                        retry_at,
                        Some(error.clone()),
                    );
                    queue_changed = true;
                    outcomes.push(DispatchOutcome {
                        session_id: entry.session_id,
                        provider: entry.provider,
                        target_kind: entry.target_kind,
                        dispatched: false,
                        error: Some(error),
                    });
                }
            }
        }

        (queue_changed, outcomes)
    }

    /// Immediately dispatches one lane (`Resume now`) bypassing cooldown and
    /// removing it from the durable queue.
    pub fn resume_now<F>(
        &self,
        ledger: &SessionLedger,
        governor: &RateGovernor,
        session_id: &str,
        now: u64,
        mut dispatch_fn: F,
    ) -> Result<Option<RateLimitQueueEntry>, String>
    where
        F: FnMut(&RateLimitQueueEntry) -> Result<(), String>,
    {
        let Some(entry) = ledger.rate_limit_queue_get(session_id) else {
            return Ok(None);
        };
        dispatch_fn(&entry)?;
        let _ = ledger.rate_limit_queue_remove(session_id);
        {
            let mut last_map = self
                .last_dispatch_ms
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            last_map.insert(entry.provider.clone(), now);
        }
        governor.record_success(&entry.provider);
        Ok(Some(entry))
    }
}

/// Sink used by Mavi sessions, StopFailure hooks, and PTY output scanners to
/// enqueue rate-limited lanes and dequeue lanes on manual user activity.
pub struct QueueIngressSink {
    pub enqueue: Arc<dyn Fn(RateLimitQueueEntry) + Send + Sync>,
    pub dequeue_session: Arc<dyn Fn(&str) + Send + Sync>,
}

static GLOBAL_SINK: OnceLock<Mutex<Option<QueueIngressSink>>> = OnceLock::new();

fn sink_cell() -> &'static Mutex<Option<QueueIngressSink>> {
    GLOBAL_SINK.get_or_init(|| Mutex::new(None))
}

pub fn register_queue_ingress_sink(sink: QueueIngressSink) {
    let mut guard = sink_cell().lock().unwrap_or_else(PoisonError::into_inner);
    *guard = Some(sink);
}

/// Enqueues a rate-limited session into the active durable queue and updates
/// [`RateGovernor`] cooldowns. Safe to call from Mavi, hooks, or PTY readers.
pub fn enqueue_rate_limited_lane(mut entry: RateLimitQueueEntry) {
    let now = now_ms();
    entry.provider = canonical_rate_limit_provider(&entry.provider);
    if entry.enqueued_at_ms == 0 {
        entry.enqueued_at_ms = now;
    }
    if entry.resume_at_ms <= now {
        entry.resume_at_ms = now.saturating_add(DEFAULT_FALLBACK_COOLDOWN_MS);
    }
    RateGovernor::shared().set_provider_cooldown_until_ms(&entry.provider, entry.resume_at_ms);

    let cb = {
        let guard = sink_cell().lock().unwrap_or_else(PoisonError::into_inner);
        guard.as_ref().map(|s| Arc::clone(&s.enqueue))
    };
    if let Some(enqueue) = cb {
        enqueue(entry);
    }
}

/// Dequeues a session when manual user activity occurs in that Mavi thread or
/// terminal tab.
pub fn dequeue_on_user_activity(session_id: &str) {
    if session_id.trim().is_empty() {
        return;
    }
    let cb = {
        let guard = sink_cell().lock().unwrap_or_else(PoisonError::into_inner);
        guard.as_ref().map(|s| Arc::clone(&s.dequeue_session))
    };
    if let Some(dequeue) = cb {
        dequeue(session_id);
    }
}

/// Returns true if terminal input data represents real user keystrokes rather
/// than an automated terminal focus/cursor-report escape sequence.
pub fn is_meaningful_terminal_user_input(data: &str) -> bool {
    if data.is_empty() {
        return false;
    }
    // Ignore pure xterm focus in/out (`\x1b[I`, `\x1b[O`) and DA/CPR reports.
    if matches!(data, "\x1b[I" | "\x1b[O") {
        return false;
    }
    if data.starts_with("\x1b[")
        && data.len() <= 24
        && data.ends_with(['R', 'c', 'I', 'O'])
        && data[2..data.len() - 1]
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b';' | b'?' | b'>'))
    {
        return false;
    }
    true
}

/// Dispatches a queued lane inside the live Tauri app (Mavi or Terminal).
#[cfg(feature = "gui")]
pub fn dispatch_lane_in_app<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    entry: &RateLimitQueueEntry,
) -> Result<(), String> {
    use tauri::{Emitter, Manager};
    match entry.target_kind {
        RateLimitTargetKind::Mavi => {
            if let Some(mavi) = app.try_state::<crate::mavi::MaviState>() {
                if let Ok(session) = mavi.get(&entry.session_id) {
                    if session.is_live() {
                        session
                            .send_with_attachments("Continue.", &[])
                            .map_err(|e| e.to_string())?;
                        return Ok(());
                    }
                }
            }
            // Session is no longer live (e.g. after app restart): notify frontend
            // so Mavi can reopen & resume the conversation by `conversation_id`.
            let _ = app.emit(
                "rate-limit-queue-resume-mavi",
                serde_json::json!({
                    "session_id": entry.session_id,
                    "conversation_id": entry.conversation_id,
                    "provider": entry.provider,
                    "repo_path": entry.repo_path,
                    "title": entry.title,
                }),
            );
            Ok(())
        }
        RateLimitTargetKind::Terminal => {
            if let Some(terminals) = app.try_state::<crate::terminal::TerminalSessions>() {
                if crate::terminal::write_to_session(
                    terminals.inner(),
                    &entry.session_id,
                    "continue\r",
                )
                .is_ok()
                {
                    return Ok(());
                }
            }
            // Terminal PTY is not currently attached (e.g. after app restart):
            // notify frontend so it can reopen via SessionLedger recovery.
            let _ = app.emit(
                "rate-limit-queue-resume-terminal",
                serde_json::json!({
                    "session_id": entry.session_id,
                    "conversation_id": entry.conversation_id,
                    "provider": entry.provider,
                    "repo_path": entry.repo_path,
                    "title": entry.title,
                }),
            );
            Ok(())
        }
    }
}

/// Registers the global queue ingress sink and starts the background wall-clock
/// reconciliation ticker for the Tauri desktop app.
#[cfg(feature = "gui")]
pub fn start_app_dispatcher<R: tauri::Runtime>(app: tauri::AppHandle<R>) {
    use tauri::Manager;
    let Some(terminals) = app.try_state::<crate::terminal::TerminalSessions>() else {
        return;
    };
    let ledger = terminals.session_ledger();

    // Sync any persisted cooldowns into RateGovernor on startup and flag stale (>2h) entries.
    let now = now_ms();
    let _ = ledger.rate_limit_queue_mark_stale(now, RATE_LIMIT_STALE_THRESHOLD_MS);
    let snap = ledger.rate_limit_queue_snapshot(Some(now));
    for entry in &snap.entries {
        if !entry.stale_requires_confirm && entry.resume_at_ms > now {
            RateGovernor::shared().set_provider_cooldown_until_ms(&entry.provider, entry.resume_at_ms);
        }
    }

    // Register global ingress sink so Mavi, hooks, and PTY scanners write straight to SessionLedger.
    let enqueue_ledger = Arc::clone(&ledger);
    let enqueue_app = app.clone();
    let dequeue_ledger = Arc::clone(&ledger);
    let dequeue_app = app.clone();
    register_queue_ingress_sink(QueueIngressSink {
        enqueue: Arc::new(move |entry| {
            let _ = enqueue_ledger.rate_limit_queue_enqueue(entry);
            enqueue_ledger.emit_rate_limit_queue(&enqueue_app);
        }),
        dequeue_session: Arc::new(move |session_id| {
            let (removed, _) = dequeue_ledger.rate_limit_queue_remove(session_id);
            if removed {
                dequeue_ledger.emit_rate_limit_queue(&dequeue_app);
            }
        }),
    });

    // Background 1-second wall-clock reconciliation loop.
    let loop_ledger = Arc::clone(&ledger);
    let loop_app = app.clone();
    let dispatcher = RateLimitDispatcher::shared();
    let _ = crate::supervisor::spawn_once(
        "rate-limit-queue-dispatcher",
        "reconcile wall-clock rate-limit queue and dispatch staggered resumes",
        move || {
            while !dispatcher.stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_secs(1));
                let now = now_ms();
                let (changed, _outcomes) = dispatcher.reconcile_and_dispatch_once(
                    &loop_ledger,
                    RateGovernor::shared(),
                    now,
                    |entry, _permit| dispatch_lane_in_app(&loop_app, entry),
                );
                if changed {
                    loop_ledger.emit_rate_limit_queue(&loop_app);
                }
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::session_ledger::ProviderResumePolicy;
    use crate::workbench::rate_governor::RateGovernorConfig;

    fn sample_entry(
        session_id: &str,
        provider: &str,
        resume_at_ms: u64,
        priority: u32,
        target_kind: RateLimitTargetKind,
    ) -> RateLimitQueueEntry {
        RateLimitQueueEntry {
            session_id: session_id.to_owned(),
            provider: provider.to_owned(),
            conversation_id: Some(format!("conv-{session_id}")),
            resume_at_ms,
            priority,
            target_kind,
            title: Some(format!("Lane {session_id}")),
            repo_path: Some("/tmp/waylode".to_owned()),
            enqueued_at_ms: 1_000,
            attempts: 0,
            stale_requires_confirm: false,
            last_error: None,
        }
    }

    #[test]
    fn reorder_changes_first_rate_permit_acquisition_order() {
        let ledger = SessionLedger::in_memory();
        let gov = RateGovernor::new(RateGovernorConfig::default().with_provider_cap("claude", 4));
        let dispatcher = RateLimitDispatcher::new();

        ledger.rate_limit_queue_enqueue(sample_entry(
            "lane-a",
            "claude",
            10_000,
            0,
            RateLimitTargetKind::Mavi,
        ));
        ledger.rate_limit_queue_enqueue(sample_entry(
            "lane-b",
            "claude",
            10_000,
            1,
            RateLimitTargetKind::Terminal,
        ));
        // Promote lane-b to the front before cooldown ends.
        ledger.rate_limit_queue_promote("lane-b");

        let mut order = Vec::new();
        let (changed, outcomes) =
            dispatcher.reconcile_and_dispatch_once(&ledger, &gov, 10_500, |entry, permit| {
                assert_eq!(permit.provider(), "claude");
                order.push(entry.session_id.clone());
                Ok(())
            });
        assert!(changed);
        assert_eq!(order, vec!["lane-b"]);
        assert_eq!(outcomes.len(), 1);
        assert!(outcomes[0].dispatched);

        // Within stagger window (4000ms), lane-a must not dispatch yet.
        let (_, early) =
            dispatcher.reconcile_and_dispatch_once(&ledger, &gov, 12_000, |entry, _| {
                order.push(entry.session_id.clone());
                Ok(())
            });
        assert!(early.is_empty());

        // Once stagger window passes, lane-a dispatches next.
        let (_, next) =
            dispatcher.reconcile_and_dispatch_once(&ledger, &gov, 15_000, |entry, _| {
                order.push(entry.session_id.clone());
                Ok(())
            });
        assert_eq!(next.len(), 1);
        assert_eq!(order, vec!["lane-b", "lane-a"]);
    }

    #[test]
    fn pause_all_halts_dispatch_across_all_providers() {
        let ledger = SessionLedger::in_memory();
        let gov = RateGovernor::new(RateGovernorConfig::default());
        let dispatcher = RateLimitDispatcher::new();

        ledger.rate_limit_queue_enqueue(sample_entry(
            "c1",
            "claude",
            5_000,
            0,
            RateLimitTargetKind::Mavi,
        ));
        ledger.rate_limit_queue_enqueue(sample_entry(
            "x1",
            "codex",
            5_000,
            0,
            RateLimitTargetKind::Terminal,
        ));
        ledger.rate_limit_queue_set_paused(true);

        let mut called = 0usize;
        let (_, outcomes) =
            dispatcher.reconcile_and_dispatch_once(&ledger, &gov, 10_000, |_, _| {
                called += 1;
                Ok(())
            });
        assert_eq!(called, 0);
        assert!(outcomes.is_empty());

        ledger.rate_limit_queue_set_paused(false);
        let (_, outcomes) =
            dispatcher.reconcile_and_dispatch_once(&ledger, &gov, 10_000, |_, _| {
                called += 1;
                Ok(())
            });
        assert_eq!(called, 2);
        assert_eq!(outcomes.len(), 2);
    }

    #[test]
    fn staggered_dispatch_prevents_simultaneous_burst_for_ten_lanes() {
        let ledger = SessionLedger::in_memory();
        let gov = RateGovernor::new(RateGovernorConfig::default().with_provider_cap("claude", 4));
        let dispatcher = RateLimitDispatcher::new();
        ledger.rate_limit_queue_update_policy(ProviderResumePolicy {
            provider: "claude".to_owned(),
            auto_resume_enabled: true,
            max_attempts: 3,
            stagger_interval_ms: 4_000,
        });

        for i in 0..10 {
            ledger.rate_limit_queue_enqueue(sample_entry(
                &format!("lane-{i}"),
                "claude",
                20_000,
                i as u32,
                RateLimitTargetKind::Mavi,
            ));
        }

        // First wake at t=20_000 must dispatch exactly 1 lane, not all 10.
        let (_, first) =
            dispatcher.reconcile_and_dispatch_once(&ledger, &gov, 20_000, |_, _| Ok(()));
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].session_id, "lane-0");

        // Stepping every 4s drains all 9 remaining lanes cleanly one by one.
        let mut total = first.len();
        for step in 1..10 {
            let t = 20_000 + step * 4_000;
            let (_, batch) =
                dispatcher.reconcile_and_dispatch_once(&ledger, &gov, t, |_, _| Ok(()));
            assert_eq!(batch.len(), 1);
            assert_eq!(batch[0].session_id, format!("lane-{step}"));
            total += batch.len();
        }
        assert_eq!(total, 10);
        assert!(ledger.rate_limit_queue_snapshot(Some(100_000)).entries.is_empty());
    }

    #[test]
    fn stale_entries_over_two_hours_require_confirmation_before_dispatch() {
        let ledger = SessionLedger::in_memory();
        let gov = RateGovernor::new(RateGovernorConfig::default());
        let dispatcher = RateLimitDispatcher::new();

        let base = 1_700_000_000_000u64;
        ledger.rate_limit_queue_enqueue(sample_entry(
            "stale-lane",
            "claude",
            base,
            0,
            RateLimitTargetKind::Mavi,
        ));

        // 3 hours later (> 2h threshold): must flag stale and NOT auto-dispatch.
        let after_3h = base + 3 * 60 * 60 * 1000;
        let (changed, outcomes) =
            dispatcher.reconcile_and_dispatch_once(&ledger, &gov, after_3h, |_, _| Ok(()));
        assert!(changed);
        assert!(outcomes.is_empty());
        let snap = ledger.rate_limit_queue_snapshot(Some(after_3h));
        assert_eq!(snap.stale_count, 1);
        assert!(snap.entries[0].stale_requires_confirm);

        // User confirms stale resume: next tick dispatches it.
        let (confirmed, snap) = ledger.rate_limit_queue_confirm_stale(true, after_3h);
        assert_eq!(confirmed.len(), 1);
        assert_eq!(snap.stale_count, 0);
        let (_, outcomes) =
            dispatcher.reconcile_and_dispatch_once(&ledger, &gov, after_3h, |_, _| Ok(()));
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].session_id, "stale-lane");
    }

    #[test]
    fn durable_queue_survives_ledger_reopen_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let ledger_path = dir.path().join("terminal-sessions.v1.jsonl");
        let future_resume = now_ms().saturating_add(300_000);

        {
            let ledger = SessionLedger::open(&ledger_path);
            ledger.rate_limit_queue_enqueue(sample_entry(
                "mavi-1",
                "claude",
                future_resume,
                0,
                RateLimitTargetKind::Mavi,
            ));
            ledger.rate_limit_queue_enqueue(sample_entry(
                "term-2",
                "codex",
                future_resume + 5_000,
                0,
                RateLimitTargetKind::Terminal,
            ));
            ledger.rate_limit_queue_update_policy(ProviderResumePolicy {
                provider: "codex".to_owned(),
                auto_resume_enabled: false,
                max_attempts: 5,
                stagger_interval_ms: 8_000,
            });
        }

        // Simulate app relaunch from the same disk path.
        let reopened = SessionLedger::open(&ledger_path);
        let snap = reopened.rate_limit_queue_snapshot(None);
        assert_eq!(snap.entries.len(), 2);
        assert_eq!(snap.entries[0].session_id, "mavi-1");
        assert_eq!(snap.entries[1].session_id, "term-2");
        let codex_policy = reopened.rate_limit_queue_policy_for("codex");
        assert!(!codex_policy.auto_resume_enabled);
        assert_eq!(codex_policy.max_attempts, 5);
        assert_eq!(codex_policy.stagger_interval_ms, 8_000);
    }

    #[test]
    fn resume_now_dispatches_immediately_and_removes_from_queue() {
        let ledger = SessionLedger::in_memory();
        let gov = RateGovernor::new(RateGovernorConfig::default());
        let dispatcher = RateLimitDispatcher::new();

        ledger.rate_limit_queue_enqueue(sample_entry(
            "urgent-1",
            "claude",
            999_999_999,
            0,
            RateLimitTargetKind::Mavi,
        ));
        let mut dispatched_id = None;
        let entry = dispatcher
            .resume_now(&ledger, &gov, "urgent-1", 10_000, |e| {
                dispatched_id = Some(e.session_id.clone());
                Ok(())
            })
            .unwrap();
        assert!(entry.is_some());
        assert_eq!(dispatched_id.as_deref(), Some("urgent-1"));
        assert!(ledger.rate_limit_queue_snapshot(Some(10_000)).entries.is_empty());
    }

    #[test]
    fn terminal_user_input_filter_ignores_focus_escape_sequences() {
        assert!(!is_meaningful_terminal_user_input(""));
        assert!(!is_meaningful_terminal_user_input("\x1b[I"));
        assert!(!is_meaningful_terminal_user_input("\x1b[O"));
        assert!(!is_meaningful_terminal_user_input("\x1b[24;1R"));
        assert!(is_meaningful_terminal_user_input("a"));
        assert!(is_meaningful_terminal_user_input("continue\r"));
    }
}
