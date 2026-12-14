//! Persistent guardrail policy store, trip records, override approvals, and
//! backward-compatible migration from `spend-breakers.json` / `spend_breakers.json`.

use crate::insights::spend::{
    validate_breaker_config, write_private_file_atomic, SpendBreakerConfig, SPEND_BREAKERS_FILE,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Current schema version for `execution-policy-ledger.v1.json`.
pub const POLICY_LEDGER_VERSION: u32 = 1;
/// Persistent policy ledger filename inside GitPulse's config directory.
pub const POLICY_LEDGER_FILE: &str = "execution-policy-ledger.v1.json";
/// Legacy underscore filename checked during one-time migration.
const LEGACY_SPEND_BREAKERS_FILE: &str = "spend_breakers.json";
/// Hard cap on policy ledger file size loaded from disk (4 MiB).
const MAX_POLICY_LEDGER_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum USD cap accepted by validation.
const MAX_CAP_USD: f64 = 100_000.0;
/// Maximum retained trip records in the persistent ledger.
const MAX_RETAINED_TRIPS: usize = 512;
/// Maximum retained override approvals in the persistent ledger.
const MAX_RETAINED_OVERRIDES: usize = 512;

/// Normalized agent runtime kind tracked by the execution supervisor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisedAgentKind {
    MaviClaude,
    MaviCodex,
    MaviAcp,
    AcpDirect,
    OrchestratedTerminal,
    ManagedRun,
}

impl SupervisedAgentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MaviClaude => "mavi_claude",
            Self::MaviCodex => "mavi_codex",
            Self::MaviAcp => "mavi_acp",
            Self::AcpDirect => "acp_direct",
            Self::OrchestratedTerminal => "orchestrated_terminal",
            Self::ManagedRun => "managed_run",
        }
    }
}

/// Unified local guardrail policy governing single agents and parent-child trees.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GuardrailPolicy {
    pub enabled: bool,
    #[serde(default)]
    pub daily_cap_usd: Option<f64>,
    #[serde(default)]
    pub session_cap_usd: Option<f64>,
    /// Aggregate USD cap shared by a parent session and all its orchestrated children.
    #[serde(default)]
    pub tree_cap_usd: Option<f64>,
    /// Maximum turns for a single session.
    #[serde(default)]
    pub session_max_turns: Option<u32>,
    /// Aggregate turn cap shared by a parent session and all its orchestrated children.
    #[serde(default)]
    pub tree_max_turns: Option<u32>,
    /// Repeated identical tool-call hash occurrences in the sliding window before tripping.
    #[serde(default = "default_repeated_tool_threshold")]
    pub repeated_tool_threshold: u32,
    /// Sliding window length (number of recent tool calls) inspected for loops.
    #[serde(default = "default_repeated_tool_window")]
    pub repeated_tool_window: usize,
    /// USD/minute burn-rate spike cap over `burn_rate_window_secs`.
    #[serde(default)]
    pub burn_rate_usd_per_min: Option<f64>,
    /// Sliding window in seconds used to compute burn rate.
    #[serde(default = "default_burn_rate_window_secs")]
    pub burn_rate_window_secs: u64,
    /// Silent stall timeout in seconds (suspended while waiting on interactive approval).
    #[serde(default = "default_stall_timeout_secs")]
    pub stall_timeout_secs: u64,
}

fn default_repeated_tool_threshold() -> u32 {
    5
}

fn default_repeated_tool_window() -> usize {
    12
}

fn default_burn_rate_window_secs() -> u64 {
    60
}

fn default_stall_timeout_secs() -> u64 {
    300
}

impl Default for GuardrailPolicy {
    fn default() -> Self {
        let spend = SpendBreakerConfig::default();
        Self {
            enabled: spend.enabled,
            daily_cap_usd: spend.daily_cap_usd,
            session_cap_usd: spend.session_cap_usd,
            tree_cap_usd: Some(10.0),
            session_max_turns: Some(50),
            tree_max_turns: Some(120),
            repeated_tool_threshold: default_repeated_tool_threshold(),
            repeated_tool_window: default_repeated_tool_window(),
            burn_rate_usd_per_min: Some(2.0),
            burn_rate_window_secs: default_burn_rate_window_secs(),
            stall_timeout_secs: default_stall_timeout_secs(),
        }
    }
}

