// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Study 008 research prototype: deterministic stuck-agent and scope-drift watchdog.
//!
//! Cuts multi-hour silent stall detection (`LANE_CLAIM_TTL_MS` = 4 hours) down to
//! under 60 seconds with zero LLM calls, zero added crates, and zero working-tree
//! or Git-ref mutations.
//!
//! Double-gated:
//! 1. Compiled only behind Cargo feature `research-drift-watchdog` (off in both
//!    `default = ["gui"]` and `--no-default-features` headless builds).
//! 2. Refuses execution at runtime unless `WAYLODE_RESEARCH_DRIFT_WATCHDOG=1` is
//!    set in the process environment.

pub mod oscillation;
pub mod scope;

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::Instant;

/// Runtime environment variable that must equal `"1"` before any Study 008
/// watchdog sweep or persistence routine executes.
pub const ENV_FLAG: &str = "WAYLODE_RESEARCH_DRIFT_WATCHDOG";

/// Default heartbeat staleness threshold (60 seconds).
pub const DEFAULT_STALE_HEARTBEAT_MS: u64 = 60_000;
/// Default consecutive failing retry threshold before flagging a retry loop.
pub const DEFAULT_MAX_CONSECUTIVE_RETRIES: u32 = 3;
/// Default rolling file-hash window size per path.
pub const DEFAULT_HASH_WINDOW_SIZE: usize = 8;
/// Default non-adjacent hash revisits required to flag an edit oscillation
/// (`A -> B -> A -> B` = 2 revisits; 0 false positives on linear edits or a single undo).
pub const DEFAULT_MIN_OSCILLATION_REVISITS: usize = 2;

/// Errors produced by the Study 008 deterministic watchdog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WatchdogError {
    /// Execution was blocked because `WAYLODE_RESEARCH_DRIFT_WATCHDOG=1` is not set.
    RuntimeFlagDisabled { env_var: String },
    /// Watchdog configuration contained invalid bounds.
    InvalidConfig(String),
    /// Local-first state storage under `<git-common-dir>/gitpulse/lanes/` failed.
    Storage(String),
    /// Campaign supervisor bulletin update failed.
    Campaign(String),
}

impl fmt::Display for WatchdogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RuntimeFlagDisabled { env_var } => write!(
                f,
                "research drift watchdog refused: set {env_var}=1 to enable Study 008 prototype"
            ),
            Self::InvalidConfig(msg) => write!(f, "invalid watchdog config: {msg}"),
            Self::Storage(msg) => write!(f, "watchdog storage error: {msg}"),
            Self::Campaign(msg) => write!(f, "watchdog campaign error: {msg}"),
        }
    }
}

impl std::error::Error for WatchdogError {}

/// Enforces the Study 008 runtime double-gate (`WAYLODE_RESEARCH_DRIFT_WATCHDOG=1`).
pub fn require_runtime_flag() -> Result<(), WatchdogError> {
    let val = std::env::var(ENV_FLAG).ok();
    require_runtime_flag_value(val.as_deref())
}

/// Pure helper backing [`require_runtime_flag`] for deterministic unit testing.
pub fn require_runtime_flag_value(value: Option<&str>) -> Result<(), WatchdogError> {
    match value {
        Some("1") => Ok(()),
        _ => Err(WatchdogError::RuntimeFlagDisabled {
            env_var: ENV_FLAG.to_string(),
        }),
    }
}

/// Configurable thresholds for the deterministic watchdog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchdogConfig {
    pub stale_heartbeat_ms: u64,
    pub max_consecutive_retries: u32,
    pub hash_window_size: usize,
    pub min_oscillation_revisits: usize,
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        Self {
            stale_heartbeat_ms: DEFAULT_STALE_HEARTBEAT_MS,
            max_consecutive_retries: DEFAULT_MAX_CONSECUTIVE_RETRIES,
            hash_window_size: DEFAULT_HASH_WINDOW_SIZE,
            min_oscillation_revisits: DEFAULT_MIN_OSCILLATION_REVISITS,
        }
    }
}

