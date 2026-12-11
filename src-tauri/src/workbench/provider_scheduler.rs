//! Persistent cross-provider rate scheduler and automatic model fallback engine.
//!
//! Coordinates per-provider cooldown windows, consecutive failure counts,
//! concurrency caps, scheduled auto-resume jobs, and user-approved fallback
//! policies across Mavi threads, terminal swarms (`terminal::orchestrate`),
//! and workbench queues (`workbench::queue_driver`).
//!
//! State is persisted in the workbench profile SQLite store (`workbench.sqlite`)
//! using a forward-only schema migration (`provider_scheduler_schema_version`).
//! If the store is read-only or unavailable, the scheduler degrades cleanly to
//! in-memory [`RateGovernor`] behavior without failing callers.

use super::intake;
use super::rate_governor::{
    RateGovernor, RateLimitWait, RatePermit, DEFAULT_PROVIDER_MAX_CONCURRENT,
};
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Current forward-only schema version for `ProviderScheduler` tables.
pub const PROVIDER_SCHEDULER_SCHEMA_VERSION: i64 = 1;

/// Default maximum automatic retry attempts per scheduled resume job.
pub const DEFAULT_MAX_RESUME_ATTEMPTS: u32 = 5;
/// Hard ceiling on retry attempts so runaway loops are impossible.
pub const MAX_RESUME_ATTEMPTS_CEILING: u32 = 10;
/// Bounds for user-adjusted per-provider concurrency caps.
pub const MIN_PROVIDER_CAP: usize = 1;
pub const MAX_PROVIDER_CAP: usize = 16;

/// Canonical providers surfaced in the Mavi quota strip by default.
pub const DEFAULT_PROVIDERS: [&str; 2] = ["claude", "codex"];

/// Modes allowed on remote SSH threads (mirrors `mavi::SSH_MODES`).
pub const SSH_ALLOWED_MODES: [&str; 3] = ["inspect", "ask", "edit"];

/// Callback invoked whenever scheduler quota state changes (wired in GUI mode
/// to emit `"mavi-provider-quotas"` to the frontend).
pub type QuotaEmitter = Arc<dyn Fn(&ProviderQuotasSnapshot) + Send + Sync>;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// One ordered fallback destination in a provider's fallback policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FallbackTarget {
    /// Target backend id (`claude`, `codex`, `acp`).
    pub backend: String,
    /// Optional target model id or alias (e.g. `gpt-5.3-codex`, `haiku`, `sonnet`).
    pub model: Option<String>,
    /// Human-readable label shown in the recovery dropdown.
    pub label: String,
}

/// Ordered fallback routing policy for one primary provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FallbackPolicy {
    pub primary_backend: String,
    /// Explicit user opt-in for automatic cross-provider switching. Always
    /// defaults to `false` because switching providers changes billing,
    /// privacy boundaries, and tool schemas.
    pub auto_fallback_enabled: bool,
    pub targets: Vec<FallbackTarget>,
}

/// Status of a persisted thread auto-resume job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumeJobStatus {
    Scheduled,
    Paused,
    Running,
    Completed,
    Cancelled,
    Exhausted,
}

impl ResumeJobStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Scheduled => "scheduled",
            Self::Paused => "paused",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Exhausted => "exhausted",
        }
    }

    fn parse(raw: &str) -> Self {
        match raw {
            "scheduled" => Self::Scheduled,
            "paused" => Self::Paused,
            "running" => Self::Running,
            "completed" => Self::Completed,
            "cancelled" => Self::Cancelled,
            "exhausted" => Self::Exhausted,
            _ => Self::Scheduled,
        }
    }

    pub fn is_pending(self) -> bool {
        matches!(self, Self::Scheduled | Self::Paused)
    }
}

/// Persisted auto-resume job for a rate-limited thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResumeJob {
    pub job_id: String,
    pub thread_key: String,
    pub session_id: Option<String>,
    pub provider: String,
    pub model: Option<String>,
    pub worktree_root: Option<String>,
    pub resume_at_ms: u64,
    pub attempt: u32,
    pub max_attempts: u32,
    pub auto_resume: bool,
    pub paused: bool,
    pub status: ResumeJobStatus,
    pub last_error: Option<String>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

/// Unified quota snapshot for one provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderQuotaSnapshot {
    pub provider: String,
    pub label: String,
    pub in_flight: usize,
    pub max_concurrent: usize,
    pub consecutive_429s: u32,
    pub cooldown_until_ms: Option<u64>,
    pub backoff_remaining_ms: u64,
    pub queued_count: usize,
    pub paused: bool,
    pub last_error: Option<String>,
    pub auto_fallback_enabled: bool,
}

/// Full cross-provider quota snapshot sent to the Mavi UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderQuotasSnapshot {
    pub now_ms: u64,
    pub global_paused: bool,
    pub degraded_in_memory: bool,
    pub providers: Vec<ProviderQuotaSnapshot>,
    pub jobs: Vec<ResumeJob>,
    pub policies: Vec<FallbackPolicy>,
}

/// Input to schedule or update a thread's auto-resume job.
#[derive(Debug, Clone)]
pub struct ScheduleResumeInput {
    pub thread_key: String,
    pub session_id: Option<String>,
    pub provider: String,
    pub model: Option<String>,
    pub worktree_root: Option<String>,
    pub resume_at_ms: u64,
    pub auto_resume: bool,
    pub max_attempts: Option<u32>,
    pub last_error: Option<String>,
}

/// Result of safely mapping a thread's permission mode for a fallback target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappedFallbackMode {
    pub mode: String,
    pub acknowledged: bool,
    pub downgraded_from_bypass: bool,
}

