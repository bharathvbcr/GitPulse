//! Durable fleet-wide Cooldown Queue with `RateGovernor` stagger, fallback
//! model routing policy, and optional macOS `IOPMAssertion` sleep guard.
//!
//! Persists active cooldown entries to `<config_dir>/cooldown-queue.v1.jsonl`
//! alongside `terminal-sessions.v1.jsonl` so pending resumes survive window
//! reloads and app restarts.

#[cfg(feature = "gui")]
pub mod commands;
pub mod sleep_guard;

use crate::workbench::rate_governor::RateGovernor;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sleep_guard::{CooldownSleepGuard, SleepGuardStatus};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Durable JSONL filename persisted alongside `terminal-sessions.v1.jsonl`.
pub const COOLDOWN_QUEUE_FILE: &str = "cooldown-queue.v1.jsonl";
/// Durable policy JSON filename persisted alongside `cooldown-queue.v1.jsonl`.
pub const COOLDOWN_POLICY_FILE: &str = "cooldown-policy.v1.json";

/// Tauri event emitted whenever the queue snapshot, policy, or sleep guard changes.
pub const COOLDOWN_UPDATED_EVENT: &str = "cooldown-queue-updated";
/// Tauri event emitted when a queued entry is ready to resume or hand off to fallback.
pub const COOLDOWN_RESUME_EVENT: &str = "cooldown-queue-resume";

/// Default stagger interval between parallel wakeups of the same provider (15s).
pub const DEFAULT_STAGGER_INTERVAL_SECS: u64 = 15;
/// Default wait threshold (in minutes) before an entry becomes fallback-eligible.
pub const DEFAULT_FALLBACK_THRESHOLD_MINS: u64 = 30;
/// Default cooldown duration when a provider omits a reset timestamp (5 minutes).
pub const DEFAULT_COOLDOWN_SECS: u64 = 300;
/// Maximum persisted rows kept in the queue file.
const MAX_QUEUE_ROWS: usize = 256;

static ENTRY_SEQ: AtomicU64 = AtomicU64::new(1);
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CooldownSessionKind {
    Mavi,
    Terminal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CooldownEntryStatus {
    Queued,
    Resuming,
    Resumed,
    HandedOff,
    Cancelled,
    Failed,
}

impl CooldownEntryStatus {
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Resuming)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FallbackConfirmationMode {
    #[default]
    Ask,
    Auto,
}

/// User-configurable fleet cooldown policy.
///
/// Guardrail: `fallback_enabled` MUST default to `false` so Waylode never
/// silently switches providers or incurs unexpected API billing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CooldownPolicy {
    #[serde(default = "default_true")]
    pub sleep_guard_enabled: bool,
    #[serde(default = "default_stagger_secs")]
    pub stagger_interval_secs: u64,
    #[serde(default)]
    pub provider_concurrency_caps: HashMap<String, usize>,
    #[serde(default)]
    pub fallback_enabled: bool,
    #[serde(default = "default_fallback_threshold_mins")]
    pub fallback_threshold_mins: u64,
    #[serde(default = "default_fallback_target")]
    pub fallback_target: String,
    #[serde(default)]
    pub fallback_confirmation: FallbackConfirmationMode,
}

fn default_true() -> bool {
    true
}

fn default_stagger_secs() -> u64 {
    DEFAULT_STAGGER_INTERVAL_SECS
}

fn default_fallback_threshold_mins() -> u64 {
    DEFAULT_FALLBACK_THRESHOLD_MINS
}

fn default_fallback_target() -> String {
    "none".to_owned()
}

impl Default for CooldownPolicy {
    fn default() -> Self {
        Self {
            sleep_guard_enabled: true,
            stagger_interval_secs: DEFAULT_STAGGER_INTERVAL_SECS,
            provider_concurrency_caps: HashMap::new(),
            fallback_enabled: false,
            fallback_threshold_mins: DEFAULT_FALLBACK_THRESHOLD_MINS,
            fallback_target: "none".to_owned(),
            fallback_confirmation: FallbackConfirmationMode::Ask,
        }
    }
}