impl GuardrailPolicy {
    /// Projects this policy back into the legacy [`SpendBreakerConfig`] shape.
    pub fn to_spend_breaker_config(&self) -> SpendBreakerConfig {
        SpendBreakerConfig {
            enabled: self.enabled,
            daily_cap_usd: self.daily_cap_usd,
            session_cap_usd: self.session_cap_usd,
        }
    }

    /// Applies legacy [`SpendBreakerConfig`] fields onto this policy.
    pub fn apply_spend_breaker_config(&mut self, cfg: &SpendBreakerConfig) {
        self.enabled = cfg.enabled;
        self.daily_cap_usd = cfg.daily_cap_usd;
        self.session_cap_usd = cfg.session_cap_usd;
    }

    /// Validates all numeric bounds.
    pub fn validate(&self) -> Result<(), String> {
        validate_breaker_config(&self.to_spend_breaker_config())?;
        for (label, cap) in [
            ("Tree USD cap", self.tree_cap_usd),
            ("Burn rate USD/min cap", self.burn_rate_usd_per_min),
        ] {
            if let Some(val) = cap {
                if !val.is_finite() || val <= 0.0 || val > MAX_CAP_USD {
                    return Err(format!(
                        "{label} must be greater than $0.00 and at most ${MAX_CAP_USD:.0}."
                    ));
                }
            }
        }
        if self.session_max_turns == Some(0) {
            return Err("Session max turns must be greater than 0.".into());
        }
        if self.tree_max_turns == Some(0) {
            return Err("Tree max turns must be greater than 0.".into());
        }
        if self.repeated_tool_threshold < 2 {
            return Err("Repeated tool threshold must be at least 2.".into());
        }
        if self.repeated_tool_window < self.repeated_tool_threshold as usize {
            return Err(
                "Repeated tool window must be at least as large as repeated_tool_threshold.".into(),
            );
        }
        if self.burn_rate_window_secs == 0 {
            return Err("Burn rate window must be greater than 0 seconds.".into());
        }
        if self.stall_timeout_secs == 0 {
            return Err("Stall timeout must be greater than 0 seconds.".into());
        }
        Ok(())
    }
}

/// Exact guardrail rule that tripped a session or execution tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TripCause {
    SessionTurnCap {
        turns: u32,
        cap: u32,
    },
    TreeTurnCap {
        root_session_id: String,
        tree_turns: u32,
        cap: u32,
    },
    SessionSpendCap {
        cost_usd: f64,
        cap_usd: f64,
    },
    TreeSpendCap {
        root_session_id: String,
        tree_cost_usd: f64,
        cap_usd: f64,
    },
    DailySpendCap {
        today_cost_usd: f64,
        cap_usd: f64,
    },
    RepeatedToolLoop {
        tool_name: String,
        tool_hash: String,
        occurrences: u32,
        threshold: u32,
    },
    BurnRateSpike {
        usd_per_min: f64,
        cap_usd_per_min: f64,
    },
    SilentStall {
        idle_secs: u64,
        timeout_secs: u64,
    },
}

impl TripCause {
    pub fn describe(&self) -> String {
        match self {
            Self::SessionTurnCap { turns, cap } => {
                format!("Session reached turn cap ({turns}/{cap} turns).")
            }
            Self::TreeTurnCap {
                root_session_id,
                tree_turns,
                cap,
            } => {
                format!(
                    "Execution tree '{root_session_id}' reached aggregate turn cap ({tree_turns}/{cap} turns)."
                )
            }
            Self::SessionSpendCap { cost_usd, cap_usd } => {
                format!("Session reached spend cap (${cost_usd:.2} / ${cap_usd:.2}).")
            }
            Self::TreeSpendCap {
                root_session_id,
                tree_cost_usd,
                cap_usd,
            } => {
                format!(
                    "Execution tree '{root_session_id}' reached aggregate spend cap (${tree_cost_usd:.2} / ${cap_usd:.2})."
                )
            }
            Self::DailySpendCap {
                today_cost_usd,
                cap_usd,
            } => {
                format!("Daily spend cap reached (${today_cost_usd:.2} / ${cap_usd:.2}).")
            }
            Self::RepeatedToolLoop {
                tool_name,
                occurrences,
                threshold,
                ..
            } => {
                format!(
                    "Repeated tool loop detected on '{tool_name}' ({occurrences}/{threshold} identical calls)."
                )
            }
            Self::BurnRateSpike {
                usd_per_min,
                cap_usd_per_min,
            } => {
                format!(
                    "Spend burn-rate spike detected (${usd_per_min:.2}/min > ${cap_usd_per_min:.2}/min)."
                )
            }
            Self::SilentStall {
                idle_secs,
                timeout_secs,
            } => {
                format!(
                    "Silent stall detected after {idle_secs}s with no heartbeat (timeout {timeout_secs}s)."
                )
            }
        }
    }