/// Maps a permission mode safely across providers for a fallback handoff.
///
/// Guardrails enforced here:
/// 1. SSH threads only allow `inspect`, `ask`, or `edit`, and only support the
///    `claude` backend.
/// 2. Automatic fallback (`is_automatic == true`) NEVER produces `bypass` mode
///    or sets `acknowledged = true`; a thread in `bypass` is safely downgraded
///    to `ask`.
/// 3. Manual fallback without explicit acknowledgement also downgrades `bypass`
///    to `ask` so switching providers never silently escalates or carries over
///    unattended full-access permissions.
/// 4. Target backends (`codex`, `claude`, `acp`) only accept known modes.
pub fn map_permission_mode_for_fallback(
    source_mode: &str,
    target_backend: &str,
    is_remote_ssh: bool,
    is_automatic: bool,
) -> Result<MappedFallbackMode, String> {
    let trimmed = source_mode.trim();
    let backend = RateGovernor::canonical_provider(target_backend);

    if is_remote_ssh {
        if backend != "claude" {
            return Err("Remote SSH threads can only fall back to Claude Code models.".into());
        }
        if !SSH_ALLOWED_MODES.contains(&trimmed) {
            return Err(
                "Waylode's command gate does not run on this host, so a remote thread runs only as Plan only, Ask first or Edit files."
                    .into(),
            );
        }
    }

    let (mapped, downgraded) = match trimmed {
        "inspect" | "ask" | "edit" | "plan" | "preapproved" | "auto_review" => {
            (trimmed.to_owned(), false)
        }
        "bypass" => {
            // Never escalate or silently carry `bypass` into a fallback provider.
            if is_automatic {
                ("ask".to_owned(), true)
            } else {
                ("ask".to_owned(), true)
            }
        }
        other => {
            return Err(format!(
                "Unsupported permission mode '{other}' for fallback to '{backend}'."
            ));
        }
    };

    // Codex does not have a distinct `auto_review` or `preapproved` sandbox;
    // `codex_policy_for_mode` maps both to `(OnRequest, WorkspaceWrite)`, and
    // `plan` to `(Untrusted, ReadOnly)`. Verify membership explicitly so
    // headless callers and GUI callers agree 100%.
    if backend == "codex"
        && !matches!(
            mapped.as_str(),
            "inspect" | "ask" | "plan" | "edit" | "preapproved" | "auto_review"
        )
    {
        return Err(format!("Unsupported permission mode for Codex: {mapped}"));
    }

    Ok(MappedFallbackMode {
        mode: mapped,
        acknowledged: false,
        downgraded_from_bypass: downgraded,
    })
}

/// Builds default ordered fallback policies for `claude`, `codex`, and `acp`,
/// sourcing Claude's known model aliases from `agent_models` semantics.
pub fn default_fallback_policies() -> BTreeMap<String, FallbackPolicy> {
    let mut map = BTreeMap::new();
    map.insert(
        "claude".to_owned(),
        FallbackPolicy {
            primary_backend: "claude".to_owned(),
            auto_fallback_enabled: false,
            targets: vec![
                FallbackTarget {
                    backend: "codex".to_owned(),
                    model: Some("gpt-5.3-codex".to_owned()),
                    label: "Codex (gpt-5.3-codex)".to_owned(),
                },
                FallbackTarget {
                    backend: "claude".to_owned(),
                    model: Some("haiku".to_owned()),
                    label: "Claude Haiku (haiku)".to_owned(),
                },
                FallbackTarget {
                    backend: "claude".to_owned(),
                    model: Some("sonnet".to_owned()),
                    label: "Claude Sonnet (sonnet)".to_owned(),
                },
            ],
        },
    );
    map.insert(
        "codex".to_owned(),
        FallbackPolicy {
            primary_backend: "codex".to_owned(),
            auto_fallback_enabled: false,
            targets: vec![
                FallbackTarget {
                    backend: "claude".to_owned(),
                    model: Some("sonnet".to_owned()),
                    label: "Claude Code (sonnet)".to_owned(),
                },
                FallbackTarget {
                    backend: "claude".to_owned(),
                    model: Some("haiku".to_owned()),
                    label: "Claude Haiku (haiku)".to_owned(),
                },
            ],
        },
    );
    map.insert(
        "acp".to_owned(),
        FallbackPolicy {
            primary_backend: "acp".to_owned(),
            auto_fallback_enabled: false,
            targets: vec![
                FallbackTarget {
                    backend: "claude".to_owned(),
                    model: Some("sonnet".to_owned()),
                    label: "Claude Code (sonnet)".to_owned(),
                },
                FallbackTarget {
                    backend: "codex".to_owned(),
                    model: Some("gpt-5.3-codex".to_owned()),
                    label: "Codex (gpt-5.3-codex)".to_owned(),
                },
            ],
        },
    );
    map
}

pub fn provider_display_label(provider: &str) -> String {
    match RateGovernor::canonical_provider(provider).as_str() {
        "claude" => "Claude Code".to_owned(),
        "codex" => "Codex".to_owned(),
        "acp" => "ACP".to_owned(),
        "agy" => "Antigravity".to_owned(),
        other => other.to_owned(),
    }
}

#[derive(Debug, Clone, Default)]
struct ProviderRecord {
    cooldown_until_ms: Option<u64>,
    consecutive_429s: u32,
    max_concurrent: Option<usize>,
    paused: bool,
    last_error: Option<String>,
    updated_at_ms: u64,
}