impl CooldownPolicy {
    pub fn sanitized(mut self) -> Self {
        self.stagger_interval_secs = self.stagger_interval_secs.clamp(1, 300);
        self.fallback_threshold_mins = self.fallback_threshold_mins.clamp(1, 1440);
        let target = self.fallback_target.trim().to_ascii_lowercase();
        self.fallback_target = match target.as_str() {
            "codex" | "claude-sonnet" | "claude-haiku" | "sonnet" | "haiku" => target,
            _ => "none".to_owned(),
        };
        if self.fallback_target == "none" {
            self.fallback_enabled = false;
        }
        let mut caps = HashMap::new();
        for (k, v) in self.provider_concurrency_caps {
            let canonical = RateGovernor::canonical_provider(&k);
            caps.insert(canonical, v.clamp(1, 32));
        }
        self.provider_concurrency_caps = caps;
        self
    }
}

/// Request payload to enqueue a rate-limited Mavi or Terminal session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CooldownEnqueueRequest {
    pub session_kind: CooldownSessionKind,
    pub session_id: String,
    #[serde(default)]
    pub native_session_id: Option<String>,
    pub title: String,
    pub provider: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub permission_mode: Option<String>,
    #[serde(default)]
    pub retry_after_secs: Option<u64>,
    #[serde(default)]
    pub reset_at_ms: Option<u64>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// One persisted rate-limited session in the fleet Cooldown Queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CooldownEntry {
    pub id: String,
    pub session_kind: CooldownSessionKind,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_session_id: Option<String>,
    pub title: String,
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    pub detected_at_ms: u64,
    pub reset_at_ms: u64,
    pub scheduled_resume_at_ms: u64,
    pub stagger_slot: usize,
    pub stagger_offset_secs: u64,
    pub status: CooldownEntryStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub fallback_eligible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Event emitted when the backend scheduler or user triggers a resume or fallback handoff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CooldownResumeDispatch {
    pub entry: CooldownEntry,
    /// `"resume"` for normal wakeup, or `"fallback"` for fallback model/provider handoff.
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_target: Option<String>,
}

/// Snapshot projected to the StatusBar pill, Cooldown Queue drawer, and Settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CooldownQueueSnapshot {
    pub entries: Vec<CooldownEntry>,
    pub active_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_resume_at_ms: Option<u64>,
    pub policy: CooldownPolicy,
    pub sleep_guard: SleepGuardStatus,
    pub now_ms: u64,
}

