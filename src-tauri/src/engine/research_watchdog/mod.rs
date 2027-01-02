// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Stuck-agent and scope-drift detection, and the Study 008 research prototype that grew out of it.
//!
//! **Detection is in every build and only reads**: [`watchdog`], [`oscillation`], [`scope`],
//! [`retry_loops`] and [`detectors`], answered together by `waylode_watchdog_status`. A detector
//! that has no data says `no_data`; it never says that all is well. See
//! `docs/research/011-read-only-watchdog-detection.md`.
//!
//! **Everything that writes, posts, pauses or pushes is double-gated**, because study 008's
//! 20-campaign trial has not been run:
//! 1. Compiled only behind Cargo feature `research-watchdog` (disabled in both
//!    `default = ["gui"]` and `--no-default-features` headless builds, adding
//!    zero crate dependencies).
//! 2. Refuses execution at runtime unless `WAYLODE_RESEARCH_WATCHDOG=1` is set.
//!    Operators may additionally set `WAYLODE_RESEARCH_WATCHDOG_DISABLE_PUSH=1`
//!    during soak trials to keep the sweeps active while disabling
//!    proactive collision push advisories.
//!
//! All persisted state lives strictly under `<git-common-dir>/gitpulse/lanes/`
//! (plus the user's `0700`/`0600` `agent-mailbox`), with zero writes to working
//! trees or Git refs.

pub mod detectors;
pub mod oscillation;
#[cfg(feature = "research-watchdog")]
pub mod push_coordinator;
pub mod retry_loops;
pub mod scope;
pub mod watchdog;

use serde::{Deserialize, Serialize};
use std::fmt;

/// Runtime environment variable that must equal `"1"` before any Study 008
/// campaign sweep, telemetry write, or collision push routine executes.
#[cfg(feature = "research-watchdog")]
pub const ENV_FLAG: &str = "WAYLODE_RESEARCH_WATCHDOG";

/// Optional runtime sub-toggle: when set to `"1"`, disables proactive collision
/// push advisories while keeping deterministic drift detection active.
#[cfg(feature = "research-watchdog")]
pub const PUSH_DISABLE_ENV_FLAG: &str = "WAYLODE_RESEARCH_WATCHDOG_DISABLE_PUSH";

/// Errors produced by the consolidated Study 008 watchdog & push pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WatchdogError {
    /// Execution was blocked because `WAYLODE_RESEARCH_WATCHDOG=1` is not set.
    RuntimeFlagDisabled { env_var: String },
    /// Proactive collision push was disabled via `WAYLODE_RESEARCH_WATCHDOG_DISABLE_PUSH=1`.
    CollisionPushDisabled { env_var: String },
    /// Watchdog configuration contained invalid bounds.
    InvalidConfig(String),
    /// Local-first state storage under `<git-common-dir>/gitpulse/lanes/` failed.
    Storage(String),
    /// Campaign supervisor bulletin update failed.
    Campaign(String),
    /// Underlying repository, bus, or radar operation failed.
    OperationFailed(String),
    /// Advisory hop ceiling (`DEFAULT_MAX_HOPS`) was reached.
    HopLimitExceeded { hop: u32, max_hops: u32 },
}

impl fmt::Display for WatchdogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RuntimeFlagDisabled { env_var } => write!(
                f,
                "research watchdog refused: set {env_var}=1 to enable Study 008 prototype"
            ),
            Self::CollisionPushDisabled { env_var } => write!(
                f,
                "collision push disabled: unset {env_var} to enable proactive collision advisories"
            ),
            Self::InvalidConfig(msg) => write!(f, "invalid watchdog config: {msg}"),
            Self::Storage(msg) => write!(f, "watchdog storage error: {msg}"),
            Self::Campaign(msg) => write!(f, "watchdog campaign error: {msg}"),
            Self::OperationFailed(msg) => write!(f, "watchdog operation failed: {msg}"),
            Self::HopLimitExceeded { hop, max_hops } => write!(
                f,
                "advisory hop limit exceeded: hop {hop} >= max_hops {max_hops}"
            ),
        }
    }
}

