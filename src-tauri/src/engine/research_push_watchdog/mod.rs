// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Study 008 research prototype: proactive collision push advisories and
//! deterministic stall, retry-loop, edit-oscillation, and scope-drift watchdog.
//!
//! Double-gated:
//! 1. Compiled only when Cargo feature `research-push-watchdog` is enabled
//!    (disabled in both `default = ["gui"]` and `--no-default-features` builds,
//!    adding zero external crate dependencies).
//! 2. Refuses execution at runtime unless `WAYLODE_RESEARCH_PUSH_WATCHDOG=1` is
//!    set in the process environment.
//!
//! All coordination state lives strictly under `<git-common-dir>/gitpulse/lanes/`
//! (plus the user's `0700`/`0600` `agent-mailbox`), with zero writes to working
//! trees or Git refs.

pub mod push_coordinator;
pub mod watchdog;

use serde::{Deserialize, Serialize};
use std::fmt;

/// Runtime environment variable that must equal `"1"` before any Study 008
/// collision push coordinator or deterministic watchdog routine executes.
pub const ENV_FLAG: &str = "WAYLODE_RESEARCH_PUSH_WATCHDOG";

/// Errors produced by Study 008 push-collision and drift-watchdog primitives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PushWatchdogError {
    /// Execution was refused because `WAYLODE_RESEARCH_PUSH_WATCHDOG=1` is unset.
    RuntimeFlagDisabled { env_var: String },
    /// Underlying repository, bus, or radar operation failed.
    OperationFailed(String),
    /// Advisory hop ceiling (`DEFAULT_MAX_HOPS`) was reached.
    HopLimitExceeded { hop: u32, max_hops: u32 },
}

impl fmt::Display for PushWatchdogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RuntimeFlagDisabled { env_var } => write!(
                f,
                "research push-watchdog refused: set {env_var}=1 to enable Study 008 prototype"
            ),
            Self::OperationFailed(msg) => write!(f, "push-watchdog operation failed: {msg}"),
            Self::HopLimitExceeded { hop, max_hops } => write!(
                f,
                "advisory hop limit exceeded: hop {hop} >= max_hops {max_hops}"
            ),
        }
    }
}

impl std::error::Error for PushWatchdogError {}

/// Enforces the Study 008 runtime gate (`WAYLODE_RESEARCH_PUSH_WATCHDOG=1`).
pub fn require_runtime_flag() -> Result<(), PushWatchdogError> {
    let val = std::env::var(ENV_FLAG).ok();
    require_runtime_flag_value(val.as_deref())
}

/// Pure helper backing [`require_runtime_flag`] for deterministic unit tests.
pub fn require_runtime_flag_value(value: Option<&str>) -> Result<(), PushWatchdogError> {
    match value {
        Some("1") => Ok(()),
        _ => Err(PushWatchdogError::RuntimeFlagDisabled {
            env_var: ENV_FLAG.to_string(),
        }),
    }
}

pub use push_coordinator::{
    check_advisory_hop_limit, CollisionPushCoordinator, ConflictDedupKey, PushCoordinatorConfig,
    PushCycleOutcome, PushTrigger, PushedAdvisory,
};
pub use watchdog::{
    evaluate_telemetry, file_within_scopes, LaneWatchdogTelemetry, WatchdogConfig, WatchdogFinding,
    WatchdogFindingKind, WatchdogSeverity, DEFAULT_OSCILLATION_WINDOW,
    DEFAULT_RETRY_LOOP_THRESHOLD, DEFAULT_STALE_HEARTBEAT_MS,
};
