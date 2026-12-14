//! Host-wide Execution Supervisor with Persistent Policy Ledger.
//!
//! Governs every live coding agent across GitPulse (Mavi Claude, Mavi Codex,
//! Mavi ACP, direct `AcpClient`, orchestrated terminal trees, and Manvi
//! managed runs) with:
//! - Normalized, non-blocking telemetry ingestion (heartbeats, tool-call hashes,
//!   turn counts, cost deltas, and interactive approval states).
//! - Hierarchical parent-child tree budgets (aggregate turns and USD across up
//!   to 24 orchestrated children).
//! - A single central watchdog timer detecting silent stalls (respecting
//!   interactive approval states), repeated-tool loops, and burn-rate spikes.
//! - Persistent policy ledger (`execution-policy-ledger.v1.json`) integrated
//!   with `SessionLedger` and migrating `SpendBreakerConfig`, preserving paused
//!   guardrail state and override approvals across restarts.

pub mod policy;
pub mod telemetry;

#[cfg(test)]
mod tests;

pub use policy::{
    load_migrated_spend_breaker_config, sync_spend_breaker_into_policy_ledger, GuardrailPolicy,
    OverrideApproval, OverrideScope, PausedSessionSnapshot, PolicyLedgerStore, SupervisedAgentKind,
    TripCause, TripRecord, POLICY_LEDGER_FILE, POLICY_LEDGER_VERSION,
};
pub use telemetry::{
    extract_mavi_tool_calls, hash_tool_call, now_ms, ApprovalState, TelemetryEvent,
    TelemetrySender, TELEMETRY_CHANNEL_CAPACITY,
};

use crate::terminal::session_ledger::SessionLedger;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// Default watchdog polling cadence in production.
pub const WATCHDOG_TICK_INTERVAL: Duration = Duration::from_secs(1);

/// Graceful control action dispatched by the supervisor when a guardrail trips.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlAction {
    Interrupt { reason: String },
    Cancel { reason: String },
    Pause { reason: String },
}

/// Callback invoked by the supervisor to gracefully interrupt/cancel a backend.
pub type ControlCallback = Arc<dyn Fn(ControlAction) + Send + Sync>;

/// Registration payload for a live agent session.
pub struct SessionRegistration {
    pub session_id: String,
    pub parent_session_id: Option<String>,
    pub agent_kind: SupervisedAgentKind,
    pub launcher: String,
    pub repo_path: Option<String>,
    pub ledger_row_id: Option<String>,
    pub control: Option<ControlCallback>,
}

/// Live telemetry snapshot for a single supervised session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SupervisedSessionView {
    pub session_id: String,
    pub root_session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    pub agent_kind: SupervisedAgentKind,
    pub launcher: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger_row_id: Option<String>,
    pub approval_state: ApprovalState,
    pub turns: u32,
    pub cost_usd: f64,
    pub total_tool_calls: u64,
    pub max_repeated_tool_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_tool_name: Option<String>,
    pub burn_rate_usd_per_min: f64,
    pub last_heartbeat_ms: u64,
    pub registered_at_ms: u64,
    pub paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_trip_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
    pub extra_turns_granted: u32,
    pub extra_usd_granted: f64,
    pub extra_stall_secs_granted: u64,
}

/// Aggregate tree-level spend, turns, and loop telemetry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TreeTelemetryView {
    pub root_session_id: String,
    pub active_sessions: usize,
    pub total_sessions: usize,
    pub combined_turns: u32,
    pub combined_cost_usd: f64,
    pub effective_tree_turn_cap: Option<u32>,
    pub effective_tree_usd_cap: Option<f64>,
    pub paused: bool,
    pub sessions: Vec<SupervisedSessionView>,
    pub trips: Vec<TripRecord>,
    pub overrides: Vec<OverrideApproval>,
}

/// High-level supervisor status snapshot returned to the UI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SupervisorStatusView {
    pub policy: GuardrailPolicy,
    pub watchdog_running: bool,
    pub registered_sessions: usize,
    pub active_sessions: usize,
    pub paused_sessions: usize,
    pub today_cost_usd: f64,
    pub dropped_telemetry_events: u64,
    pub sessions: Vec<SupervisedSessionView>,
}

/// Tripped/paused session view combining live state and persisted ledger snapshots.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrippedSessionView {
    pub session_id: String,
    pub root_session_id: String,
    pub agent_kind: SupervisedAgentKind,
    pub launcher: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger_row_id: Option<String>,
    pub trip_id: String,
    pub cause: TripCause,
    pub reason: String,
    pub paused_at_ms: u64,
    pub turns: u32,
    pub cost_usd: f64,
    pub tree_turns: u32,
    pub tree_cost_usd: f64,
    pub live: bool,
    pub overrides: Vec<OverrideApproval>,
}

/// Request payload for granting a scoped guardrail override.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GrantOverrideRequest {
    pub session_id: String,
    #[serde(default)]
    pub trip_id: Option<String>,
    pub scope: OverrideScope,
    pub reason: String,
    #[serde(default)]
    pub approved_by: Option<String>,
}

/// Outcome of resuming a paused session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResumeSessionResult {
    pub session_id: String,
    pub root_session_id: String,
    pub resumed_live: bool,
    pub restored_from_ledger: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger_row_id: Option<String>,
    pub extra_turns_granted: u32,
    pub extra_usd_granted: f64,
}

struct LiveSession {
    session_id: String,
    parent_session_id: Option<String>,
    root_session_id: String,
    agent_kind: SupervisedAgentKind,
    launcher: String,
    repo_path: Option<String>,
    ledger_row_id: Option<String>,
    approval_state: ApprovalState,
    turns: u32,
    cost_usd: f64,
    total_tool_calls: u64,
    recent_tools: VecDeque<(String, String)>,
    last_tool_name: Option<String>,
    burn_samples: VecDeque<(u64, f64)>,
    last_heartbeat_ms: u64,
    registered_at_ms: u64,
    paused: bool,
    active_trip_id: Option<String>,
    pause_reason: Option<String>,
    extra_turns_granted: u32,
    extra_usd_granted: f64,
    extra_stall_secs_granted: u64,
    control: Option<ControlCallback>,
}