type EventEmitter = Arc<dyn Fn(&'static str, Value) + Send + Sync>;

struct QueueInner {
    dir: Option<PathBuf>,
    entries: Vec<CooldownEntry>,
    policy: CooldownPolicy,
    sleep_guard: CooldownSleepGuard,
    governor: RateGovernor,
    emitter: Option<EventEmitter>,
}

/// Durable, thread-safe fleet Cooldown Queue service.
pub struct CooldownQueue {
    inner: Mutex<QueueInner>,
    loop_started: AtomicBool,
}

impl CooldownQueue {
    /// Creates an in-memory queue (primarily for unit tests).
    pub fn in_memory(governor: RateGovernor) -> Self {
        Self {
            inner: Mutex::new(QueueInner {
                dir: None,
                entries: Vec::new(),
                policy: CooldownPolicy::default(),
                sleep_guard: CooldownSleepGuard::live(),
                governor,
                emitter: None,
            }),
            loop_started: AtomicBool::new(false),
        }
    }

    /// Opens or creates the durable Cooldown Queue in `dir`, restoring any
    /// persisted entries and policy from disk.
    pub fn open(dir: PathBuf, governor: RateGovernor) -> Self {
        let policy = load_policy(&dir.join(COOLDOWN_POLICY_FILE)).unwrap_or_default();
        for (provider, cap) in &policy.provider_concurrency_caps {
            governor.set_provider_cap(provider, *cap);
        }
        let mut entries = load_entries(&dir.join(COOLDOWN_QUEUE_FILE));
        // Any entry that was mid-resume when the app crashed/restarted returns to `Queued`.
        for entry in &mut entries {
            if entry.status == CooldownEntryStatus::Resuming {
                entry.status = CooldownEntryStatus::Queued;
            }
        }
        let mut sleep_guard = CooldownSleepGuard::live();
        let now = now_ms();
        recompute_schedule(&mut entries, &policy, now);
        let active_count = count_active(&entries);
        sleep_guard.reconcile(policy.sleep_guard_enabled, active_count);

        Self {
            inner: Mutex::new(QueueInner {
                dir: Some(dir),
                entries,
                policy,
                sleep_guard,
                governor,
                emitter: None,
            }),
            loop_started: AtomicBool::new(false),
        }
    }

    /// Process-wide shared Cooldown Queue instance persisted in Waylode's config dir.
    pub fn shared() -> &'static Arc<Self> {
        static SHARED: OnceLock<Arc<CooldownQueue>> = OnceLock::new();
        SHARED.get_or_init(|| {
            let gov = RateGovernor::shared().clone();
            match crate::workbench::conversation::waylode_config_dir() {
                Some(dir) => Arc::new(Self::open(dir, gov)),
                None => Arc::new(Self::in_memory(gov)),
            }
        })
    }

    /// Attaches a Tauri/test event emitter so queue updates and wakeup dispatches
    /// are pushed to the frontend.
    pub fn set_emitter(&self, emitter: EventEmitter) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.emitter = Some(emitter);
    }

    /// Starts the background 1-second wakeup ticker once per process.
    pub fn start_wakeup_loop(self: &Arc<Self>) {
        if self.loop_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let queue = Arc::clone(self);
        std::thread::Builder::new()
            .name("cooldown-queue-wakeup".to_owned())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_secs(1));
                let _ = queue.tick_due(now_ms());
            })
            .ok();
    }

    /// Returns the current queue snapshot (recomputing fallback eligibility and
    /// reconciling sleep guard against current battery/queue state).
    pub fn snapshot(&self) -> CooldownQueueSnapshot {
        self.snapshot_at(now_ms())
    }

    pub fn snapshot_at(&self, now: u64) -> CooldownQueueSnapshot {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let policy = guard.policy.clone();
        recompute_schedule(&mut guard.entries, &policy, now);
        let active = count_active(&guard.entries);
        guard
            .sleep_guard
            .reconcile(policy.sleep_guard_enabled, active);
        build_snapshot(&guard, now)
    }

    /// Enqueues (or updates) a rate-limited session, persists to disk, updates
    /// stagger slots and sleep guard, and emits `cooldown-queue-updated`.
    pub fn enqueue(&self, req: CooldownEnqueueRequest) -> CooldownEntry {
        self.enqueue_at(req, now_ms())
    }

    pub fn enqueue_at(&self, req: CooldownEnqueueRequest, now: u64) -> CooldownEntry {
        let provider = RateGovernor::canonical_provider(&req.provider);
        let reset_at_ms = req.reset_at_ms.unwrap_or_else(|| {
            let secs = req
                .retry_after_secs
                .filter(|s| *s > 0)
                .unwrap_or(DEFAULT_COOLDOWN_SECS);
            now.saturating_add(secs.saturating_mul(1000))
        });

        let (entry, snap, emitter) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);

            // Deduplicate active entry for the same (session_kind, session_id).
            let existing_idx = guard.entries.iter().position(|e| {
                e.status.is_active()
                    && e.session_kind == req.session_kind
                    && e.session_id == req.session_id
            });

            let id = if let Some(idx) = existing_idx {
                let e = &mut guard.entries[idx];
                e.reset_at_ms = e.reset_at_ms.max(reset_at_ms);
                if req.native_session_id.is_some() {
                    e.native_session_id = req.native_session_id;
                }
                if !req.title.trim().is_empty() {
                    e.title = req.title.trim().chars().take(200).collect();
                }
                if req.model.is_some() {
                    e.model = req.model;
                }
                if req.repo_path.is_some() {
                    e.repo_path = req.repo_path;
                }
                if req.cwd.is_some() {
                    e.cwd = req.cwd;
                }
                if req.permission_mode.is_some() {
                    e.permission_mode = req.permission_mode;
                }
                if req.reason.is_some() {
                    e.reason = req.reason;
                }
                e.status = CooldownEntryStatus::Queued;
                e.last_error = None;
                e.id.clone()
            } else {
                let seq = ENTRY_SEQ.fetch_add(1, Ordering::Relaxed);
                let id = format!("cd-{now}-{seq}");
                let title = {
                    let trimmed = req.title.trim();
                    if trimmed.is_empty() {
                        format!("{provider} session")
                    } else {
                        trimmed.chars().take(200).collect()
                    }
                };
                guard.entries.push(CooldownEntry {
                    id: id.clone(),
                    session_kind: req.session_kind,
                    session_id: req.session_id,
                    native_session_id: req.native_session_id,
                    title,
                    provider,
                    model: req.model,
                    repo_path: req.repo_path,
                    cwd: req.cwd,
                    permission_mode: req.permission_mode,
                    detected_at_ms: now,
                    reset_at_ms,
                    scheduled_resume_at_ms: reset_at_ms,
                    stagger_slot: 1,
                    stagger_offset_secs: 0,
                    status: CooldownEntryStatus::Queued,
                    reason: req.reason,
                    fallback_eligible: false,
                    fallback_target: None,
                    last_error: None,
                });
                if guard.entries.len() > MAX_QUEUE_ROWS {
                    prune_inactive(&mut guard.entries);
                }
                id
            };

            let policy = guard.policy.clone();
            recompute_schedule(&mut guard.entries, &policy, now);
            let active = count_active(&guard.entries);
            guard
                .sleep_guard
                .reconcile(policy.sleep_guard_enabled, active);
            persist_entries(guard.dir.as_deref(), &guard.entries);

            let entry = guard
                .entries
                .iter()
                .find(|e| e.id == id)
                .cloned()
                .expect("just inserted or updated");
            let snap = build_snapshot(&guard, now);
            (entry, snap, guard.emitter.clone())
        };

        emit_snapshot(emitter.as_ref(), &snap);
        entry
    }

    /// Cancels a queued cooldown entry and releases sleep guard if queue is now empty.
    pub fn cancel(&self, entry_id: &str) -> Result<CooldownQueueSnapshot, String> {
        let now = now_ms();
        let (snap, emitter) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(entry) = guard.entries.iter_mut().find(|e| e.id == entry_id) else {
                return Err(format!("Cooldown entry {entry_id:?} not found."));
            };
            entry.status = CooldownEntryStatus::Cancelled;
            let policy = guard.policy.clone();
            recompute_schedule(&mut guard.entries, &policy, now);
            let active = count_active(&guard.entries);
            guard
                .sleep_guard
                .reconcile(policy.sleep_guard_enabled, active);
            persist_entries(guard.dir.as_deref(), &guard.entries);
            (build_snapshot(&guard, now), guard.emitter.clone())
        };
        emit_snapshot(emitter.as_ref(), &snap);
        Ok(snap)
    }

    /// Immediately dispatches a queued entry for resume or fallback handoff.
    pub fn resume_now(
        &self,
        entry_id: &str,
        use_fallback: bool,
    ) -> Result<CooldownResumeDispatch, String> {
        let now = now_ms();
        let (dispatch, snap, emitter) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let policy = guard.policy.clone();
            let Some(entry) = guard.entries.iter_mut().find(|e| e.id == entry_id) else {
                return Err(format!("Cooldown entry {entry_id:?} not found."));
            };
            if !entry.status.is_active() {
                return Err(format!(
                    "Cooldown entry {entry_id:?} is already {:?}.",
                    entry.status
                ));
            }
            entry.status = CooldownEntryStatus::Resuming;
            let action = if use_fallback { "fallback" } else { "resume" }.to_owned();
            let fallback_target = if use_fallback {
                entry.fallback_target.clone().or_else(|| {
                    (policy.fallback_target != "none").then(|| policy.fallback_target.clone())
                })
            } else {
                None
            };
            let entry_clone = entry.clone();
            recompute_schedule(&mut guard.entries, &policy, now);
            let active = count_active(&guard.entries);
            guard
                .sleep_guard
                .reconcile(policy.sleep_guard_enabled, active);
            persist_entries(guard.dir.as_deref(), &guard.entries);

            let dispatch = CooldownResumeDispatch {
                entry: entry_clone,
                action,
                fallback_target,
            };
            (dispatch, build_snapshot(&guard, now), guard.emitter.clone())
        };
        emit_dispatch(emitter.as_ref(), &dispatch);
        emit_snapshot(emitter.as_ref(), &snap);
        Ok(dispatch)
    }

    /// Marks a dispatched entry as completed (`resumed` / `handed_off`) or `failed`.
    pub fn mark_outcome(
        &self,
        entry_id: &str,
        status: CooldownEntryStatus,
        error: Option<String>,
    ) -> Result<CooldownQueueSnapshot, String> {
        let now = now_ms();
        let (snap, emitter) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(entry) = guard.entries.iter_mut().find(|e| e.id == entry_id) else {
                return Err(format!("Cooldown entry {entry_id:?} not found."));
            };
            let provider = entry.provider.clone();
            entry.status = status;
            entry.last_error = error;
            if matches!(
                status,
                CooldownEntryStatus::Resumed | CooldownEntryStatus::HandedOff
            ) {
                guard.governor.record_success(&provider);
            }
            let policy = guard.policy.clone();
            recompute_schedule(&mut guard.entries, &policy, now);
            let active = count_active(&guard.entries);
            guard
                .sleep_guard
                .reconcile(policy.sleep_guard_enabled, active);
            persist_entries(guard.dir.as_deref(), &guard.entries);
            (build_snapshot(&guard, now), guard.emitter.clone())
        };
        emit_snapshot(emitter.as_ref(), &snap);
        Ok(snap)
    }

    /// Updates and persists the fleet cooldown policy, syncing provider caps to
    /// `RateGovernor` and immediately reconciling sleep guard and stagger slots.
    pub fn update_policy(&self, next: CooldownPolicy) -> CooldownQueueSnapshot {
        let now = now_ms();
        let clean = next.sanitized();
        let (snap, emitter) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            for (provider, cap) in &clean.provider_concurrency_caps {
                guard.governor.set_provider_cap(provider, *cap);
            }
            guard.policy = clean.clone();
            recompute_schedule(&mut guard.entries, &clean, now);
            let active = count_active(&guard.entries);
            guard
                .sleep_guard
                .reconcile(clean.sleep_guard_enabled, active);
            if let Some(dir) = guard.dir.as_deref() {
                save_policy(&dir.join(COOLDOWN_POLICY_FILE), &clean);
            }
            persist_entries(guard.dir.as_deref(), &guard.entries);
            (build_snapshot(&guard, now), guard.emitter.clone())
        };
        emit_snapshot(emitter.as_ref(), &snap);
        snap
    }

    /// Evaluates due entries at `now`, respecting `RateGovernor` concurrency caps
    /// and 429 backoffs. Returns all dispatches triggered on this tick.
    pub fn tick_due(&self, now: u64) -> Vec<CooldownResumeDispatch> {
        let (dispatches, snap_opt, emitter) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let policy = guard.policy.clone();
            recompute_schedule(&mut guard.entries, &policy, now);

            // Track how many wakeups per provider we already dispatched on this tick
            // so we stay strictly within `RateGovernor::effective_cap`.
            let mut dispatched_per_provider: HashMap<String, usize> = HashMap::new();
            let mut dispatches = Vec::new();
            let mut changed = false;

            // Collect candidate indices in stagger order (earliest scheduled first).
            let mut candidate_indices: Vec<usize> = guard
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| e.status == CooldownEntryStatus::Queued)
                .map(|(i, _)| i)
                .collect();
            candidate_indices.sort_by_key(|&i| {
                (
                    guard.entries[i].scheduled_resume_at_ms,
                    guard.entries[i].stagger_slot,
                )
            });

            for idx in candidate_indices {
                let entry = &guard.entries[idx];

                // Auto-fallback when explicitly enabled in Auto confirmation mode.
                if policy.fallback_enabled
                    && policy.fallback_confirmation == FallbackConfirmationMode::Auto
                    && entry.fallback_eligible
                    && entry.fallback_target.is_some()
                {
                    let target = entry.fallback_target.clone();
                    let entry_mut = &mut guard.entries[idx];
                    entry_mut.status = CooldownEntryStatus::Resuming;
                    dispatches.push(CooldownResumeDispatch {
                        entry: entry_mut.clone(),
                        action: "fallback".to_owned(),
                        fallback_target: target,
                    });
                    changed = true;
                    continue;
                }

                if entry.scheduled_resume_at_ms > now {
                    continue;
                }

                let provider = entry.provider.clone();
                let already_resuming = guard
                    .entries
                    .iter()
                    .filter(|e| e.provider == provider && e.status == CooldownEntryStatus::Resuming)
                    .count();
                let dispatched_now = *dispatched_per_provider.get(&provider).unwrap_or(&0);
                let cap = guard.governor.effective_cap(&provider);

                // Respect both active RateGovernor permits/backoffs and in-flight resumes.
                if already_resuming + dispatched_now >= cap {
                    continue;
                }
                match guard.governor.try_acquire(&provider) {
                    Ok(_permit) => {
                        // Permit verifies cap & backoff right now; releasing immediately
                        // while `status = Resuming` tracks our concurrency slot until
                        // `mark_outcome` completes.
                        *dispatched_per_provider.entry(provider).or_insert(0) += 1;
                        let entry_mut = &mut guard.entries[idx];
                        entry_mut.status = CooldownEntryStatus::Resuming;
                        dispatches.push(CooldownResumeDispatch {
                            entry: entry_mut.clone(),
                            action: "resume".to_owned(),
                            fallback_target: None,
                        });
                        changed = true;
                    }
                    Err(wait) => {
                        let bump_ms = u64::try_from(wait.retry_after.as_millis())
                            .unwrap_or(1000)
                            .max(1000);
                        let entry_mut = &mut guard.entries[idx];
                        entry_mut.scheduled_resume_at_ms = now.saturating_add(bump_ms);
                        changed = true;
                    }
                }
            }

            let active = count_active(&guard.entries);
            let prev_sleep = guard.sleep_guard.status();
            let next_sleep = guard
                .sleep_guard
                .reconcile(policy.sleep_guard_enabled, active);
            if prev_sleep != next_sleep {
                changed = true;
            }

            let snap_opt = if changed {
                persist_entries(guard.dir.as_deref(), &guard.entries);
                Some(build_snapshot(&guard, now))
            } else {
                None
            };
            (dispatches, snap_opt, guard.emitter.clone())
        };

        for dispatch in &dispatches {
            emit_dispatch(emitter.as_ref(), dispatch);
        }
        if let Some(snap) = snap_opt {
            emit_snapshot(emitter.as_ref(), &snap);
        }
        dispatches
    }
}