impl WatchdogConfig {
    pub fn validate(&self) -> Result<(), WatchdogError> {
        if self.stale_heartbeat_ms == 0 {
            return Err(WatchdogError::InvalidConfig(
                "stale_heartbeat_ms must be > 0".into(),
            ));
        }
        if self.max_consecutive_retries == 0 {
            return Err(WatchdogError::InvalidConfig(
                "max_consecutive_retries must be > 0".into(),
            ));
        }
        if self.hash_window_size < 3 {
            return Err(WatchdogError::InvalidConfig(
                "hash_window_size must be >= 3".into(),
            ));
        }
        if self.min_oscillation_revisits == 0 {
            return Err(WatchdogError::InvalidConfig(
                "min_oscillation_revisits must be > 0".into(),
            ));
        }
        Ok(())
    }
}

/// Deterministic alert classification emitted by the watchdog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchdogAlertKind {
    StaleHeartbeat,
    RetryLoop,
    EditOscillation,
    ScopeDrift,
}

impl WatchdogAlertKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StaleHeartbeat => "stale_heartbeat",
            Self::RetryLoop => "retry_loop",
            Self::EditOscillation => "edit_oscillation",
            Self::ScopeDrift => "scope_drift",
        }
    }
}

/// Alert severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchdogSeverity {
    Warning,
    Critical,
}

/// One rolling file-content hash observation for a lane or campaign node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileHashSample {
    pub path: String,
    pub sha256: String,
    pub observed_at_ms: u64,
}

/// Pure input snapshot for one active lane or campaign node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneWatchdogInput {
    pub subject_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub last_heartbeat_ms: u64,
    #[serde(default)]
    pub consecutive_retries: u32,
    #[serde(default)]
    pub file_hash_history: Vec<FileHashSample>,
    #[serde(default)]
    pub touched_files: Vec<String>,
    #[serde(default)]
    pub sparse_cone: Vec<String>,
    #[serde(default)]
    pub lease_scopes: Vec<String>,
}

/// Structured alert emitted when a deterministic watchdog rule fires.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchdogAlert {
    pub subject_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub kind: WatchdogAlertKind,
    pub severity: WatchdogSeverity,
    pub detail: String,
    pub detected_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_for_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub oscillating_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub out_of_scope_paths: Vec<String>,
}

/// Read-only report produced by a deterministic watchdog sweep.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchdogSweepReport {
    pub evaluated_at_ms: u64,
    pub lanes_checked: usize,
    pub flagged_lanes: usize,
    pub alerts: Vec<WatchdogAlert>,
    pub counts_by_kind: BTreeMap<String, usize>,
    pub elapsed_us: u64,
}