impl LiveSession {
    fn max_repeated_tool_count(&self) -> u32 {
        let mut counts: HashMap<&str, u32> = HashMap::new();
        let mut max_count = 0u32;
        for (_, hash) in &self.recent_tools {
            let entry = counts.entry(hash.as_str()).or_insert(0);
            *entry += 1;
            if *entry > max_count {
                max_count = *entry;
            }
        }
        max_count
    }

    fn current_burn_rate(&self, now: u64, window_secs: u64) -> f64 {
        let window_ms = window_secs.saturating_mul(1000).max(1000);
        let cutoff = now.saturating_sub(window_ms);
        let window_usd: f64 = self
            .burn_samples
            .iter()
            .filter(|(ts, _)| *ts >= cutoff)
            .map(|(_, usd)| *usd)
            .sum();
        if window_usd <= 0.0 {
            return 0.0;
        }
        let mins = (window_secs as f64) / 60.0;
        if mins <= 0.0 {
            window_usd
        } else {
            window_usd / mins
        }
    }

    fn view(&self, now: u64, burn_window_secs: u64) -> SupervisedSessionView {
        SupervisedSessionView {
            session_id: self.session_id.clone(),
            root_session_id: self.root_session_id.clone(),
            parent_session_id: self.parent_session_id.clone(),
            agent_kind: self.agent_kind,
            launcher: self.launcher.clone(),
            repo_path: self.repo_path.clone(),
            ledger_row_id: self.ledger_row_id.clone(),
            approval_state: self.approval_state,
            turns: self.turns,
            cost_usd: self.cost_usd,
            total_tool_calls: self.total_tool_calls,
            max_repeated_tool_count: self.max_repeated_tool_count(),
            last_tool_name: self.last_tool_name.clone(),
            burn_rate_usd_per_min: self.current_burn_rate(now, burn_window_secs),
            last_heartbeat_ms: self.last_heartbeat_ms,
            registered_at_ms: self.registered_at_ms,
            paused: self.paused,
            active_trip_id: self.active_trip_id.clone(),
            pause_reason: self.pause_reason.clone(),
            extra_turns_granted: self.extra_turns_granted,
            extra_usd_granted: self.extra_usd_granted,
            extra_stall_secs_granted: self.extra_stall_secs_granted,
        }
    }
}

#[derive(Default)]
struct TreeOverrideBudget {
    extra_turns: u32,
    extra_usd: f64,
}

struct SupervisorState {
    sessions: HashMap<String, LiveSession>,
    /// Maps `root_session_id` -> set of all member `session_id`s in that tree.
    trees: HashMap<String, HashSet<String>>,
    /// Tree-level additive overrides granted for a root session tree.
    tree_overrides: HashMap<String, TreeOverrideBudget>,
    /// Cumulative daily USD cost tracked across all sessions in this host process.
    today_cost_usd: f64,
}

impl Default for SupervisorState {
    fn default() -> Self {
        Self {
            sessions: HashMap::new(),
            trees: HashMap::new(),
            tree_overrides: HashMap::new(),
            today_cost_usd: 0.0,
        }
    }
}

/// Host-wide centralized execution supervisor backed by `SessionLedger` and
/// `PolicyLedgerStore`.
pub struct ExecutionSupervisor {
    state: Mutex<SupervisorState>,
    policy_store: Mutex<PolicyLedgerStore>,
    ledger: Arc<SessionLedger>,
    telemetry_tx: TelemetrySender,
    telemetry_rx: Mutex<Option<Receiver<TelemetryEvent>>>,
    watchdog_running: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    seq: AtomicU64,
    clock: Arc<dyn Fn() -> u64 + Send + Sync>,
}

static GLOBAL_SUPERVISOR: OnceLock<Arc<ExecutionSupervisor>> = OnceLock::new();