fn count_active(entries: &[CooldownEntry]) -> usize {
    entries.iter().filter(|e| e.status.is_active()).count()
}

/// Assigns deterministic per-provider stagger slots (1-based) and computes
/// `scheduled_resume_at_ms` and `fallback_eligible` for every active entry.
fn recompute_schedule(entries: &mut [CooldownEntry], policy: &CooldownPolicy, now: u64) {
    let mut by_provider: HashMap<String, Vec<usize>> = HashMap::new();
    for (idx, entry) in entries.iter().enumerate() {
        if entry.status.is_active() {
            by_provider
                .entry(entry.provider.clone())
                .or_default()
                .push(idx);
        }
    }

    let threshold_ms = policy.fallback_threshold_mins.saturating_mul(60_000);
    let has_fallback_target = policy.fallback_target != "none";

    for indices in by_provider.values_mut() {
        indices.sort_by_key(|&i| (entries[i].reset_at_ms, entries[i].detected_at_ms));
        for (slot_zero, &idx) in indices.iter().enumerate() {
            let slot = slot_zero + 1;
            let offset_secs = (slot_zero as u64).saturating_mul(policy.stagger_interval_secs);
            let entry = &mut entries[idx];
            entry.stagger_slot = slot;
            entry.stagger_offset_secs = offset_secs;
            entry.scheduled_resume_at_ms = entry
                .reset_at_ms
                .saturating_add(offset_secs.saturating_mul(1000));
            let wait_ms = entry.scheduled_resume_at_ms.saturating_sub(now);
            entry.fallback_eligible =
                wait_ms >= threshold_ms && (has_fallback_target || !policy.fallback_enabled);
            entry.fallback_target = if has_fallback_target && wait_ms >= threshold_ms {
                Some(policy.fallback_target.clone())
            } else {
                None
            };
        }
    }
}