impl std::error::Error for WatchdogError {}

/// Returns `true` when `WAYLODE_RESEARCH_WATCHDOG=1` is set in the environment.
#[cfg(feature = "research-watchdog")]
pub fn is_runtime_flag_enabled() -> bool {
    require_runtime_flag().is_ok()
}

/// Enforces the Study 008 runtime double-gate (`WAYLODE_RESEARCH_WATCHDOG=1`).
#[cfg(feature = "research-watchdog")]
pub fn require_runtime_flag() -> Result<(), WatchdogError> {
    let val = std::env::var(ENV_FLAG).ok();
    require_runtime_flag_value(val.as_deref())
}

/// Pure helper backing [`require_runtime_flag`] for deterministic unit testing.
#[cfg(feature = "research-watchdog")]
pub fn require_runtime_flag_value(value: Option<&str>) -> Result<(), WatchdogError> {
    match value {
        Some("1") => Ok(()),
        _ => Err(WatchdogError::RuntimeFlagDisabled {
            env_var: ENV_FLAG.to_string(),
        }),
    }
}

/// Returns `true` when `WAYLODE_RESEARCH_WATCHDOG=1` is set and
/// `WAYLODE_RESEARCH_WATCHDOG_DISABLE_PUSH` is not `"1"`.
#[cfg(feature = "research-watchdog")]
pub fn is_collision_push_enabled() -> bool {
    require_collision_push_enabled().is_ok()
}

/// Enforces both `WAYLODE_RESEARCH_WATCHDOG=1` and that collision push is not
/// disabled via `WAYLODE_RESEARCH_WATCHDOG_DISABLE_PUSH=1`.
#[cfg(feature = "research-watchdog")]
pub fn require_collision_push_enabled() -> Result<(), WatchdogError> {
    let main_val = std::env::var(ENV_FLAG).ok();
    let disable_push_val = std::env::var(PUSH_DISABLE_ENV_FLAG).ok();
    require_collision_push_values(main_val.as_deref(), disable_push_val.as_deref())
}

/// Pure helper backing [`require_collision_push_enabled`] for unit testing.
#[cfg(feature = "research-watchdog")]
pub fn require_collision_push_values(
    watchdog_value: Option<&str>,
    disable_push_value: Option<&str>,
) -> Result<(), WatchdogError> {
    require_runtime_flag_value(watchdog_value)?;
    if disable_push_value == Some("1") {
        return Err(WatchdogError::CollisionPushDisabled {
            env_var: PUSH_DISABLE_ENV_FLAG.to_string(),
        });
    }
    Ok(())
}

pub use detectors::{DetectorReport, DetectorStatus, PEER_STALE_MS, RECENT_MS};
pub use oscillation::{
    append_bounded_sample, detect_oscillating_paths, is_hash_sequence_oscillating,
};
#[cfg(feature = "research-watchdog")]
pub use push_coordinator::{
    check_advisory_hop_limit, unique_recipients, CollisionPushCoordinator, ConflictDedupKey,
    PushCoordinatorConfig, PushCycleOutcome, PushTrigger, PushedAdvisory, MAX_ADVISORY_HOPS,
};
pub use scope::{find_out_of_scope_paths, normalize_rel_path, path_within_scope};
pub use watchdog::{
    evaluate_lanes_sweep, evaluate_telemetry, FileHashSample, LaneWatchdogInput,
    LaneWatchdogTelemetry, WatchdogConfig, WatchdogFinding, WatchdogFindingKind, WatchdogSeverity,
    WatchdogSweepReport, DEFAULT_HASH_WINDOW_SIZE, DEFAULT_MAX_CONSECUTIVE_RETRIES,
    DEFAULT_MIN_OSCILLATION_REVISITS, DEFAULT_STALE_HEARTBEAT_MS, MAX_TRACKED_FILES_PER_SUBJECT,
};