impl ExecutionSupervisor {
    /// Returns the process-wide supervisor singleton, initializing it from the
    /// default config directory and `SessionLedger::for_app()` on first access.
    pub fn global() -> &'static Arc<Self> {
        GLOBAL_SUPERVISOR.get_or_init(|| {
            let config_dir = crate::insights::spend::effective_config_dir();
            let ledger = Arc::new(SessionLedger::for_app());
            Arc::new(Self::open(config_dir, ledger))
        })
    }

    /// Creates an isolated in-memory supervisor (for unit/integration tests).
    pub fn in_memory() -> Arc<Self> {
        Self::with_clock(
            None,
            Arc::new(SessionLedger::in_memory()),
            TELEMETRY_CHANNEL_CAPACITY,
            Arc::new(now_ms),
        )
    }

    /// Opens a supervisor backed by `config_dir` (for `execution-policy-ledger.v1.json`)
    /// and `ledger`.
    pub fn open(config_dir: Option<PathBuf>, ledger: Arc<SessionLedger>) -> Self {
        Self::new_inner(
            config_dir,
            ledger,
            TELEMETRY_CHANNEL_CAPACITY,
            Arc::new(now_ms),
        )
    }

    /// Creates a supervisor with a custom clock and telemetry channel capacity
    /// (for deterministic testing of stalls, burn rates, and backpressure).
    pub fn with_clock(
        config_dir: Option<PathBuf>,
        ledger: Arc<SessionLedger>,
        channel_capacity: usize,
        clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    ) -> Arc<Self> {
        Arc::new(Self::new_inner(config_dir, ledger, channel_capacity, clock))
    }

    fn new_inner(
        config_dir: Option<PathBuf>,
        ledger: Arc<SessionLedger>,
        channel_capacity: usize,
        clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    ) -> Self {
        let store = match config_dir.or_else(|| ledger.config_dir()) {
            Some(dir) => PolicyLedgerStore::open_in_dir(dir),
            None => PolicyLedgerStore::in_memory(),
        };
        let (telemetry_tx, telemetry_rx) = TelemetrySender::new(channel_capacity);
        Self {
            state: Mutex::new(SupervisorState::default()),
            policy_store: Mutex::new(store),
            ledger,
            telemetry_tx,
            telemetry_rx: Mutex::new(Some(telemetry_rx)),
            watchdog_running: Arc::new(AtomicBool::new(false)),
            stop_flag: Arc::new(AtomicBool::new(false)),
            seq: AtomicU64::new(1),
            clock,
        }
    }

    /// Returns a clone of the non-blocking telemetry sender.
    pub fn telemetry(&self) -> TelemetrySender {
        self.telemetry_tx.clone()
    }

    /// Emits a normalized telemetry event without blocking the caller.
    pub fn emit(&self, event: TelemetryEvent) -> bool {
        self.telemetry_tx.try_emit(event)
    }

    /// Starts the single central background telemetry ingestion + watchdog timer.
    /// Calling this multiple times is idempotent.
    pub fn start_watchdog(self: &Arc<Self>) {
        self.start_watchdog_with_interval(WATCHDOG_TICK_INTERVAL);
    }

    /// Starts the central watchdog loop with a custom tick interval.
    pub fn start_watchdog_with_interval(self: &Arc<Self>, interval: Duration) {
        if self
            .watchdog_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let sup = Arc::clone(self);
        let running = Arc::clone(&self.watchdog_running);
        let stop = Arc::clone(&self.stop_flag);
        let tick = interval.max(Duration::from_millis(10));
        let spawn_res = crate::supervisor::spawn_one_of_many(
            "execution-supervisor-watchdog",
            "execution-supervisor",
            move || {
                while !stop.load(Ordering::Acquire) {
                    sup.drain_telemetry();
                    let now = (sup.clock)();
                    sup.evaluate_watchdog_at(now);
                    std::thread::sleep(tick);
                }
                running.store(false, Ordering::Release);
            },
        );
        if let Err(err) = spawn_res {
            log::warn!(
                target: "execution_supervisor",
                "failed to start execution supervisor watchdog: {err}"
            );
            self.watchdog_running.store(false, Ordering::Release);
        }
    }

    /// Signals the background watchdog loop to stop (primarily for tests).
    pub fn stop_watchdog(&self) {
        self.stop_flag.store(true, Ordering::Release);
    }

    fn next_id(&self, prefix: &str) -> String {
        let n = self.seq.fetch_add(1, Ordering::Relaxed);
        format!("{prefix}-{}-{n}", (self.clock)())
    }

    /// Resolves the transitive root session id for `parent_session_id`.
    fn resolve_root_locked(
        sessions: &HashMap<String, LiveSession>,
        session_id: &str,
        parent_session_id: Option<&str>,
    ) -> String {
        let Some(mut cursor) = parent_session_id.map(str::to_owned) else {
            return session_id.to_owned();
        };
        let mut seen = HashSet::new();
        seen.insert(session_id.to_owned());
        while seen.insert(cursor.clone()) {
            if let Some(parent) = sessions.get(&cursor) {
                if let Some(grandparent) = &parent.parent_session_id {
                    cursor = grandparent.clone();
                    continue;
                }
                return parent.root_session_id.clone();
            }
            return cursor;
        }
        cursor
    }

    /// Registers a live agent session with the supervisor.
    ///
    /// If the persistent policy ledger holds a paused snapshot for `session_id`
    /// from before a restart, the paused state and accumulated turns/cost/overrides
    /// are automatically restored.
    pub fn register_session(&self, reg: SessionRegistration) -> SupervisedSessionView {
        let now = (self.clock)();
        let restored = {
            let store = self
                .policy_store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.data().paused_sessions.get(&reg.session_id).cloned()
        };
        let burn_window_secs = self.policy().burn_rate_window_secs;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let root_id = Self::resolve_root_locked(
            &state.sessions,
            &reg.session_id,
            reg.parent_session_id.as_deref(),
        );
        let (
            turns,
            cost_usd,
            paused,
            active_trip_id,
            pause_reason,
            extra_turns,
            extra_usd,
            extra_stall,
        ) = if let Some(snap) = restored {
            (
                snap.turns,
                snap.cost_usd,
                true,
                Some(snap.trip_id),
                Some(snap.reason),
                snap.extra_turns_granted,
                snap.extra_usd_granted,
                snap.extra_stall_secs_granted,
            )
        } else {
            (0, 0.0, false, None, None, 0, 0.0, 0)
        };
        let approval_state = if paused {
            ApprovalState::Paused
        } else {
            ApprovalState::Active
        };
        let live = LiveSession {
            session_id: reg.session_id.clone(),
            parent_session_id: reg.parent_session_id,
            root_session_id: root_id.clone(),
            agent_kind: reg.agent_kind,
            launcher: reg.launcher,
            repo_path: reg.repo_path,
            ledger_row_id: reg.ledger_row_id,
            approval_state,
            turns,
            cost_usd,
            total_tool_calls: 0,
            recent_tools: VecDeque::new(),
            last_tool_name: None,
            burn_samples: VecDeque::new(),
            last_heartbeat_ms: now,
            registered_at_ms: now,
            paused,
            active_trip_id,
            pause_reason,
            extra_turns_granted: extra_turns,
            extra_usd_granted: extra_usd,
            extra_stall_secs_granted: extra_stall,
            control: reg.control,
        };
        let view = live.view(now, burn_window_secs);
        state.sessions.insert(reg.session_id.clone(), live);
        state
            .trees
            .entry(root_id)
            .or_default()
            .insert(reg.session_id);
        view
    }

    /// Marks a session as ended while retaining its turns and cost for tree
    /// budget accounting.
    pub fn mark_session_ended(&self, session_id: &str) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(sess) = state.sessions.get_mut(session_id) {
            sess.approval_state = ApprovalState::Ended;
            sess.control = None;
        }
    }

    /// Checks whether a session or its parent tree is currently paused by a
    /// guardrail. Used to refuse new turns or new child spawns until overridden.
    pub fn check_session_allowed(&self, session_id: &str) -> Result<(), String> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(sess) = state.sessions.get(session_id) {
            if sess.paused {
                let reason = sess
                    .pause_reason
                    .as_deref()
                    .unwrap_or("Execution guardrail tripped.");
                return Err(format!(
                    "Session '{session_id}' is paused by execution supervisor: {reason} Approve an override to resume."
                ));
            }
            let root = &sess.root_session_id;
            if let Some(members) = state.trees.get(root) {
                if members
                    .iter()
                    .filter_map(|id| state.sessions.get(id))
                    .any(|m| m.paused)
                {
                    return Err(format!(
                        "Execution tree '{root}' is paused by execution supervisor. Approve an override to resume."
                    ));
                }
            }
        }
        drop(state);

        let store = self
            .policy_store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(snap) = store.data().paused_sessions.get(session_id) {
            return Err(format!(
                "Session '{session_id}' is paused by execution supervisor: {} Approve an override to resume.",
                snap.reason
            ));
        }
        if store
            .data()
            .paused_sessions
            .values()
            .any(|snap| snap.root_session_id == session_id)
        {
            return Err(format!(
                "Execution tree '{session_id}' is paused by execution supervisor. Approve an override to resume."
            ));
        }
        Ok(())
    }

    /// Checks whether a parent orchestrator is permitted to spawn another child.
    pub fn check_tree_allowed(&self, parent_session_id: &str) -> Result<(), String> {
        self.check_session_allowed(parent_session_id)?;
        let policy = self.policy();
        if !policy.enabled {
            return Ok(());
        }
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let root_id =
            Self::resolve_root_locked(&state.sessions, parent_session_id, Some(parent_session_id));
        let (tree_turns, tree_cost) = Self::tree_totals_locked(&state, &root_id);
        let tree_ov = state.tree_overrides.get(&root_id);
        let extra_turns = tree_ov.map_or(0, |o| o.extra_turns);
        let extra_usd = tree_ov.map_or(0.0, |o| o.extra_usd);
        if let Some(cap) = policy.tree_max_turns {
            let effective = cap.saturating_add(extra_turns);
            if tree_turns >= effective {
                return Err(format!(
                    "Execution tree '{root_id}' reached aggregate turn cap ({tree_turns}/{effective} turns); approve an override before spawning another child."
                ));
            }
        }
        if let Some(cap) = policy.tree_cap_usd {
            let effective = cap + extra_usd;
            if tree_cost >= effective {
                return Err(format!(
                    "Execution tree '{root_id}' reached aggregate spend cap (${tree_cost:.2}/${effective:.2}); approve an override before spawning another child."
                ));
            }
        }
        Ok(())
    }

    /// Drains all currently queued telemetry events and evaluates guardrails.
    pub fn drain_telemetry(&self) -> usize {
        let mut drained = Vec::new();
        {
            let rx_guard = self
                .telemetry_rx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(rx) = rx_guard.as_ref() {
                while let Ok(ev) = rx.try_recv() {
                    drained.push(ev);
                }
            }
        }
        let count = drained.len();
        for ev in drained {
            self.process_event(ev);
        }
        count
    }

    /// Processes a single normalized telemetry event and dispatches any
    /// resulting graceful cancel/interrupt callbacks outside internal locks.
    pub fn process_event(&self, event: TelemetryEvent) {
        let policy = self.policy();
        let dispatches = self.apply_event_locked(event, &policy);
        for (cb, action) in dispatches {
            cb(action);
        }
    }

    fn tree_totals_locked(state: &SupervisorState, root_id: &str) -> (u32, f64) {
        let Some(members) = state.trees.get(root_id) else {
            return (0, 0.0);
        };
        let mut turns = 0u32;
        let mut cost = 0.0f64;
        for id in members {
            if let Some(s) = state.sessions.get(id) {
                turns = turns.saturating_add(s.turns);
                cost += s.cost_usd;
            }
        }
        (turns, cost)
    }

    fn apply_event_locked(
        &self,
        event: TelemetryEvent,
        policy: &GuardrailPolicy,
    ) -> Vec<(ControlCallback, ControlAction)> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let (session_id, at_ms, trip_cause) = match event {
            TelemetryEvent::Heartbeat {
                session_id, at_ms, ..
            } => {
                if let Some(s) = state.sessions.get_mut(&session_id) {
                    s.last_heartbeat_ms = s.last_heartbeat_ms.max(at_ms);
                    if s.approval_state == ApprovalState::Idle && !s.paused {
                        s.approval_state = ApprovalState::Active;
                    }
                }
                return Vec::new();
            }
            TelemetryEvent::ApprovalStateChanged {
                session_id,
                waiting_approval,
                at_ms,
            } => {
                if let Some(s) = state.sessions.get_mut(&session_id) {
                    s.last_heartbeat_ms = s.last_heartbeat_ms.max(at_ms);
                    if !s.paused && s.approval_state != ApprovalState::Ended {
                        s.approval_state = if waiting_approval {
                            ApprovalState::WaitingApproval
                        } else {
                            ApprovalState::Active
                        };
                    }
                }
                return Vec::new();
            }
            TelemetryEvent::SessionEnded { session_id, at_ms } => {
                if let Some(s) = state.sessions.get_mut(&session_id) {
                    s.last_heartbeat_ms = s.last_heartbeat_ms.max(at_ms);
                    s.approval_state = ApprovalState::Ended;
                    s.control = None;
                }
                return Vec::new();
            }
            TelemetryEvent::ToolCall {
                session_id,
                tool_name,
                tool_hash,
                at_ms,
            } => {
                let mut cause = None;
                if let Some(s) = state.sessions.get_mut(&session_id) {
                    s.last_heartbeat_ms = s.last_heartbeat_ms.max(at_ms);
                    s.total_tool_calls = s.total_tool_calls.saturating_add(1);
                    s.last_tool_name = Some(tool_name.clone());
                    let window = policy.repeated_tool_window.max(1);
                    s.recent_tools
                        .push_back((tool_name.clone(), tool_hash.clone()));
                    while s.recent_tools.len() > window {
                        s.recent_tools.pop_front();
                    }
                    if policy.enabled && !s.paused {
                        let occurrences = s
                            .recent_tools
                            .iter()
                            .filter(|(_, h)| h == &tool_hash)
                            .count() as u32;
                        if occurrences >= policy.repeated_tool_threshold {
                            cause = Some(TripCause::RepeatedToolLoop {
                                tool_name,
                                tool_hash,
                                occurrences,
                                threshold: policy.repeated_tool_threshold,
                            });
                        }
                    }
                }
                (session_id, at_ms, cause)
            }
            TelemetryEvent::TurnStarted {
                session_id,
                turn,
                at_ms,
            } => {
                if let Some(s) = state.sessions.get_mut(&session_id) {
                    s.last_heartbeat_ms = s.last_heartbeat_ms.max(at_ms);
                    if !s.paused && s.approval_state != ApprovalState::Ended {
                        s.approval_state = ApprovalState::Active;
                    }
                    if let Some(t) = turn {
                        s.turns = s.turns.max(t);
                    } else {
                        s.turns = s.turns.saturating_add(1);
                    }
                }
                let cause =
                    Self::evaluate_turn_and_spend_caps_locked(&state, &session_id, policy, at_ms);
                (session_id, at_ms, cause)
            }
            TelemetryEvent::TurnCompleted {
                session_id,
                turn,
                cost_delta_usd,
                total_cost_usd,
                at_ms,
            } => {
                let mut delta = 0.0f64;
                if let Some(s) = state.sessions.get_mut(&session_id) {
                    s.last_heartbeat_ms = s.last_heartbeat_ms.max(at_ms);
                    if !s.paused && s.approval_state == ApprovalState::Active {
                        s.approval_state = ApprovalState::Idle;
                    }
                    if let Some(t) = turn {
                        s.turns = s.turns.max(t);
                    } else if s.turns == 0 {
                        s.turns = 1;
                    }
                    delta = Self::apply_cost_update(
                        s,
                        cost_delta_usd,
                        total_cost_usd,
                        at_ms,
                        policy.burn_rate_window_secs,
                    );
                }
                if delta > 0.0 {
                    state.today_cost_usd += delta;
                }
                let cause =
                    Self::evaluate_turn_and_spend_caps_locked(&state, &session_id, policy, at_ms);
                (session_id, at_ms, cause)
            }
            TelemetryEvent::CostDelta {
                session_id,
                delta_usd,
                total_cost_usd,
                at_ms,
            } => {
                let mut delta = 0.0f64;
                if let Some(s) = state.sessions.get_mut(&session_id) {
                    s.last_heartbeat_ms = s.last_heartbeat_ms.max(at_ms);
                    delta = Self::apply_cost_update(
                        s,
                        Some(delta_usd),
                        total_cost_usd,
                        at_ms,
                        policy.burn_rate_window_secs,
                    );
                }
                if delta > 0.0 {
                    state.today_cost_usd += delta;
                }
                let cause =
                    Self::evaluate_turn_and_spend_caps_locked(&state, &session_id, policy, at_ms);
                (session_id, at_ms, cause)
            }
        };

        let Some(cause) = trip_cause else {
            return Vec::new();
        };

        self.trip_locked(&mut state, &session_id, cause, at_ms)
    }

    fn apply_cost_update(
        session: &mut LiveSession,
        cost_delta_usd: Option<f64>,
        total_cost_usd: Option<f64>,
        at_ms: u64,
        burn_window_secs: u64,
    ) -> f64 {
        let delta = if let Some(total) = total_cost_usd.filter(|v| v.is_finite() && *v >= 0.0) {
            let d = (total - session.cost_usd).max(0.0);
            session.cost_usd = session.cost_usd.max(total);
            d
        } else if let Some(d) = cost_delta_usd.filter(|v| v.is_finite() && *v > 0.0) {
            session.cost_usd += d;
            d
        } else {
            0.0
        };
        if delta > 0.0 {
            let cutoff = at_ms.saturating_sub(burn_window_secs.saturating_mul(1000));
            session.burn_samples.push_back((at_ms, delta));
            while session
                .burn_samples
                .front()
                .is_some_and(|(ts, _)| *ts < cutoff)
            {
                session.burn_samples.pop_front();
            }
        }
        delta
    }

    fn evaluate_turn_and_spend_caps_locked(
        state: &SupervisorState,
        session_id: &str,
        policy: &GuardrailPolicy,
        at_ms: u64,
    ) -> Option<TripCause> {
        if !policy.enabled {
            return None;
        }
        let sess = state.sessions.get(session_id)?;
        if sess.paused {
            return None;
        }
        let root_id = &sess.root_session_id;
        let (tree_turns, tree_cost) = Self::tree_totals_locked(state, root_id);
        let tree_ov = state.tree_overrides.get(root_id);
        let tree_extra_turns = tree_ov.map_or(0, |o| o.extra_turns);
        let tree_extra_usd = tree_ov.map_or(0.0, |o| o.extra_usd);

        // 1. Hierarchical tree caps (enforced across parent + all children).
        if let Some(cap) = policy.tree_max_turns {
            let effective = cap.saturating_add(tree_extra_turns);
            if tree_turns >= effective {
                return Some(TripCause::TreeTurnCap {
                    root_session_id: root_id.clone(),
                    tree_turns,
                    cap: effective,
                });
            }
        }
        if let Some(cap) = policy.tree_cap_usd {
            let effective = cap + tree_extra_usd;
            if tree_cost >= effective {
                return Some(TripCause::TreeSpendCap {
                    root_session_id: root_id.clone(),
                    tree_cost_usd: tree_cost,
                    cap_usd: effective,
                });
            }
        }

        // 2. Per-session turn cap.
        if let Some(cap) = policy.session_max_turns {
            let effective = cap.saturating_add(sess.extra_turns_granted);
            if sess.turns >= effective {
                return Some(TripCause::SessionTurnCap {
                    turns: sess.turns,
                    cap: effective,
                });
            }
        }

        // 3. Per-session USD cap.
        if let Some(cap) = policy.session_cap_usd {
            let effective = cap + sess.extra_usd_granted;
            if sess.cost_usd >= effective {
                return Some(TripCause::SessionSpendCap {
                    cost_usd: sess.cost_usd,
                    cap_usd: effective,
                });
            }
        }

        // 4. Daily USD cap.
        if let Some(cap) = policy.daily_cap_usd {
            if state.today_cost_usd >= cap {
                return Some(TripCause::DailySpendCap {
                    today_cost_usd: state.today_cost_usd,
                    cap_usd: cap,
                });
            }
        }

        // 5. Burn-rate spike detection.
        if let Some(cap_per_min) = policy.burn_rate_usd_per_min {
            let rate = sess.current_burn_rate(at_ms, policy.burn_rate_window_secs);
            if rate >= cap_per_min {
                return Some(TripCause::BurnRateSpike {
                    usd_per_min: rate,
                    cap_usd_per_min: cap_per_min,
                });
            }
        }

        None
    }

    /// Evaluates silent-stall detection across all registered sessions at `now`.
    /// Respects interactive approval states (`ApprovalState::WaitingApproval`).
    pub fn evaluate_watchdog_at(&self, now: u64) -> Vec<TripRecord> {
        let policy = self.policy();
        if !policy.enabled {
            return Vec::new();
        }
        let (stalled_trips, dispatches) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let candidates: Vec<(String, u64, u64)> = state
                .sessions
                .values()
                .filter_map(|s| {
                    // Strictly skip sessions waiting on human approval, idle, paused, or ended.
                    if s.paused || s.approval_state != ApprovalState::Active {
                        return None;
                    }
                    let timeout_secs = policy
                        .stall_timeout_secs
                        .saturating_add(s.extra_stall_secs_granted);
                    let timeout_ms = timeout_secs.saturating_mul(1000);
                    let idle_ms = now.saturating_sub(s.last_heartbeat_ms);
                    if idle_ms >= timeout_ms {
                        Some((s.session_id.clone(), idle_ms / 1000, timeout_secs))
                    } else {
                        None
                    }
                })
                .collect();

            let mut trips = Vec::new();
            let mut callbacks = Vec::new();
            for (sid, idle_secs, timeout_secs) in candidates {
                let cause = TripCause::SilentStall {
                    idle_secs,
                    timeout_secs,
                };
                let cbs = self.trip_locked(&mut state, &sid, cause, now);
                if let Some(tid) = state
                    .sessions
                    .get(&sid)
                    .and_then(|s| s.active_trip_id.clone())
                {
                    let store = self
                        .policy_store
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(rec) = store.data().trips.iter().find(|t| t.trip_id == tid) {
                        trips.push(rec.clone());
                    }
                }
                callbacks.extend(cbs);
            }
            (trips, callbacks)
        };

        for (cb, action) in dispatches {
            cb(action);
        }
        stalled_trips
    }

    fn trip_locked(
        &self,
        state: &mut SupervisorState,
        session_id: &str,
        cause: TripCause,
        at_ms: u64,
    ) -> Vec<(ControlCallback, ControlAction)> {
        let Some(root_id) = state
            .sessions
            .get(session_id)
            .map(|s| s.root_session_id.clone())
        else {
            return Vec::new();
        };
        let (tree_turns, tree_cost) = Self::tree_totals_locked(state, &root_id);
        let trip_id = self.next_id("trip");
        let reason = cause.describe();

        let target_ids: Vec<String> = if cause.is_tree_scoped() {
            state
                .trees
                .get(&root_id)
                .map(|set| set.iter().cloned().collect())
                .unwrap_or_else(|| vec![session_id.to_owned()])
        } else {
            vec![session_id.to_owned()]
        };

        let mut dispatches = Vec::new();
        let mut primary_trip: Option<(TripRecord, PausedSessionSnapshot)> = None;
        let mut extra_snapshots: Vec<PausedSessionSnapshot> = Vec::new();
        let mut ledger_targets: Vec<String> = Vec::new();

        for sid in target_ids {
            let Some(sess) = state.sessions.get_mut(&sid) else {
                continue;
            };
            if sess.approval_state == ApprovalState::Ended {
                continue;
            }
            if sess.paused {
                continue;
            }
            sess.paused = true;
            sess.approval_state = ApprovalState::Paused;
            sess.active_trip_id = Some(trip_id.clone());
            sess.pause_reason = Some(reason.clone());
            ledger_targets.push(sess.session_id.clone());

            let snapshot = PausedSessionSnapshot {
                session_id: sess.session_id.clone(),
                root_session_id: sess.root_session_id.clone(),
                parent_session_id: sess.parent_session_id.clone(),
                agent_kind: sess.agent_kind,
                launcher: sess.launcher.clone(),
                repo_path: sess.repo_path.clone(),
                ledger_row_id: sess.ledger_row_id.clone(),
                trip_id: trip_id.clone(),
                cause: cause.clone(),
                reason: reason.clone(),
                paused_at_ms: at_ms,
                turns: sess.turns,
                cost_usd: sess.cost_usd,
                tree_turns,
                tree_cost_usd: tree_cost,
                extra_turns_granted: sess.extra_turns_granted,
                extra_usd_granted: sess.extra_usd_granted,
                extra_stall_secs_granted: sess.extra_stall_secs_granted,
            };

            if sid == session_id || primary_trip.is_none() {
                let record = TripRecord {
                    trip_id: trip_id.clone(),
                    session_id: sess.session_id.clone(),
                    root_session_id: sess.root_session_id.clone(),
                    agent_kind: sess.agent_kind,
                    cause: cause.clone(),
                    reason: reason.clone(),
                    tripped_at_ms: at_ms,
                    paused: true,
                    turns_at_trip: sess.turns,
                    cost_usd_at_trip: sess.cost_usd,
                    tree_turns_at_trip: tree_turns,
                    tree_cost_usd_at_trip: tree_cost,
                    resolved: false,
                    override_id: None,
                };
                primary_trip = Some((record, snapshot));
            } else {
                extra_snapshots.push(snapshot);
            }

            if let Some(cb) = sess.control.clone() {
                let action = match sess.agent_kind {
                    SupervisedAgentKind::AcpDirect | SupervisedAgentKind::MaviAcp => {
                        ControlAction::Cancel {
                            reason: reason.clone(),
                        }
                    }
                    _ => ControlAction::Interrupt {
                        reason: reason.clone(),
                    },
                };
                dispatches.push((cb, action));
            }
        }

        if let Some((trip, snapshot)) = primary_trip {
            let mut store = self
                .policy_store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.record_trip(trip, snapshot);
            for snap in extra_snapshots {
                store.record_paused_snapshot(snap);
            }
        }

        for sid in ledger_targets {
            let _ = self.ledger.set_guardrail_pause(&sid, true, Some(&trip_id));
        }

        dispatches
    }

    /// Returns the active [`GuardrailPolicy`].
    pub fn policy(&self) -> GuardrailPolicy {
        self.policy_store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .policy()
            .clone()
    }

    /// Updates and persists the [`GuardrailPolicy`] (also syncing `spend-breakers.json`).
    pub fn update_policy(&self, policy: GuardrailPolicy) -> Result<GuardrailPolicy, String> {
        self.policy_store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_policy(policy)
    }

    /// Returns a full status snapshot of the supervisor and all live sessions.
    pub fn status(&self) -> SupervisorStatusView {
        self.drain_telemetry();
        let now = (self.clock)();
        let policy = self.policy();
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let sessions: Vec<SupervisedSessionView> = state
            .sessions
            .values()
            .map(|s| s.view(now, policy.burn_rate_window_secs))
            .collect();
        let active_sessions = sessions
            .iter()
            .filter(|s| {
                matches!(
                    s.approval_state,
                    ApprovalState::Active | ApprovalState::WaitingApproval | ApprovalState::Idle
                )
            })
            .count();
        let live_paused: HashSet<&str> = sessions
            .iter()
            .filter(|s| s.paused)
            .map(|s| s.session_id.as_str())
            .collect();
        let persisted_paused = {
            let store = self
                .policy_store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store
                .data()
                .paused_sessions
                .keys()
                .filter(|id| !live_paused.contains(id.as_str()))
                .count()
        };
        SupervisorStatusView {
            policy,
            watchdog_running: self.watchdog_running.load(Ordering::Acquire),
            registered_sessions: sessions.len(),
            active_sessions,
            paused_sessions: live_paused.len() + persisted_paused,
            today_cost_usd: state.today_cost_usd,
            dropped_telemetry_events: self.telemetry_tx.dropped_count(),
            sessions,
        }
    }

    /// Lists all tripped/paused sessions, including persisted paused sessions
    /// restored from disk across application restarts.
    pub fn list_tripped(&self) -> Vec<TrippedSessionView> {
        self.drain_telemetry();
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let store = self
            .policy_store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let mut out = Vec::new();
        for snap in store.data().paused_sessions.values() {
            let live = state.sessions.contains_key(&snap.session_id);
            let overrides = store
                .data()
                .overrides
                .iter()
                .filter(|o| {
                    o.session_id == snap.session_id || o.root_session_id == snap.root_session_id
                })
                .cloned()
                .collect();
            out.push(TrippedSessionView {
                session_id: snap.session_id.clone(),
                root_session_id: snap.root_session_id.clone(),
                agent_kind: snap.agent_kind,
                launcher: snap.launcher.clone(),
                repo_path: snap.repo_path.clone(),
                ledger_row_id: snap.ledger_row_id.clone(),
                trip_id: snap.trip_id.clone(),
                cause: snap.cause.clone(),
                reason: snap.reason.clone(),
                paused_at_ms: snap.paused_at_ms,
                turns: snap.turns,
                cost_usd: snap.cost_usd,
                tree_turns: snap.tree_turns,
                tree_cost_usd: snap.tree_cost_usd,
                live,
                overrides,
            });
        }
        out.sort_by_key(|a| std::cmp::Reverse(a.paused_at_ms));
        out
    }

    /// Inspects tree-level spend, turns, loop telemetry, and trips for a session
    /// or its root tree.
    pub fn inspect_tree(&self, session_or_root_id: &str) -> TreeTelemetryView {
        self.drain_telemetry();
        let now = (self.clock)();
        let policy = self.policy();
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let root_id = state
            .sessions
            .get(session_or_root_id)
            .map(|s| s.root_session_id.clone())
            .unwrap_or_else(|| session_or_root_id.to_owned());

        let mut sessions = Vec::new();
        if let Some(members) = state.trees.get(&root_id) {
            for id in members {
                if let Some(s) = state.sessions.get(id) {
                    sessions.push(s.view(now, policy.burn_rate_window_secs));
                }
            }
        }
        sessions.sort_by_key(|a| a.registered_at_ms);
        let (combined_turns, combined_cost_usd) = Self::tree_totals_locked(&state, &root_id);
        let active_sessions = sessions
            .iter()
            .filter(|s| s.approval_state != ApprovalState::Ended)
            .count();
        let tree_ov = state.tree_overrides.get(&root_id);
        let effective_tree_turn_cap = policy
            .tree_max_turns
            .map(|c| c.saturating_add(tree_ov.map_or(0, |o| o.extra_turns)));
        let effective_tree_usd_cap = policy
            .tree_cap_usd
            .map(|c| c + tree_ov.map_or(0.0, |o| o.extra_usd));
        let any_live_paused = sessions.iter().any(|s| s.paused);

        let store = self
            .policy_store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let trips: Vec<TripRecord> = store
            .data()
            .trips
            .iter()
            .filter(|t| t.root_session_id == root_id || t.session_id == session_or_root_id)
            .cloned()
            .collect();
        let overrides: Vec<OverrideApproval> = store
            .data()
            .overrides
            .iter()
            .filter(|o| o.root_session_id == root_id || o.session_id == session_or_root_id)
            .cloned()
            .collect();
        let persisted_paused = store
            .data()
            .paused_sessions
            .values()
            .any(|s| s.root_session_id == root_id || s.session_id == session_or_root_id);

        TreeTelemetryView {
            root_session_id: root_id,
            active_sessions,
            total_sessions: sessions.len(),
            combined_turns,
            combined_cost_usd,
            effective_tree_turn_cap,
            effective_tree_usd_cap,
            paused: any_live_paused || persisted_paused,
            sessions,
            trips,
            overrides,
        }
    }

    /// Grants and persists a scoped user override for a tripped session or tree.
    pub fn grant_override(&self, req: GrantOverrideRequest) -> Result<OverrideApproval, String> {
        req.scope.validate()?;
        let reason = req.reason.trim();
        if reason.is_empty() {
            return Err("Override reason must not be empty.".into());
        }
        let now = (self.clock)();
        let override_id = self.next_id("ovr");

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut store = self
            .policy_store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        // Locate matching trip / paused snapshot (works both live and after restart).
        let snap = store.data().paused_sessions.get(&req.session_id).cloned();
        let root_session_id = state
            .sessions
            .get(&req.session_id)
            .map(|s| s.root_session_id.clone())
            .or_else(|| snap.as_ref().map(|s| s.root_session_id.clone()))
            .unwrap_or_else(|| req.session_id.clone());
        let trip_id = req
            .trip_id
            .or_else(|| {
                state
                    .sessions
                    .get(&req.session_id)
                    .and_then(|s| s.active_trip_id.clone())
            })
            .or_else(|| snap.as_ref().map(|s| s.trip_id.clone()))
            .ok_or_else(|| {
                format!(
                    "No active guardrail trip found for session '{}'.",
                    req.session_id
                )
            })?;

        let approval = OverrideApproval {
            override_id,
            trip_id,
            session_id: req.session_id.clone(),
            root_session_id: root_session_id.clone(),
            scope: req.scope.clone(),
            reason: reason.to_owned(),
            approved_by: req.approved_by,
            approved_at_ms: now,
            consumed: false,
        };
        store.record_override(approval.clone())?;

        // Apply additive override immediately to live session and/or tree budget.
        let SupervisorState {
            sessions,
            tree_overrides,
            ..
        } = &mut *state;
        let tree_budget = tree_overrides.entry(root_session_id).or_default();
        match &req.scope {
            OverrideScope::ExtraTurns { additional_turns } => {
                tree_budget.extra_turns = tree_budget.extra_turns.saturating_add(*additional_turns);
                if let Some(s) = sessions.get_mut(&req.session_id) {
                    s.extra_turns_granted = s.extra_turns_granted.saturating_add(*additional_turns);
                }
            }
            OverrideScope::ExtraBudgetUsd { additional_usd } => {
                tree_budget.extra_usd += *additional_usd;
                if let Some(s) = sessions.get_mut(&req.session_id) {
                    s.extra_usd_granted += *additional_usd;
                }
            }
            OverrideScope::ResetLoopDetector => {
                if let Some(s) = sessions.get_mut(&req.session_id) {
                    s.recent_tools.clear();
                }
            }
            OverrideScope::ExtendStallTimeout { additional_secs } => {
                if let Some(s) = sessions.get_mut(&req.session_id) {
                    s.extra_stall_secs_granted =
                        s.extra_stall_secs_granted.saturating_add(*additional_secs);
                    s.last_heartbeat_ms = now;
                }
            }
            OverrideScope::ResumeOnce {
                additional_turns,
                additional_usd,
            } => {
                if let Some(t) = additional_turns {
                    tree_budget.extra_turns = tree_budget.extra_turns.saturating_add(*t);
                    if let Some(s) = sessions.get_mut(&req.session_id) {
                        s.extra_turns_granted = s.extra_turns_granted.saturating_add(*t);
                    }
                }
                if let Some(u) = additional_usd {
                    tree_budget.extra_usd += *u;
                    if let Some(s) = sessions.get_mut(&req.session_id) {
                        s.extra_usd_granted += *u;
                    }
                }
                if let Some(s) = sessions.get_mut(&req.session_id) {
                    s.recent_tools.clear();
                    s.last_heartbeat_ms = now;
                }
            }
        }

        Ok(approval)
    }

    /// Resumes a paused session (or its entire paused tree) after an override
    /// approval has been granted. Works both live and after an app restart.
    pub fn resume_session(
        &self,
        session_id: &str,
        override_id: Option<&str>,
    ) -> Result<ResumeSessionResult, String> {
        let now = (self.clock)();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut store = self
            .policy_store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let snap = store.data().paused_sessions.get(session_id).cloned();
        let is_live = state.sessions.contains_key(session_id);
        let live_paused = state.sessions.get(session_id).is_some_and(|s| s.paused);

        if snap.is_none() && !live_paused {
            return Err(format!(
                "Session '{session_id}' is not paused by the execution supervisor."
            ));
        }

        let root_id = state
            .sessions
            .get(session_id)
            .map(|s| s.root_session_id.clone())
            .or_else(|| snap.as_ref().map(|s| s.root_session_id.clone()))
            .unwrap_or_else(|| session_id.to_owned());

        // Require a valid override approval before resuming a tripped session.
        let matched_override = match override_id {
            Some(oid) => store
                .data()
                .overrides
                .iter()
                .find(|o| {
                    o.override_id == oid
                        && (o.session_id == session_id || o.root_session_id == root_id)
                })
                .cloned()
                .ok_or_else(|| format!("Override '{oid}' not found for session '{session_id}'."))?,
            None => store
                .data()
                .overrides
                .iter()
                .rev()
                .find(|o| {
                    !o.consumed && (o.session_id == session_id || o.root_session_id == root_id)
                })
                .cloned()
                .ok_or_else(|| {
                    format!("Session '{session_id}' requires an approved override before resuming.")
                })?,
        };

        let is_tree_trip = snap.as_ref().is_some_and(|s| s.cause.is_tree_scoped());
        let (extra_turns_granted, extra_usd_granted, ledger_row_id) = if is_tree_trip {
            store.clear_paused_for_tree(&root_id, Some(&matched_override.override_id));
            if let Some(members) = state.trees.get(&root_id).cloned() {
                for mid in members {
                    if let Some(s) = state.sessions.get_mut(&mid) {
                        if s.paused {
                            s.paused = false;
                            s.approval_state = ApprovalState::Active;
                            s.active_trip_id = None;
                            s.pause_reason = None;
                            s.last_heartbeat_ms = now;
                            s.recent_tools.clear();
                        }
                    }
                    let _ = self.ledger.set_guardrail_pause(&mid, false, None);
                }
            }
            let tb = state.tree_overrides.get(&root_id);
            (
                tb.map_or(snap.as_ref().map_or(0, |s| s.extra_turns_granted), |o| {
                    o.extra_turns
                }),
                tb.map_or(snap.as_ref().map_or(0.0, |s| s.extra_usd_granted), |o| {
                    o.extra_usd
                }),
                snap.as_ref().and_then(|s| s.ledger_row_id.clone()),
            )
        } else {
            let removed = store.mark_resumed(session_id, Some(&matched_override.override_id))?;
            if let Some(s) = state.sessions.get_mut(session_id) {
                s.paused = false;
                s.approval_state = ApprovalState::Active;
                s.active_trip_id = None;
                s.pause_reason = None;
                s.last_heartbeat_ms = now;
                s.recent_tools.clear();
            }
            let _ = self.ledger.set_guardrail_pause(session_id, false, None);
            let live_turns = state
                .sessions
                .get(session_id)
                .map_or(0, |s| s.extra_turns_granted);
            let live_usd = state
                .sessions
                .get(session_id)
                .map_or(0.0, |s| s.extra_usd_granted);
            (
                live_turns.max(removed.as_ref().map_or(0, |s| s.extra_turns_granted)),
                live_usd.max(removed.as_ref().map_or(0.0, |s| s.extra_usd_granted)),
                removed.and_then(|s| s.ledger_row_id),
            )
        };

        Ok(ResumeSessionResult {
            session_id: session_id.to_owned(),
            root_session_id: root_id,
            resumed_live: is_live,
            restored_from_ledger: !is_live && snap.is_some(),
            override_id: Some(matched_override.override_id),
            ledger_row_id,
            extra_turns_granted,
            extra_usd_granted,
        })
    }
}