struct SchedulerInner {
    db_path: Option<PathBuf>,
    degraded_in_memory: bool,
    global_paused: bool,
    providers: BTreeMap<String, ProviderRecord>,
    jobs: HashMap<String, ResumeJob>,
    policies: BTreeMap<String, FallbackPolicy>,
    /// Active worktree handoff locks enforcing one live local thread per worktree.
    active_handoffs: HashSet<String>,
    emitter: Option<QuotaEmitter>,
}

/// RAII guard for an in-progress worktree fallback handoff. Prevents two
/// concurrent fallback handoffs from racing in the same worktree.
pub struct WorktreeHandoffGuard {
    inner: Arc<Mutex<SchedulerInner>>,
    worktree_root: String,
}

impl Drop for WorktreeHandoffGuard {
    fn drop(&mut self) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.active_handoffs.remove(&self.worktree_root);
    }
}

/// Persistent cross-provider rate scheduler backed by SQLite (`workbench.sqlite`)
/// and synchronized with [`RateGovernor`].
#[derive(Clone)]
pub struct ProviderScheduler {
    governor: RateGovernor,
    inner: Arc<Mutex<SchedulerInner>>,
}

impl ProviderScheduler {
    /// Returns the process-wide shared `ProviderScheduler`, backed by the
    /// default Waylode workbench SQLite profile database (or degrading cleanly
    /// to in-memory mode if unavailable/read-only).
    pub fn shared() -> &'static Self {
        static INSTANCE: OnceLock<ProviderScheduler> = OnceLock::new();
        INSTANCE.get_or_init(|| {
            let path = intake::default_profile_path().ok();
            match path {
                Some(p) => Self::open_with_governor(p, RateGovernor::shared().clone()),
                None => Self::in_memory(RateGovernor::shared().clone()),
            }
        })
    }

    /// Creates an in-memory-only scheduler (useful for tests or degraded fallback).
    pub fn in_memory(governor: RateGovernor) -> Self {
        Self {
            governor,
            inner: Arc::new(Mutex::new(SchedulerInner {
                db_path: None,
                degraded_in_memory: true,
                global_paused: false,
                providers: BTreeMap::new(),
                jobs: HashMap::new(),
                policies: default_fallback_policies(),
                active_handoffs: HashSet::new(),
                emitter: None,
            })),
        }
    }

    /// Opens (or creates and migrates) a `ProviderScheduler` backed by `db_path`.
    /// If `db_path` is read-only or cannot be migrated, degrades cleanly to
    /// in-memory mode while still reading any existing state if readable.
    pub fn open(db_path: impl Into<PathBuf>) -> Self {
        Self::open_with_governor(db_path, RateGovernor::new(Default::default()))
    }

    pub fn open_with_governor(db_path: impl Into<PathBuf>, governor: RateGovernor) -> Self {
        let path = db_path.into();
        let mut inner = SchedulerInner {
            db_path: Some(path.clone()),
            degraded_in_memory: false,
            global_paused: false,
            providers: BTreeMap::new(),
            jobs: HashMap::new(),
            policies: default_fallback_policies(),
            active_handoffs: HashSet::new(),
            emitter: None,
        };

        match open_and_migrate_rw(&path) {
            Ok(conn) => {
                if let Err(err) = load_state_from_conn(&conn, &mut inner) {
                    log::warn!(
                        "provider_scheduler: failed to load state from {}: {err}",
                        path.display()
                    );
                    inner.degraded_in_memory = true;
                }
            }
            Err(rw_err) => {
                log::warn!(
                    "provider_scheduler: store at {} is unavailable/read-only ({rw_err}); degrading to in-memory RateGovernor",
                    path.display()
                );
                inner.degraded_in_memory = true;
                // Attempt a best-effort read-only load so existing cooldowns are still honored.
                if let Ok(ro_conn) = Connection::open_with_flags(
                    &path,
                    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                ) {
                    let _ = load_state_from_conn(&ro_conn, &mut inner);
                }
            }
        }

        // Hydrate active cooldowns and concurrency caps into RateGovernor immediately.
        let now = now_ms();
        for (provider, rec) in &inner.providers {
            if let Some(cap) = rec.max_concurrent {
                governor.set_provider_cap(provider, cap);
            }
            if let Some(until) = rec.cooldown_until_ms {
                if until > now {
                    governor.hydrate_cooldown(
                        provider,
                        Duration::from_millis(until - now),
                        rec.consecutive_429s,
                    );
                }
            }
        }

        Self {
            governor,
            inner: Arc::new(Mutex::new(inner)),
        }
    }

    /// Registers a GUI emitter notified on every state mutation.
    pub fn set_emitter(&self, emitter: QuotaEmitter) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.emitter = Some(emitter);
    }

    pub fn governor(&self) -> &RateGovernor {
        &self.governor
    }

    pub fn is_degraded_in_memory(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .degraded_in_memory
    }

    /// Acquires an exclusive handoff lock for `worktree_root`, ensuring only one
    /// fallback handoff runs in a worktree at a time.
    pub fn try_acquire_worktree_handoff(
        &self,
        worktree_root: &str,
    ) -> Result<WorktreeHandoffGuard, String> {
        let key = worktree_root.trim().to_owned();
        if key.is_empty() {
            return Err("Worktree root cannot be empty.".into());
        }
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if !guard.active_handoffs.insert(key.clone()) {
            return Err("A fallback handoff is already in progress for this worktree.".into());
        }
        Ok(WorktreeHandoffGuard {
            inner: Arc::clone(&self.inner),
            worktree_root: key,
        })
    }

    /// Delegates concurrency/backoff permit acquisition to the synchronized
    /// [`RateGovernor`].
    pub fn acquire_within(
        &self,
        provider: &str,
        timeout: Duration,
    ) -> Result<RatePermit, RateLimitWait> {
        self.governor.acquire_within(provider, timeout)
    }

    pub fn backoff_remaining(&self, provider: &str) -> Option<Duration> {
        self.governor.backoff_remaining(provider)
    }

    pub fn effective_cap(&self, provider: &str) -> usize {
        self.governor.effective_cap(provider)
    }

    /// Records a rate-limit event for `provider`, persists the cooldown window
    /// and failure count to SQLite, and emits an updated quota snapshot.
    pub fn record_rate_limit(
        &self,
        provider: &str,
        retry_after_hint: Option<Duration>,
        error_message: Option<&str>,
    ) -> Duration {
        let key = RateGovernor::canonical_provider(provider);
        let delay = self.governor.record_rate_limit(&key, retry_after_hint);
        let snap_gov = self.governor.snapshot(&key);
        let now = now_ms();
        let delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
        let until_ms = now.saturating_add(delay_ms.max(snap_gov.backoff_remaining_ms));

        let (snapshot, emitter) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let rec = guard.providers.entry(key.clone()).or_default();
            rec.consecutive_429s = snap_gov.consecutive_429s;
            rec.cooldown_until_ms = Some(
                rec.cooldown_until_ms
                    .map_or(until_ms, |prev| prev.max(until_ms)),
            );
            if let Some(msg) = error_message.map(str::trim).filter(|s| !s.is_empty()) {
                rec.last_error = Some(msg.chars().take(300).collect());
            }
            rec.updated_at_ms = now;
            let rec_clone = rec.clone();
            persist_provider_record(&mut guard, &key, &rec_clone);
            (
                build_snapshot(&self.governor, &guard, now),
                guard.emitter.clone(),
            )
        };

        if let Some(emit) = emitter {
            emit(&snapshot);
        }
        delay
    }

    /// Records a clean provider completion, decaying failure counts and clearing
    /// expired cooldowns in both memory and SQLite.
    pub fn record_success(&self, provider: &str) {
        let key = RateGovernor::canonical_provider(provider);
        self.governor.record_success(&key);
        let snap_gov = self.governor.snapshot(&key);
        let now = now_ms();

        let (snapshot, emitter) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let rec = guard.providers.entry(key.clone()).or_default();
            rec.consecutive_429s = snap_gov.consecutive_429s;
            if snap_gov.backoff_remaining_ms == 0 {
                rec.cooldown_until_ms = None;
                rec.last_error = None;
            }
            rec.updated_at_ms = now;
            let rec_clone = rec.clone();
            persist_provider_record(&mut guard, &key, &rec_clone);
            (
                build_snapshot(&self.governor, &guard, now),
                guard.emitter.clone(),
            )
        };

        if let Some(emit) = emitter {
            emit(&snapshot);
        }
    }

    /// Updates a provider's concurrency cap (clamped to `1..=16`) and persists it.
    pub fn set_provider_cap(&self, provider: &str, cap: usize) -> ProviderQuotasSnapshot {
        let key = RateGovernor::canonical_provider(provider);
        let clamped = cap.clamp(MIN_PROVIDER_CAP, MAX_PROVIDER_CAP);
        self.governor.set_provider_cap(&key, clamped);
        let now = now_ms();

        let (snapshot, emitter) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let rec = guard.providers.entry(key.clone()).or_default();
            rec.max_concurrent = Some(clamped);
            rec.updated_at_ms = now;
            let rec_clone = rec.clone();
            persist_provider_record(&mut guard, &key, &rec_clone);
            (
                build_snapshot(&self.governor, &guard, now),
                guard.emitter.clone(),
            )
        };

        if let Some(emit) = emitter {
            emit(&snapshot);
        }
        snapshot
    }

    /// Pauses or resumes auto-resume for a single provider, or globally when
    /// `provider` is `None`.
    pub fn set_auto_resume_paused(
        &self,
        provider: Option<&str>,
        paused: bool,
    ) -> ProviderQuotasSnapshot {
        let now = now_ms();
        let (snapshot, emitter) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            match provider {
                Some(p) => {
                    let key = RateGovernor::canonical_provider(p);
                    let rec = guard.providers.entry(key.clone()).or_default();
                    rec.paused = paused;
                    rec.updated_at_ms = now;
                    let rec_clone = rec.clone();
                    persist_provider_record(&mut guard, &key, &rec_clone);
                }
                None => {
                    guard.global_paused = paused;
                    persist_meta(&mut guard, "global_paused", if paused { "1" } else { "0" });
                }
            }
            (
                build_snapshot(&self.governor, &guard, now),
                guard.emitter.clone(),
            )
        };

        if let Some(emit) = emitter {
            emit(&snapshot);
        }
        snapshot
    }

    /// Schedules (or updates) a persistent auto-resume job for a rate-limited
    /// thread. Enforces bounded retry attempts (`1..=10`).
    pub fn schedule_resume(&self, input: ScheduleResumeInput) -> ResumeJob {
        let key = RateGovernor::canonical_provider(&input.provider);
        let now = now_ms();
        let max_attempts = input
            .max_attempts
            .unwrap_or(DEFAULT_MAX_RESUME_ATTEMPTS)
            .clamp(1, MAX_RESUME_ATTEMPTS_CEILING);
        let job_id = format!("resume:{}", input.thread_key);

        let (job, snapshot, emitter) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let existing = guard.jobs.get(&job_id).cloned();
            let attempt = existing.as_ref().map_or(0, |j| j.attempt);
            let status = if attempt >= max_attempts {
                ResumeJobStatus::Exhausted
            } else if !input.auto_resume {
                ResumeJobStatus::Paused
            } else {
                ResumeJobStatus::Scheduled
            };
            let job = ResumeJob {
                job_id: job_id.clone(),
                thread_key: input.thread_key,
                session_id: input.session_id,
                provider: key,
                model: input.model,
                worktree_root: input.worktree_root,
                resume_at_ms: input.resume_at_ms,
                attempt,
                max_attempts,
                auto_resume: input.auto_resume,
                paused: !input.auto_resume,
                status,
                last_error: input.last_error,
                created_at_ms: existing.as_ref().map_or(now, |j| j.created_at_ms),
                updated_at_ms: now,
            };
            guard.jobs.insert(job_id, job.clone());
            persist_resume_job(&mut guard, &job);
            let snap = build_snapshot(&self.governor, &guard, now);
            (job, snap, guard.emitter.clone())
        };

        if let Some(emit) = emitter {
            emit(&snapshot);
        }
        job
    }

    /// Toggles `auto_resume` for an existing thread's resume job.
    pub fn set_thread_auto_resume(&self, thread_key: &str, auto_resume: bool) -> Option<ResumeJob> {
        let job_id = format!("resume:{thread_key}");
        let now = now_ms();
        let (updated, snapshot, emitter) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let job = guard.jobs.get_mut(&job_id)?;
            if job.status != ResumeJobStatus::Exhausted
                && job.status != ResumeJobStatus::Completed
                && job.status != ResumeJobStatus::Cancelled
            {
                job.auto_resume = auto_resume;
                job.paused = !auto_resume;
                job.status = if auto_resume {
                    ResumeJobStatus::Scheduled
                } else {
                    ResumeJobStatus::Paused
                };
                job.updated_at_ms = now;
            }
            let cloned = job.clone();
            persist_resume_job(&mut guard, &cloned);
            let snap = build_snapshot(&self.governor, &guard, now);
            (cloned, snap, guard.emitter.clone())
        };

        if let Some(emit) = emitter {
            emit(&snapshot);
        }
        Some(updated)
    }

    /// Records a retry attempt on a scheduled job, enforcing bounded retry
    /// limits (`attempt >= max_attempts` transitions to `Exhausted`).
    pub fn record_resume_attempt(&self, thread_key: &str) -> Result<ResumeJob, String> {
        let job_id = format!("resume:{thread_key}");
        let now = now_ms();
        let (result, snapshot, emitter) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(job) = guard.jobs.get_mut(&job_id) else {
                return Err(format!(
                    "No scheduled resume job found for thread '{thread_key}'."
                ));
            };
            if job.attempt >= job.max_attempts {
                job.status = ResumeJobStatus::Exhausted;
                job.auto_resume = false;
                job.updated_at_ms = now;
                let cloned = job.clone();
                persist_resume_job(&mut guard, &cloned);
                let snap = build_snapshot(&self.governor, &guard, now);
                (
                    Err(format!(
                        "Retry limit reached ({}/{}) for thread '{thread_key}'.",
                        cloned.attempt, cloned.max_attempts
                    )),
                    snap,
                    guard.emitter.clone(),
                )
            } else {
                job.attempt = job.attempt.saturating_add(1);
                job.status = if job.attempt >= job.max_attempts {
                    ResumeJobStatus::Exhausted
                } else {
                    ResumeJobStatus::Running
                };
                job.updated_at_ms = now;
                let cloned = job.clone();
                persist_resume_job(&mut guard, &cloned);
                let snap = build_snapshot(&self.governor, &guard, now);
                (Ok(cloned), snap, guard.emitter.clone())
            }
        };

        if let Some(emit) = emitter {
            emit(&snapshot);
        }
        result
    }

    /// Clears a provider's active cooldown and marks a thread's resume job as
    /// triggered immediately (`Retry now`).
    pub fn retry_now(&self, thread_key: &str, provider: &str) -> ProviderQuotasSnapshot {
        let key = RateGovernor::canonical_provider(provider);
        self.governor.clear_cooldown(&key);
        let now = now_ms();
        let job_id = format!("resume:{thread_key}");

        let (snapshot, emitter) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(rec) = guard.providers.get_mut(&key) {
                rec.cooldown_until_ms = None;
                rec.updated_at_ms = now;
                let rec_clone = rec.clone();
                persist_provider_record(&mut guard, &key, &rec_clone);
            }
            if let Some(job) = guard.jobs.get_mut(&job_id) {
                if job.attempt < job.max_attempts {
                    job.attempt = job.attempt.saturating_add(1);
                    job.status = ResumeJobStatus::Completed;
                    job.updated_at_ms = now;
                    let cloned = job.clone();
                    persist_resume_job(&mut guard, &cloned);
                }
            }
            (
                build_snapshot(&self.governor, &guard, now),
                guard.emitter.clone(),
            )
        };

        if let Some(emit) = emitter {
            emit(&snapshot);
        }
        snapshot
    }

    /// Cancels a thread's pending resume job (for example after a manual
    /// fallback handoff to another provider).
    pub fn cancel_resume(&self, thread_key: &str) -> ProviderQuotasSnapshot {
        let job_id = format!("resume:{thread_key}");
        let now = now_ms();
        let (snapshot, emitter) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(job) = guard.jobs.get_mut(&job_id) {
                job.status = ResumeJobStatus::Cancelled;
                job.auto_resume = false;
                job.updated_at_ms = now;
                let cloned = job.clone();
                persist_resume_job(&mut guard, &cloned);
            }
            (
                build_snapshot(&self.governor, &guard, now),
                guard.emitter.clone(),
            )
        };

        if let Some(emit) = emitter {
            emit(&snapshot);
        }
        snapshot
    }

    /// Updates a provider's fallback policy (including explicit user opt-in for
    /// `auto_fallback_enabled` and optional ordered target list).
    pub fn set_fallback_policy(
        &self,
        primary_backend: &str,
        auto_fallback_enabled: bool,
        targets: Option<Vec<FallbackTarget>>,
    ) -> ProviderQuotasSnapshot {
        let key = RateGovernor::canonical_provider(primary_backend);
        let now = now_ms();
        let (snapshot, emitter) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let defaults = default_fallback_policies();
            let entry = guard.policies.entry(key.clone()).or_insert_with(|| {
                defaults.get(&key).cloned().unwrap_or(FallbackPolicy {
                    primary_backend: key.clone(),
                    auto_fallback_enabled: false,
                    targets: Vec::new(),
                })
            });
            entry.auto_fallback_enabled = auto_fallback_enabled;
            if let Some(next_targets) = targets {
                entry.targets = next_targets;
            }
            let policy_clone = entry.clone();
            persist_fallback_policy(&mut guard, &policy_clone, now);
            (
                build_snapshot(&self.governor, &guard, now),
                guard.emitter.clone(),
            )
        };

        if let Some(emit) = emitter {
            emit(&snapshot);
        }
        snapshot
    }

    /// Returns the first healthy fallback target for `primary_backend` when
    /// `auto_fallback_enabled` is explicitly `true` (or always if `manual == true`).
    pub fn select_fallback_target(
        &self,
        primary_backend: &str,
        manual: bool,
    ) -> Option<FallbackTarget> {
        let key = RateGovernor::canonical_provider(primary_backend);
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let policy = guard.policies.get(&key)?;
        if !manual && !policy.auto_fallback_enabled {
            return None;
        }
        for target in &policy.targets {
            let target_key = RateGovernor::canonical_provider(&target.backend);
            // Prefer a target whose backend is not currently cooling down.
            if self.governor.backoff_remaining(&target_key).is_none() {
                return Some(target.clone());
            }
        }
        // If manual, still offer the first configured target even if cooling down.
        if manual {
            policy.targets.first().cloned()
        } else {
            None
        }
    }

    /// Returns a complete, serializable snapshot of all providers, cooldowns,
    /// pending resume jobs, and fallback policies.
    pub fn snapshot(&self) -> ProviderQuotasSnapshot {
        let now = now_ms();
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        build_snapshot(&self.governor, &guard, now)
    }

    /// Returns due scheduled resume jobs whose `resume_at_ms <= now_ms` and
    /// whose provider and global pause flags are not active.
    pub fn due_resume_jobs(&self, at_ms: u64) -> Vec<ResumeJob> {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.global_paused {
            return Vec::new();
        }
        guard
            .jobs
            .values()
            .filter(|job| {
                job.status == ResumeJobStatus::Scheduled
                    && job.auto_resume
                    && !job.paused
                    && job.attempt < job.max_attempts
                    && job.resume_at_ms <= at_ms
                    && !guard.providers.get(&job.provider).is_some_and(|p| p.paused)
            })
            .cloned()
            .collect()
    }
}