fn build_snapshot(guard: &QueueInner, now: u64) -> CooldownQueueSnapshot {
    let mut active_entries: Vec<CooldownEntry> = guard
        .entries
        .iter()
        .filter(|e| e.status.is_active())
        .cloned()
        .collect();
    active_entries.sort_by_key(|e| (e.scheduled_resume_at_ms, e.stagger_slot, e.detected_at_ms));
    let active_count = active_entries.len();
    let next_resume_at_ms = active_entries.first().map(|e| e.scheduled_resume_at_ms);
    CooldownQueueSnapshot {
        entries: active_entries,
        active_count,
        next_resume_at_ms,
        policy: guard.policy.clone(),
        sleep_guard: guard.sleep_guard.status(),
        now_ms: now,
    }
}

fn emit_snapshot(emitter: Option<&EventEmitter>, snap: &CooldownQueueSnapshot) {
    if let Some(emit) = emitter {
        if let Ok(val) = serde_json::to_value(snap) {
            emit(COOLDOWN_UPDATED_EVENT, val);
        }
    }
}

fn emit_dispatch(emitter: Option<&EventEmitter>, dispatch: &CooldownResumeDispatch) {
    if let Some(emit) = emitter {
        if let Ok(val) = serde_json::to_value(dispatch) {
            emit(COOLDOWN_RESUME_EVENT, val);
        }
    }
}