/// Pure deterministic evaluation of a single lane or campaign node.
pub fn evaluate_lane(
    input: &LaneWatchdogInput,
    now_ms: u64,
    config: &WatchdogConfig,
) -> Vec<WatchdogAlert> {
    let mut alerts = Vec::new();

    // 1. Heartbeat staleness (<= 60s default vs 4-hour LANE_CLAIM_TTL_MS).
    let stale_for_ms = now_ms.saturating_sub(input.last_heartbeat_ms);
    if stale_for_ms >= config.stale_heartbeat_ms {
        let severity = if stale_for_ms >= config.stale_heartbeat_ms.saturating_mul(2) {
            WatchdogSeverity::Critical
        } else {
            WatchdogSeverity::Warning
        };
        alerts.push(WatchdogAlert {
            subject_id: input.subject_id.clone(),
            branch: input.branch.clone(),
            kind: WatchdogAlertKind::StaleHeartbeat,
            severity,
            detail: format!(
                "no heartbeat for {} ms (threshold {} ms)",
                stale_for_ms, config.stale_heartbeat_ms
            ),
            detected_at_ms: now_ms,
            stale_for_ms: Some(stale_for_ms),
            retry_count: None,
            oscillating_paths: Vec::new(),
            out_of_scope_paths: Vec::new(),
        });
    }

    // 2. Consecutive failing retry-loop detection.
    if input.consecutive_retries >= config.max_consecutive_retries {
        alerts.push(WatchdogAlert {
            subject_id: input.subject_id.clone(),
            branch: input.branch.clone(),
            kind: WatchdogAlertKind::RetryLoop,
            severity: WatchdogSeverity::Critical,
            detail: format!(
                "{} consecutive failing retries (threshold {})",
                input.consecutive_retries, config.max_consecutive_retries
            ),
            detected_at_ms: now_ms,
            stale_for_ms: None,
            retry_count: Some(input.consecutive_retries),
            oscillating_paths: Vec::new(),
            out_of_scope_paths: Vec::new(),
        });
    }

    // 3. Rolling file-hash oscillation detection.
    let oscillating_paths = oscillation::detect_oscillating_paths(
        &input.file_hash_history,
        config.hash_window_size,
        config.min_oscillation_revisits,
    );
    if !oscillating_paths.is_empty() {
        alerts.push(WatchdogAlert {
            subject_id: input.subject_id.clone(),
            branch: input.branch.clone(),
            kind: WatchdogAlertKind::EditOscillation,
            severity: WatchdogSeverity::Warning,
            detail: format!(
                "oscillating file hashes detected on {} path(s): {}",
                oscillating_paths.len(),
                oscillating_paths.join(", ")
            ),
            detected_at_ms: now_ms,
            stale_for_ms: None,
            retry_count: None,
            oscillating_paths,
            out_of_scope_paths: Vec::new(),
        });
    }

    // 4. Out-of-cone / out-of-lease scope drift detection.
    let out_of_scope_paths = scope::find_out_of_scope_paths(
        &input.touched_files,
        &input.sparse_cone,
        &input.lease_scopes,
    );
    if !out_of_scope_paths.is_empty() {
        alerts.push(WatchdogAlert {
            subject_id: input.subject_id.clone(),
            branch: input.branch.clone(),
            kind: WatchdogAlertKind::ScopeDrift,
            severity: WatchdogSeverity::Critical,
            detail: format!(
                "edits outside declared sparse_cone/lease_scopes on {} path(s): {}",
                out_of_scope_paths.len(),
                out_of_scope_paths.join(", ")
            ),
            detected_at_ms: now_ms,
            stale_for_ms: None,
            retry_count: None,
            oscillating_paths: Vec::new(),
            out_of_scope_paths,
        });
    }

    alerts
}

/// Evaluates a set of lanes/nodes deterministically, enforcing the runtime env
/// guard (`WAYLODE_RESEARCH_DRIFT_WATCHDOG=1`).
pub fn evaluate_lanes_sweep(
    inputs: &[LaneWatchdogInput],
    now_ms: u64,
    config: &WatchdogConfig,
) -> Result<WatchdogSweepReport, WatchdogError> {
    require_runtime_flag()?;
    config.validate()?;
    let started = Instant::now();

    let mut sorted_indices: Vec<usize> = (0..inputs.len()).collect();
    sorted_indices.sort_by(|&a, &b| inputs[a].subject_id.cmp(&inputs[b].subject_id));

    let mut alerts = Vec::new();
    let mut flagged = BTreeSet::new();
    let mut counts_by_kind: BTreeMap<String, usize> = BTreeMap::new();

    for idx in sorted_indices {
        let lane_alerts = evaluate_lane(&inputs[idx], now_ms, config);
        if !lane_alerts.is_empty() {
            flagged.insert(inputs[idx].subject_id.clone());
            for alert in lane_alerts {
                *counts_by_kind
                    .entry(alert.kind.as_str().to_string())
                    .or_insert(0) += 1;
                alerts.push(alert);
            }
        }
    }

    let elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    Ok(WatchdogSweepReport {
        evaluated_at_ms: now_ms,
        lanes_checked: inputs.len(),
        flagged_lanes: flagged.len(),
        alerts,
        counts_by_kind,
        elapsed_us,
    })
}