fn build_snapshot(
    governor: &RateGovernor,
    inner: &SchedulerInner,
    now: u64,
) -> ProviderQuotasSnapshot {
    let mut keys: Vec<String> = DEFAULT_PROVIDERS.iter().map(|s| (*s).to_owned()).collect();
    for k in inner.providers.keys() {
        if !keys.contains(k) {
            keys.push(k.clone());
        }
    }
    for job in inner.jobs.values() {
        if job.status.is_pending() && !keys.contains(&job.provider) {
            keys.push(job.provider.clone());
        }
    }

    let providers = keys
        .into_iter()
        .map(|provider| {
            let gov_snap = governor.snapshot(&provider);
            let rec = inner.providers.get(&provider);
            let persisted_rem = rec
                .and_then(|r| r.cooldown_until_ms)
                .map(|until| until.saturating_sub(now))
                .unwrap_or(0);
            let backoff_remaining_ms = gov_snap.backoff_remaining_ms.max(persisted_rem);
            let cooldown_until_ms = if backoff_remaining_ms > 0 {
                Some(
                    rec.and_then(|r| r.cooldown_until_ms)
                        .unwrap_or_else(|| now.saturating_add(backoff_remaining_ms)),
                )
            } else {
                None
            };
            let queued_count = inner
                .jobs
                .values()
                .filter(|j| j.provider == provider && j.status.is_pending())
                .count();
            let auto_fallback_enabled = inner
                .policies
                .get(&provider)
                .is_some_and(|p| p.auto_fallback_enabled);

            ProviderQuotaSnapshot {
                label: provider_display_label(&provider),
                provider,
                in_flight: gov_snap.in_flight,
                max_concurrent: rec
                    .and_then(|r| r.max_concurrent)
                    .unwrap_or(gov_snap.max_concurrent.max(DEFAULT_PROVIDER_MAX_CONCURRENT)),
                consecutive_429s: gov_snap
                    .consecutive_429s
                    .max(rec.map_or(0, |r| r.consecutive_429s)),
                cooldown_until_ms,
                backoff_remaining_ms,
                queued_count,
                paused: rec.is_some_and(|r| r.paused),
                last_error: rec.and_then(|r| r.last_error.clone()),
                auto_fallback_enabled,
            }
        })
        .collect();

    let mut jobs: Vec<ResumeJob> = inner
        .jobs
        .values()
        .filter(|j| j.status.is_pending() || j.status == ResumeJobStatus::Exhausted)
        .cloned()
        .collect();
    jobs.sort_by_key(|j| (j.resume_at_ms, j.thread_key.clone()));

    let policies = inner.policies.values().cloned().collect();

    ProviderQuotasSnapshot {
        now_ms: now,
        global_paused: inner.global_paused,
        degraded_in_memory: inner.degraded_in_memory,
        providers,
        jobs,
        policies,
    }
}