fn prune_inactive(entries: &mut Vec<CooldownEntry>) {
    entries.retain(|e| e.status.is_active());
    if entries.len() > MAX_QUEUE_ROWS {
        let excess = entries.len() - MAX_QUEUE_ROWS;
        entries.drain(0..excess);
    }
}

fn load_entries(path: &Path) -> Vec<CooldownEntry> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(entry) = serde_json::from_str::<CooldownEntry>(trimmed) {
            if entry.status.is_active() {
                out.push(entry);
            }
        }
    }
    if out.len() > MAX_QUEUE_ROWS {
        let excess = out.len() - MAX_QUEUE_ROWS;
        out.drain(0..excess);
    }
    out
}

fn persist_entries(dir: Option<&Path>, entries: &[CooldownEntry]) {
    let Some(dir) = dir else {
        return;
    };
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    let path = dir.join(COOLDOWN_QUEUE_FILE);
    let mut buf = String::new();
    for entry in entries.iter().filter(|e| e.status.is_active()) {
        if let Ok(line) = serde_json::to_string(entry) {
            buf.push_str(&line);
            buf.push('\n');
        }
    }
    let _ = atomic_write(&path, buf.as_bytes());
}

fn load_policy(path: &Path) -> Option<CooldownPolicy> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str::<CooldownPolicy>(&raw)
        .ok()
        .map(CooldownPolicy::sanitized)
}