    pub fn is_tree_scoped(&self) -> bool {
        matches!(self, Self::TreeTurnCap { .. } | Self::TreeSpendCap { .. })
    }
}

/// Durable record of a guardrail trip event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TripRecord {
    pub trip_id: String,
    pub session_id: String,
    pub root_session_id: String,
    pub agent_kind: SupervisedAgentKind,
    pub cause: TripCause,
    pub reason: String,
    pub tripped_at_ms: u64,
    pub paused: bool,
    pub turns_at_trip: u32,
    pub cost_usd_at_trip: f64,
    pub tree_turns_at_trip: u32,
    pub tree_cost_usd_at_trip: f64,
    pub resolved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_id: Option<String>,
}

/// Scoped one-time or additive override approved by the user.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OverrideScope {
    ExtraTurns {
        additional_turns: u32,
    },
    ExtraBudgetUsd {
        additional_usd: f64,
    },
    ResetLoopDetector,
    ExtendStallTimeout {
        additional_secs: u64,
    },
    ResumeOnce {
        #[serde(default)]
        additional_turns: Option<u32>,
        #[serde(default)]
        additional_usd: Option<f64>,
    },
}

impl OverrideScope {
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::ExtraTurns { additional_turns } => {
                if *additional_turns == 0 {
                    return Err("additional_turns must be greater than 0.".into());
                }
            }
            Self::ExtraBudgetUsd { additional_usd } => {
                if !additional_usd.is_finite()
                    || *additional_usd <= 0.0
                    || *additional_usd > MAX_CAP_USD
                {
                    return Err(format!(
                        "additional_usd must be greater than $0.00 and at most ${MAX_CAP_USD:.0}."
                    ));
                }
            }
            Self::ResetLoopDetector => {}
            Self::ExtendStallTimeout { additional_secs } => {
                if *additional_secs == 0 {
                    return Err("additional_secs must be greater than 0.".into());
                }
            }
            Self::ResumeOnce {
                additional_turns,
                additional_usd,
            } => {
                if *additional_turns == Some(0) {
                    return Err("additional_turns must be greater than 0.".into());
                }
                if let Some(usd) = additional_usd {
                    if !usd.is_finite() || *usd <= 0.0 || *usd > MAX_CAP_USD {
                        return Err(format!(
                            "additional_usd must be greater than $0.00 and at most ${MAX_CAP_USD:.0}."
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

/// Durable user approval granting a scoped guardrail override.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverrideApproval {
    pub override_id: String,
    pub trip_id: String,
    pub session_id: String,
    pub root_session_id: String,
    pub scope: OverrideScope,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_by: Option<String>,
    pub approved_at_ms: u64,
    #[serde(default)]
    pub consumed: bool,
}

/// Snapshot of a paused session persisted across application restarts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PausedSessionSnapshot {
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
    pub trip_id: String,
    pub cause: TripCause,
    pub reason: String,
    pub paused_at_ms: u64,
    pub turns: u32,
    pub cost_usd: f64,
    pub tree_turns: u32,
    pub tree_cost_usd: f64,
    #[serde(default)]
    pub extra_turns_granted: u32,
    #[serde(default)]
    pub extra_usd_granted: f64,
    #[serde(default)]
    pub extra_stall_secs_granted: u64,
}

/// Root JSON document stored in `execution-policy-ledger.v1.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedPolicyLedger {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub policy: GuardrailPolicy,
    #[serde(default)]
    pub trips: Vec<TripRecord>,
    #[serde(default)]
    pub overrides: Vec<OverrideApproval>,
    #[serde(default)]
    pub paused_sessions: HashMap<String, PausedSessionSnapshot>,
    #[serde(default)]
    pub migrated_from_spend_breakers: bool,
}

fn default_version() -> u32 {
    POLICY_LEDGER_VERSION
}

impl Default for PersistedPolicyLedger {
    fn default() -> Self {
        Self {
            version: POLICY_LEDGER_VERSION,
            policy: GuardrailPolicy::default(),
            trips: Vec::new(),
            overrides: Vec::new(),
            paused_sessions: HashMap::new(),
            migrated_from_spend_breakers: false,
        }
    }
}

/// Persistent policy ledger backed by `execution-policy-ledger.v1.json` (or in-memory in tests).
pub struct PolicyLedgerStore {
    config_dir: Option<PathBuf>,
    data: PersistedPolicyLedger,
}

impl PolicyLedgerStore {
    pub fn in_memory() -> Self {
        Self {
            config_dir: None,
            data: PersistedPolicyLedger::default(),
        }
    }

    /// Opens the persistent policy ledger in `config_dir`, migrating
    /// `spend-breakers.json` (or legacy `spend_breakers.json`) on first load.
    pub fn open_in_dir(config_dir: impl Into<PathBuf>) -> Self {
        let dir = config_dir.into();
        let path = dir.join(POLICY_LEDGER_FILE);
        if let Some(loaded) = read_ledger_file(&path) {
            return Self {
                config_dir: Some(dir),
                data: loaded,
            };
        }

        let mut data = PersistedPolicyLedger::default();
        if let Some(legacy) = read_legacy_spend_breakers(&dir) {
            data.policy.apply_spend_breaker_config(&legacy);
            data.migrated_from_spend_breakers = true;
            let store = Self {
                config_dir: Some(dir),
                data,
            };
            let _ = store.persist();
            return store;
        }

        Self {
            config_dir: Some(dir),
            data,
        }
    }

    pub fn config_dir(&self) -> Option<&Path> {
        self.config_dir.as_deref()
    }

    pub fn data(&self) -> &PersistedPolicyLedger {
        &self.data
    }

    pub fn policy(&self) -> &GuardrailPolicy {
        &self.data.policy
    }

    pub fn set_policy(&mut self, policy: GuardrailPolicy) -> Result<GuardrailPolicy, String> {
        policy.validate()?;
        self.data.policy = policy.clone();
        self.persist()?;
        self.sync_legacy_spend_breakers_file()?;
        Ok(policy)
    }

    /// Applies a legacy [`SpendBreakerConfig`] update and persists both stores.
    pub fn sync_from_spend_breaker(
        &mut self,
        cfg: &SpendBreakerConfig,
    ) -> Result<SpendBreakerConfig, String> {
        validate_breaker_config(cfg)?;
        self.data.policy.apply_spend_breaker_config(cfg);
        self.data.migrated_from_spend_breakers = true;
        self.persist()?;
        Ok(cfg.clone())
    }

    pub fn record_trip(&mut self, trip: TripRecord, snapshot: PausedSessionSnapshot) {
        self.data
            .paused_sessions
            .insert(snapshot.session_id.clone(), snapshot);
        self.data.trips.push(trip);
        if self.data.trips.len() > MAX_RETAINED_TRIPS {
            let overflow = self.data.trips.len() - MAX_RETAINED_TRIPS;
            self.data.trips.drain(0..overflow);
        }
        let _ = self.persist();
    }

    pub fn record_paused_snapshot(&mut self, snapshot: PausedSessionSnapshot) {
        self.data
            .paused_sessions
            .insert(snapshot.session_id.clone(), snapshot);
        let _ = self.persist();
    }

    pub fn record_override(&mut self, approval: OverrideApproval) -> Result<(), String> {
        if let Some(trip) = self
            .data
            .trips
            .iter_mut()
            .find(|t| t.trip_id == approval.trip_id)
        {
            trip.override_id = Some(approval.override_id.clone());
        }
        if let Some(snap) = self.data.paused_sessions.get_mut(&approval.session_id) {
            match &approval.scope {
                OverrideScope::ExtraTurns { additional_turns } => {
                    snap.extra_turns_granted =
                        snap.extra_turns_granted.saturating_add(*additional_turns);
                }
                OverrideScope::ExtraBudgetUsd { additional_usd } => {
                    snap.extra_usd_granted += *additional_usd;
                }
                OverrideScope::ExtendStallTimeout { additional_secs } => {
                    snap.extra_stall_secs_granted = snap
                        .extra_stall_secs_granted
                        .saturating_add(*additional_secs);
                }
                OverrideScope::ResumeOnce {
                    additional_turns,
                    additional_usd,
                } => {
                    if let Some(t) = additional_turns {
                        snap.extra_turns_granted = snap.extra_turns_granted.saturating_add(*t);
                    }
                    if let Some(u) = additional_usd {
                        snap.extra_usd_granted += *u;
                    }
                }
                OverrideScope::ResetLoopDetector => {}
            }
        }
        self.data.overrides.push(approval);
        if self.data.overrides.len() > MAX_RETAINED_OVERRIDES {
            let overflow = self.data.overrides.len() - MAX_RETAINED_OVERRIDES;
            self.data.overrides.drain(0..overflow);
        }
        self.persist()
    }

    pub fn mark_resumed(
        &mut self,
        session_id: &str,
        override_id: Option<&str>,
    ) -> Result<Option<PausedSessionSnapshot>, String> {
        let removed = self.data.paused_sessions.remove(session_id);
        for trip in &mut self.data.trips {
            if (trip.session_id == session_id || trip.root_session_id == session_id)
                && !trip.resolved
            {
                trip.paused = false;
                trip.resolved = true;
                if let Some(oid) = override_id {
                    trip.override_id = Some(oid.to_owned());
                }
            }
        }
        if let Some(oid) = override_id {
            if let Some(ov) = self
                .data
                .overrides
                .iter_mut()
                .find(|o| o.override_id == oid)
            {
                ov.consumed = true;
            }
        }
        self.persist()?;
        Ok(removed)
    }

    pub fn clear_paused_for_tree(&mut self, root_session_id: &str, override_id: Option<&str>) {
        self.data
            .paused_sessions
            .retain(|_, snap| snap.root_session_id != root_session_id);
        for trip in &mut self.data.trips {
            if trip.root_session_id == root_session_id && !trip.resolved {
                trip.paused = false;
                trip.resolved = true;
                if let Some(oid) = override_id {
                    trip.override_id = Some(oid.to_owned());
                }
            }
        }
        if let Some(oid) = override_id {
            if let Some(ov) = self
                .data
                .overrides
                .iter_mut()
                .find(|o| o.override_id == oid)
            {
                ov.consumed = true;
            }
        }
        let _ = self.persist();
    }

    fn persist(&self) -> Result<(), String> {
        let Some(dir) = &self.config_dir else {
            return Ok(());
        };
        let path = dir.join(POLICY_LEDGER_FILE);
        let bytes = serde_json::to_vec_pretty(&self.data)
            .map_err(|e| format!("Could not serialize {POLICY_LEDGER_FILE}: {e}"))?;
        write_private_file_atomic(&path, &bytes, POLICY_LEDGER_FILE)
    }

    fn sync_legacy_spend_breakers_file(&self) -> Result<(), String> {
        let Some(dir) = &self.config_dir else {
            return Ok(());
        };
        let legacy = self.data.policy.to_spend_breaker_config();
        let path = dir.join(SPEND_BREAKERS_FILE);
        let bytes = serde_json::to_vec_pretty(&legacy)
            .map_err(|e| format!("Could not serialize {SPEND_BREAKERS_FILE}: {e}"))?;
        write_private_file_atomic(&path, &bytes, SPEND_BREAKERS_FILE)
    }
}

fn read_ledger_file(path: &Path) -> Option<PersistedPolicyLedger> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_POLICY_LEDGER_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let mut parsed = serde_json::from_slice::<PersistedPolicyLedger>(&bytes).ok()?;
    if parsed.policy.validate().is_err() {
        parsed.policy = GuardrailPolicy::default();
    }
    Some(parsed)
}

fn read_legacy_spend_breakers(dir: &Path) -> Option<SpendBreakerConfig> {
    for file in [SPEND_BREAKERS_FILE, LEGACY_SPEND_BREAKERS_FILE] {
        let path = dir.join(file);
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > 64 * 1024 {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(cfg) = serde_json::from_slice::<SpendBreakerConfig>(&bytes) else {
            continue;
        };
        if validate_breaker_config(&cfg).is_ok() {
            return Some(cfg);
        }
    }
    None
}

/// Loads the effective [`SpendBreakerConfig`] from the unified policy ledger
/// (migrating `spend-breakers.json` / `spend_breakers.json` if needed).
pub fn load_migrated_spend_breaker_config(config_dir: Option<&Path>) -> SpendBreakerConfig {
    let Some(dir) = config_dir else {
        return SpendBreakerConfig::default();
    };
    let store = PolicyLedgerStore::open_in_dir(dir);
    store.policy().to_spend_breaker_config()
}

/// Saves a [`SpendBreakerConfig`] into the unified policy ledger as well as the
/// backward-compatible `spend-breakers.json` file.
pub fn sync_spend_breaker_into_policy_ledger(
    config_dir: &Path,
    cfg: &SpendBreakerConfig,
) -> Result<(), String> {
    let mut store = PolicyLedgerStore::open_in_dir(config_dir);
    store.sync_from_spend_breaker(cfg)?;
    Ok(())
}