// ---------------------------------------------------------------------------
// SQLite forward-only migration & persistence helpers
// ---------------------------------------------------------------------------

fn open_and_migrate_rw(path: &Path) -> Result<Connection, String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create profile dir {}: {e}", parent.display()))?;
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("cannot open sqlite store: {e}"))?;
    conn.busy_timeout(Duration::from_secs(2))
        .map_err(|e| format!("cannot set busy_timeout: {e}"))?;
    migrate_forward(&conn)?;
    Ok(conn)
}

fn migrate_forward(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS provider_scheduler_meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        ",
    )
    .map_err(|e| format!("migration meta table failed: {e}"))?;

    let current_version: i64 = conn
        .query_row(
            "SELECT value FROM provider_scheduler_meta WHERE key = 'schema_version'",
            [],
            |row| {
                let raw: String = row.get(0)?;
                Ok(raw.parse::<i64>().unwrap_or(0))
            },
        )
        .unwrap_or(0);

    if current_version < 1 {
        conn.execute_batch(
            "
            BEGIN IMMEDIATE;
            CREATE TABLE IF NOT EXISTS provider_cooldowns (
                provider TEXT PRIMARY KEY,
                cooldown_until_ms INTEGER,
                consecutive_429s INTEGER NOT NULL DEFAULT 0,
                max_concurrent INTEGER,
                auto_resume_paused INTEGER NOT NULL DEFAULT 0,
                last_error TEXT,
                updated_at_ms INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS provider_resume_jobs (
                job_id TEXT PRIMARY KEY,
                thread_key TEXT NOT NULL,
                session_id TEXT,
                provider TEXT NOT NULL,
                model TEXT,
                worktree_root TEXT,
                resume_at_ms INTEGER NOT NULL,
                attempt INTEGER NOT NULL DEFAULT 0,
                max_attempts INTEGER NOT NULL DEFAULT 5,
                auto_resume INTEGER NOT NULL DEFAULT 1,
                paused INTEGER NOT NULL DEFAULT 0,
                status TEXT NOT NULL,
                last_error TEXT,
                created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_provider_resume_jobs_status
                ON provider_resume_jobs(status, resume_at_ms);
            CREATE TABLE IF NOT EXISTS provider_fallback_policies (
                primary_provider TEXT PRIMARY KEY,
                auto_fallback_enabled INTEGER NOT NULL DEFAULT 0,
                targets_json TEXT NOT NULL,
                updated_at_ms INTEGER NOT NULL
            );
            INSERT OR REPLACE INTO provider_scheduler_meta (key, value)
            VALUES ('schema_version', '1');
            COMMIT;
            ",
        )
        .map_err(|e| format!("migration v1 failed: {e}"))?;
    }
    Ok(())
}

fn load_state_from_conn(conn: &Connection, inner: &mut SchedulerInner) -> Result<(), String> {
    if let Ok(val) = conn.query_row::<String, _, _>(
        "SELECT value FROM provider_scheduler_meta WHERE key = 'global_paused'",
        [],
        |row| row.get(0),
    ) {
        inner.global_paused = val == "1";
    }

    if let Ok(mut stmt) = conn.prepare(
        "SELECT provider, cooldown_until_ms, consecutive_429s, max_concurrent, auto_resume_paused, last_error, updated_at_ms FROM provider_cooldowns",
    ) {
        let rows = stmt
            .query_map([], |row| {
                let provider: String = row.get(0)?;
                let cooldown_until_ms: Option<i64> = row.get(1)?;
                let consecutive_429s: i64 = row.get(2)?;
                let max_concurrent: Option<i64> = row.get(3)?;
                let paused: i64 = row.get(4)?;
                let last_error: Option<String> = row.get(5)?;
                let updated_at_ms: i64 = row.get(6)?;
                Ok((
                    provider,
                    ProviderRecord {
                        cooldown_until_ms: cooldown_until_ms.and_then(|v| u64::try_from(v).ok()),
                        consecutive_429s: u32::try_from(consecutive_429s.max(0)).unwrap_or(0),
                        max_concurrent: max_concurrent
                            .and_then(|v| usize::try_from(v).ok())
                            .map(|v| v.clamp(MIN_PROVIDER_CAP, MAX_PROVIDER_CAP)),
                        paused: paused != 0,
                        last_error,
                        updated_at_ms: u64::try_from(updated_at_ms.max(0)).unwrap_or(0),
                    },
                ))
            })
            .map_err(|e| format!("load provider_cooldowns failed: {e}"))?;
        for row in rows.flatten() {
            inner.providers.insert(row.0, row.1);
        }
    }

    if let Ok(mut stmt) = conn.prepare(
        "SELECT job_id, thread_key, session_id, provider, model, worktree_root, resume_at_ms, attempt, max_attempts, auto_resume, paused, status, last_error, created_at_ms, updated_at_ms FROM provider_resume_jobs WHERE status IN ('scheduled', 'paused', 'exhausted')",
    ) {
        let rows = stmt
            .query_map([], |row| {
                let status_str: String = row.get(11)?;
                Ok(ResumeJob {
                    job_id: row.get(0)?,
                    thread_key: row.get(1)?,
                    session_id: row.get(2)?,
                    provider: row.get(3)?,
                    model: row.get(4)?,
                    worktree_root: row.get(5)?,
                    resume_at_ms: u64::try_from(row.get::<_, i64>(6)?.max(0)).unwrap_or(0),
                    attempt: u32::try_from(row.get::<_, i64>(7)?.max(0)).unwrap_or(0),
                    max_attempts: u32::try_from(row.get::<_, i64>(8)?.max(1))
                        .unwrap_or(DEFAULT_MAX_RESUME_ATTEMPTS),
                    auto_resume: row.get::<_, i64>(9)? != 0,
                    paused: row.get::<_, i64>(10)? != 0,
                    status: ResumeJobStatus::parse(&status_str),
                    last_error: row.get(12)?,
                    created_at_ms: u64::try_from(row.get::<_, i64>(13)?.max(0)).unwrap_or(0),
                    updated_at_ms: u64::try_from(row.get::<_, i64>(14)?.max(0)).unwrap_or(0),
                })
            })
            .map_err(|e| format!("load provider_resume_jobs failed: {e}"))?;
        for job in rows.flatten() {
            inner.jobs.insert(job.job_id.clone(), job);
        }
    }

    if let Ok(mut stmt) = conn.prepare(
        "SELECT primary_provider, auto_fallback_enabled, targets_json FROM provider_fallback_policies",
    ) {
        let rows = stmt
            .query_map([], |row| {
                let primary_backend: String = row.get(0)?;
                let auto_fallback_enabled: i64 = row.get(1)?;
                let targets_json: String = row.get(2)?;
                let targets: Vec<FallbackTarget> =
                    serde_json::from_str(&targets_json).unwrap_or_default();
                Ok(FallbackPolicy {
                    primary_backend,
                    auto_fallback_enabled: auto_fallback_enabled != 0,
                    targets,
                })
            })
            .map_err(|e| format!("load provider_fallback_policies failed: {e}"))?;
        for policy in rows.flatten() {
            inner.policies.insert(policy.primary_backend.clone(), policy);
        }
    }

    Ok(())
}

fn with_rw_conn(
    inner: &mut SchedulerInner,
    op: impl FnOnce(&Connection) -> Result<(), rusqlite::Error>,
) {
    if inner.degraded_in_memory {
        return;
    }
    let Some(path) = inner.db_path.clone() else {
        inner.degraded_in_memory = true;
        return;
    };
    match open_and_migrate_rw(&path) {
        Ok(conn) => {
            if let Err(err) = op(&conn) {
                log::warn!(
                    "provider_scheduler: write failed on {} ({err}); degrading to in-memory mode",
                    path.display()
                );
                inner.degraded_in_memory = true;
            }
        }
        Err(err) => {
            log::warn!(
                "provider_scheduler: reopen failed on {} ({err}); degrading to in-memory mode",
                path.display()
            );
            inner.degraded_in_memory = true;
        }
    }
}

fn persist_meta(inner: &mut SchedulerInner, key: &str, value: &str) {
    with_rw_conn(inner, |conn| {
        conn.execute(
            "INSERT OR REPLACE INTO provider_scheduler_meta (key, value) VALUES (?1, ?2)",
            params![key, value],
        )?;
        Ok(())
    });
}

fn persist_provider_record(inner: &mut SchedulerInner, provider: &str, rec: &ProviderRecord) {
    with_rw_conn(inner, |conn| {
        conn.execute(
            "INSERT OR REPLACE INTO provider_cooldowns
             (provider, cooldown_until_ms, consecutive_429s, max_concurrent, auto_resume_paused, last_error, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                provider,
                rec.cooldown_until_ms.map(|v| v as i64),
                rec.consecutive_429s as i64,
                rec.max_concurrent.map(|v| v as i64),
                if rec.paused { 1i64 } else { 0i64 },
                rec.last_error.as_deref(),
                rec.updated_at_ms as i64,
            ],
        )?;
        Ok(())
    });
}

fn persist_resume_job(inner: &mut SchedulerInner, job: &ResumeJob) {
    with_rw_conn(inner, |conn| {
        conn.execute(
            "INSERT OR REPLACE INTO provider_resume_jobs
             (job_id, thread_key, session_id, provider, model, worktree_root, resume_at_ms, attempt, max_attempts, auto_resume, paused, status, last_error, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                &job.job_id,
                &job.thread_key,
                job.session_id.as_deref(),
                &job.provider,
                job.model.as_deref(),
                job.worktree_root.as_deref(),
                job.resume_at_ms as i64,
                job.attempt as i64,
                job.max_attempts as i64,
                if job.auto_resume { 1i64 } else { 0i64 },
                if job.paused { 1i64 } else { 0i64 },
                job.status.as_str(),
                job.last_error.as_deref(),
                job.created_at_ms as i64,
                job.updated_at_ms as i64,
            ],
        )?;
        Ok(())
    });
}

fn persist_fallback_policy(
    inner: &mut SchedulerInner,
    policy: &FallbackPolicy,
    updated_at_ms: u64,
) {
    let targets_json = serde_json::to_string(&policy.targets).unwrap_or_else(|_| "[]".to_owned());
    with_rw_conn(inner, |conn| {
        conn.execute(
            "INSERT OR REPLACE INTO provider_fallback_policies
             (primary_provider, auto_fallback_enabled, targets_json, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                &policy.primary_backend,
                if policy.auto_fallback_enabled {
                    1i64
                } else {
                    0i64
                },
                &targets_json,
                updated_at_ms as i64,
            ],
        )?;
        Ok(())
    });
}