fn save_policy(path: &Path, policy: &CooldownPolicy) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(bytes) = serde_json::to_vec_pretty(policy) {
        let _ = atomic_write(path, &bytes);
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("cooldown");
    let tmp = path.with_file_name(format!(".{file_name}.{pid}.{seq}.tmp"));
    let mut file = OpenOptions::new().create_new(true).write(true).open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::rate_governor::RateGovernorConfig;
    use tempfile::TempDir;

    fn sample_req(
        kind: CooldownSessionKind,
        id: &str,
        provider: &str,
        reset_at_ms: u64,
    ) -> CooldownEnqueueRequest {
        CooldownEnqueueRequest {
            session_kind: kind,
            session_id: id.to_owned(),
            native_session_id: Some("0d235a3d-03cf-44a9-ad04-effb59321456".to_owned()),
            title: format!("Session {id}"),
            provider: provider.to_owned(),
            model: Some("claude-opus-4-6".to_owned()),
            repo_path: Some("/repo/worktree".to_owned()),
            cwd: Some("/repo/worktree".to_owned()),
            permission_mode: Some("edit".to_owned()),
            retry_after_secs: None,
            reset_at_ms: Some(reset_at_ms),
            reason: Some("HTTP 429 rate limit".to_owned()),
        }
    }

    #[test]
    fn persists_across_restarts_and_restores_pending_entries() {
        let tmp = TempDir::new().unwrap();
        let base_now = 1_700_000_000_000u64;
        let reset = base_now + 60_000;

        {
            let q = CooldownQueue::open(tmp.path().to_path_buf(), RateGovernor::default());
            q.enqueue_at(
                sample_req(CooldownSessionKind::Mavi, "mavi-1", "claude", reset),
                base_now,
            );
            q.enqueue_at(
                sample_req(CooldownSessionKind::Terminal, "term-1", "claude", reset),
                base_now + 10,
            );
            let policy = CooldownPolicy {
                stagger_interval_secs: 20,
                fallback_enabled: true,
                fallback_target: "codex".to_owned(),
                fallback_threshold_mins: 30,
                ..Default::default()
            };
            q.update_policy(policy);
        }

        // Simulate app restart by opening a fresh CooldownQueue against the same directory.
        let restored = CooldownQueue::open(tmp.path().to_path_buf(), RateGovernor::default());
        let snap = restored.snapshot_at(base_now + 100);
        assert_eq!(snap.active_count, 2);
        assert_eq!(snap.policy.stagger_interval_secs, 20);
        assert!(snap.policy.fallback_enabled);
        assert_eq!(snap.policy.fallback_target, "codex");
        assert_eq!(snap.entries[0].stagger_slot, 1);
        assert_eq!(snap.entries[0].stagger_offset_secs, 0);
        assert_eq!(snap.entries[1].stagger_slot, 2);
        assert_eq!(snap.entries[1].stagger_offset_secs, 20);
        assert_eq!(snap.entries[1].scheduled_resume_at_ms, reset + 20_000);
        // Preserves permission mode and worktree boundary.
        assert_eq!(snap.entries[0].permission_mode.as_deref(), Some("edit"));
        assert_eq!(snap.entries[0].repo_path.as_deref(), Some("/repo/worktree"));
    }

    #[test]
    fn fallback_defaults_to_off_and_requires_explicit_opt_in() {
        let policy = CooldownPolicy::default();
        assert!(!policy.fallback_enabled);
        assert_eq!(policy.fallback_target, "none");
        assert_eq!(policy.fallback_confirmation, FallbackConfirmationMode::Ask);
    }

    #[test]
    fn staggered_wakeups_respect_rate_governor_provider_caps() {
        let gov = RateGovernor::new(
            RateGovernorConfig::default()
                .with_default_cap(2)
                .with_provider_cap("claude", 2),
        );
        let q = CooldownQueue::in_memory(gov);
        let now = 1_700_000_000_000u64;
        let reset = now + 10_000;

        // Enqueue 4 Claude sessions with 15s stagger.
        for i in 1..=4 {
            q.enqueue_at(
                sample_req(
                    CooldownSessionKind::Mavi,
                    &format!("t-{i}"),
                    "claude",
                    reset,
                ),
                now + i as u64,
            );
        }

        // Before reset: nothing wakes.
        assert!(q.tick_due(reset - 1).is_empty());

        // At reset: slot 1 wakes (slot 2 is at +15s, slot 3 at +30s, slot 4 at +45s).
        let d1 = q.tick_due(reset);
        assert_eq!(d1.len(), 1);
        assert_eq!(d1[0].entry.session_id, "t-1");

        // At reset + 60s: slots 2, 3, 4 are all past due, but provider cap=2
        // and slot 1 is still Resuming -> only 1 more slot (t-2) may dispatch!
        let d2 = q.tick_due(reset + 60_000);
        assert_eq!(d2.len(), 1);
        assert_eq!(d2[0].entry.session_id, "t-2");

        // Completing t-1 and t-2 frees both cap slots -> t-3 and t-4 dispatch next.
        q.mark_outcome(&d1[0].entry.id, CooldownEntryStatus::Resumed, None)
            .unwrap();
        q.mark_outcome(&d2[0].entry.id, CooldownEntryStatus::Resumed, None)
            .unwrap();
        let d3 = q.tick_due(reset + 61_000);
        assert_eq!(d3.len(), 2);
        let ids: Vec<&str> = d3.iter().map(|d| d.entry.session_id.as_str()).collect();
        assert_eq!(ids, vec!["t-3", "t-4"]);
    }

    #[test]
    fn auto_fallback_dispatches_when_wait_exceeds_threshold_and_enabled() {
        let q = CooldownQueue::in_memory(RateGovernor::default());
        let now = 1_700_000_000_000u64;
        // 2-hour cooldown (> 30m threshold).
        let reset = now + 2 * 3600 * 1000;
        q.enqueue_at(
            sample_req(CooldownSessionKind::Mavi, "urgent-1", "claude", reset),
            now,
        );

        // Default policy has fallback_enabled = false -> does NOT auto-dispatch.
        assert!(q.tick_due(now + 1000).is_empty());

        // Opt in with Auto confirmation -> dispatches fallback handoff immediately.
        q.update_policy(CooldownPolicy {
            fallback_enabled: true,
            fallback_threshold_mins: 30,
            fallback_target: "codex".to_owned(),
            fallback_confirmation: FallbackConfirmationMode::Auto,
            ..Default::default()
        });
        let dispatches = q.tick_due(now + 2000);
        assert_eq!(dispatches.len(), 1);
        assert_eq!(dispatches[0].action, "fallback");
        assert_eq!(dispatches[0].fallback_target.as_deref(), Some("codex"));
    }
}
